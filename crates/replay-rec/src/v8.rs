//! Indexed BCRP. Every required extent is a standalone gzip v7 file. Rows
//! before its inclusive start are checkpoint state, never new timeline rows.
use std::collections::BTreeMap;
use std::io::{Read, Write};

use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
    ARCHIVE_VERSION, BCREPLAY_MAGIC, BlockDelta, FORMAT_VERSION, HudDelta, INV_SLOTS, InvDelta,
    MAX_DELTAS, MAX_EVENTS, MAX_HUD_DELTAS, MAX_INV_DELTAS, MAX_MOBS, MAX_POSES, MAX_PROJECTILES,
    PoseSample, ReplayError, ReplayEvent, ReplayFile, ReplayMarker,
};
use ReplayError::Invalid;

const MIB: usize = 1024 * 1024;
const MAX_FILE: usize = 128 * MIB;
const MAX_RAW: usize = 128 * MIB;
const MAX_TOTAL: usize = 512 * MIB;
const MAX_INDEX: usize = 2 * MIB;
const MAX_META: usize = 256 * 1024;
const MAX_SEGMENTS: usize = 4096;
pub(crate) const MARKER_LIMIT: usize = 1_048_576;
const WINDOW: u32 = 600;
const FOOTER: &[u8; 4] = b"IDX8";

#[derive(Serialize, Deserialize)]
struct Segment {
    start: u32,
    end: u32,
    offset: usize,
    length: usize,
    raw_length: usize,
    sha256: String,
    track: u32,
    required: bool,
    codec: String,
    schema: u32,
}

#[derive(Serialize, Deserialize)]
struct Index {
    version: u16,
    run_id: String,
    mode: String,
    duration_ticks: u32,
    arena_sha256: String,
    meta: Value,
    roster_count: usize,
    segments: Vec<Segment>,
}

fn bounded_json(v: &Value, depth: usize) -> bool {
    match v {
        Value::Array(a) => depth < 32 && a.iter().all(|v| bounded_json(v, depth + 1)),
        Value::Object(o) => depth < 32 && o.values().all(|v| bounded_json(v, depth + 1)),
        _ => true,
    }
}

fn metadata(text: &str) -> Result<Value, ReplayError> {
    if text.len() > MAX_META {
        return Err(Invalid("metadata too large"));
    }
    let v: Value = serde_json::from_str(if text.is_empty() { "{}" } else { text })
        .map_err(|_| Invalid("invalid metadata JSON"))?;
    if !v.is_object() || !bounded_json(&v, 0) {
        return Err(Invalid("metadata must be a bounded JSON object"));
    }
    Ok(v)
}

fn event_tick(e: &ReplayEvent) -> u32 {
    match *e {
        ReplayEvent::Border { tick, .. } | ReplayEvent::Swing { tick, .. }
        | ReplayEvent::Damage { tick, .. } | ReplayEvent::Death { tick, .. } => tick,
    }
}

fn validate_rows(file: &ReplayFile, end: u32) -> Result<(), ReplayError> {
    macro_rules! check {
        ($field:ident, $limit:expr, $tick:expr) => {{
            let rows = &file.$field;
            if rows.len() > $limit || !rows.is_sorted_by_key($tick)
                || rows.last().is_some_and(|row| ($tick)(row) > end)
            {
                return Err(Invalid(concat!("invalid count or ticks: ", stringify!($field))));
            }
        }};
    }
    check!(deltas, MAX_DELTAS, |d: &BlockDelta| d.tick);
    check!(events, MAX_EVENTS, event_tick);
    check!(poses, MAX_POSES, |p: &PoseSample| p.tick);
    check!(projectiles, MAX_PROJECTILES, |p: &crate::ProjectileSample| p.tick);
    check!(mobs, MAX_MOBS, |m: &crate::MobSample| m.tick);
    check!(markers, MARKER_LIMIT, |m: &ReplayMarker| m.tick);
    check!(inv_deltas, MAX_INV_DELTAS, |d: &InvDelta| d.tick);
    check!(hud_deltas, MAX_HUD_DELTAS, |d: &HudDelta| d.tick);
    if file.inv_deltas.iter().any(|d| {
        d.inv_slot as usize >= INV_SLOTS || d.old_item.meta_id as usize > file.item_meta.len()
            || d.new_item.meta_id as usize > file.item_meta.len()
    }) {
        return Err(Invalid("bad inventory slot or item reference"));
    }
    Ok(())
}

// Keep references into the source timeline. Replaying a checkpoint must not
// resurrect cancelled actions or re-emit one-shot events from previous pages.
#[derive(Default)]
struct Actions<'a> {
    present: Option<&'a ReplayMarker>,
    uses: BTreeMap<u64, &'a ReplayMarker>,
    digs: BTreeMap<[i64; 5], [&'a ReplayMarker; 2]>,
    snapshots: BTreeMap<(&'a str, i64), &'a ReplayMarker>,
}

fn snapshot_key(kind: &str) -> Option<&'static str> {
    match kind {
        "v8.hud" | "v8.menu" | "v8.appearance" | "v8.mount" | "v8.effects" => Some("slot"),
        "v8.entity" => Some("eid"),
        _ => None,
    }
}

impl<'a> Actions<'a> {
    fn observe(&mut self, m: &'a ReplayMarker) {
        match m.kind.as_str() {
            "v8.actions" => { self.present = Some(m); return; }
            "v8.use" | "v8.stop" | "v8.dig" | "v8.progress" | "v8.abort" | "v8.break" => {}
            kind if snapshot_key(kind).is_some() => {}
            _ => return,
        }
        let Ok(label) = serde_json::from_str::<Value>(&m.label) else { return };
        if let Some(key) = snapshot_key(&m.kind) {
            if let Some(id) = label[key].as_i64() {
                let key = (m.kind.as_str(), id);
                if label["removed"] == true {
                    self.snapshots.remove(&key);
                } else {
                    self.snapshots.insert(key, m);
                }
            }
            return;
        }
        let Some(slot) = label["slot"].as_u64() else { return };
        match m.kind.as_str() {
            "v8.use" => { self.uses.insert(slot, m); }
            "v8.stop" => { self.uses.remove(&slot); }
            kind => {
                let [Some(dim), Some(x), Some(y), Some(z)] = ["dim", "x", "y", "z"]
                    .map(|k| label[k].as_i64()) else { return };
                let key = [slot as i64, dim, x, y, z];
                match kind {
                    "v8.dig" => { self.digs.insert(key, [m, m]); }
                    "v8.progress" => { self.digs.entry(key).or_insert([m, m])[1] = m; }
                    _ => { self.digs.remove(&key); }
                }
            }
        }
    }

    fn seed(&self, out: &mut Vec<ReplayMarker>) {
        out.extend(self.present.cloned());
        out.extend(self.uses.values().copied().cloned());
        out.extend(self.snapshots.values().copied().cloned());
        for &[start, last] in self.digs.values() {
            out.push(start.clone());
            if !std::ptr::eq(start, last) { out.push(last.clone()); }
        }
    }
}

// Stable key order makes the compressed bytes reproducible. Coalesce each
// block from its arena state, not the previous window's final mutation.
#[derive(Default)]
struct Checkpoint<'a> {
    blocks: BTreeMap<(u8, i32, i16, i32), BlockDelta>,
    poses: BTreeMap<u16, PoseSample>,
    borders: BTreeMap<u8, ReplayEvent>,
    inventory: BTreeMap<(u16, u8), InvDelta>,
    hud: BTreeMap<u16, HudDelta>,
    actions: Actions<'a>,
}

fn range<T>(rows: &[T], start: u32, end: u32, tick: impl Fn(&T) -> u32) -> &[T] {
    let lo = rows.partition_point(|r| tick(r) < start);
    let hi = rows.partition_point(|r| tick(r) <= end);
    &rows[lo..hi]
}

impl<'a> Checkpoint<'a> {
    fn fill(&mut self, src: &'a ReplayFile, w: &mut ReplayFile, start: u32, end: u32) {
        let seed_tick = start.saturating_sub(1);
        w.deltas.clear();
        w.deltas.extend(self.blocks.values().map(|d| BlockDelta { tick: seed_tick, ..*d }));
        w.inv_deltas.clear();
        w.inv_deltas.extend(self.inventory.values().map(|d| InvDelta { tick: seed_tick, ..*d }));
        w.hud_deltas.clear();
        w.hud_deltas.extend(self.hud.values().map(|d| HudDelta { tick: seed_tick, ..*d }));
        w.poses.clear();
        w.poses.extend(self.poses.values().copied());
        w.poses.sort_by_key(|r| r.tick);
        w.events.clear();
        w.events.extend(self.borders.values().copied());
        w.events.sort_by_key(event_tick);
        w.markers.clear();
        self.actions.seed(&mut w.markers);
        if start > 0 {
            for m in range(&src.markers, start.saturating_sub(12), seed_tick, |m| m.tick) {
                if m.kind.starts_with("v8.") && snapshot_key(&m.kind).is_none()
                    && !matches!(m.kind.as_str(), "v8.actions" | "v8.dig" | "v8.progress" | "v8.use") {
                    w.markers.push(m.clone());
                }
            }
        }
        w.markers.sort_by_key(|m| m.tick);
        let blocks = range(&src.deltas, start, end, |r| r.tick);
        let poses = range(&src.poses, start, end, |r| r.tick);
        let events = range(&src.events, start, end, event_tick);
        let inv = range(&src.inv_deltas, start, end, |r| r.tick);
        let hud = range(&src.hud_deltas, start, end, |r| r.tick);
        let markers = range(&src.markers, start, end, |r| r.tick);
        w.deltas.extend_from_slice(blocks);
        w.poses.extend_from_slice(poses);
        w.events.extend_from_slice(events);
        w.inv_deltas.extend_from_slice(inv);
        w.hud_deltas.extend_from_slice(hud);
        w.markers.extend_from_slice(markers);
        // Sampled entities expire in playback; never checkpoint a stale last
        // sighting as a fresh spawn. Retain the recent interpolation tail.
        w.projectiles.clear();
        w.projectiles.extend_from_slice(range(&src.projectiles, start.saturating_sub(20), end, |r| r.tick));
        w.mobs.clear();
        w.mobs.extend_from_slice(range(&src.mobs, start.saturating_sub(20), end, |r| r.tick));
        if end == src.header.duration_ticks { return; }
        for d in blocks {
            let key = (d.dim, d.x, d.y, d.z);
            let state = self.blocks.entry(key).or_insert(*d);
            state.new_state = d.new_state;
            if state.old_state == state.new_state { self.blocks.remove(&key); }
        }
        for p in poses { self.poses.insert(p.slot, *p); }
        for &e in events {
            if let ReplayEvent::Border { dim, .. } = e { self.borders.insert(dim, e); }
        }
        for d in inv {
            let key = (d.player_slot, d.inv_slot);
            let state = self.inventory.entry(key).or_insert(*d);
            state.new_item = d.new_item;
            if state.old_item == state.new_item { self.inventory.remove(&key); }
        }
        for d in hud {
            self.hud.entry(d.player_slot).or_insert(*d).new = d.new;
        }
        for m in markers { self.actions.observe(m); }
    }
}

impl ReplayFile {
    /// Encode independently seekable gzip windows with absolute replay ticks.
    /// The indexed object itself must not be wrapped in another gzip stream.
    pub fn encode_v8(&self) -> Result<Vec<u8>, ReplayError> {
        let h = &self.header;
        validate_rows(self, h.duration_ticks)?;
        if self.deltas.iter().any(|d| {
            i16::try_from(i64::from(d.x) - i64::from(h.origin_x)).is_err()
                || i16::try_from(i64::from(d.z) - i64::from(h.origin_z)).is_err()
        }) {
            return Err(Invalid("block outside relative coordinate range"));
        }
        let long = |s: &str| s.len() > u16::MAX as usize;
        if h.roster.len() > 4096 || long(&h.round_id) || long(&h.mode)
            || h.roster.iter().any(|r| long(&r.name)) || self.item_meta.len() > u16::MAX as usize
            || self.item_meta.iter().any(|m| long(&m.custom_name) || long(&m.detail))
            || self.markers.iter().any(|m| long(&m.kind) || long(&m.label))
        { return Err(Invalid("header, dictionary or marker exceeds wire limit")); }
        let mut index = Index {
            version: ARCHIVE_VERSION, run_id: h.round_id.clone(), mode: h.mode.clone(),
            duration_ticks: h.duration_ticks, arena_sha256: hex(&h.arena_sha256),
            meta: metadata(&self.meta_json)?, roster_count: h.roster.len(), segments: Vec::new(),
        };
        let mut out = Vec::new();
        out.extend_from_slice(&BCREPLAY_MAGIC);
        out.extend_from_slice(&ARCHIVE_VERSION.to_le_bytes());
        let mut state = Checkpoint::default();
        let mut page = ReplayFile {
            header: h.clone(), item_meta: self.item_meta.clone(), meta_json: self.meta_json.clone(),
            embedded_arena: self.embedded_arena.clone(), deltas: Vec::new(), events: Vec::new(),
            poses: Vec::new(), projectiles: Vec::new(), mobs: Vec::new(), markers: Vec::new(),
            inv_deltas: Vec::new(), hud_deltas: Vec::new(),
        };
        // Amortize repeated immutable tables and sparse terrain on long runs.
        // Target <= 16 MiB of raw checkpoint overhead across a recording.
        let fixed = 128 + h.mode.len() + h.round_id.len() + self.meta_json.len()
            + h.roster.iter().map(|r| r.name.len() + 24).sum::<usize>()
            + self.item_meta.iter().map(|m| m.custom_name.len() + m.detail.len() + 5).sum::<usize>()
            + self.embedded_arena.as_ref().map_or(0, |arena| arena.encode_raw().len());
        let mut start = 0;
        let mut total = 0;
        loop {
            let overhead = fixed + state.blocks.len() * 14 + state.inventory.len() * 12;
            let pages = (16 * MIB / overhead).clamp(1, MAX_SEGMENTS) as u64;
            let span = (u64::from(h.duration_ticks) + 1).div_ceil(pages).max(WINDOW as u64);
            let end = (start as u64 + span - 1).min(h.duration_ticks as u64) as u32;
            state.fill(self, &mut page, start, end);
            let raw = page.encode_raw();
            if raw.len() > MAX_RAW || raw.len() > MAX_TOTAL - total { return Err(Invalid("archive raw size limit")); }
            total += raw.len();
            let offset = out.len();
            let mut gzip = GzEncoder::new(&mut out, Compression::new(6));
            gzip.write_all(&raw)?;
            gzip.finish()?;
            if out.len() > MAX_FILE { return Err(Invalid("archive too large")); }
            index.segments.push(Segment {
                start, end, offset, length: out.len() - offset, raw_length: raw.len(),
                sha256: digest(&out[offset..]), track: 1, required: true, codec: "gzip".into(), schema: 1,
            });
            if end == h.duration_ticks { break; }
            start = end + 1;
        }
        write_index(&mut out, &index, self)?;
        Ok(out)
    }
}

fn hex(bytes: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for b in bytes { write!(out, "{b:02x}").unwrap(); }
    out
}

fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

// Optional timeline hints never replace authoritative records. Omit a whole
// hint array rather than silently truncating it when the index fills up.
fn write_index(out: &mut Vec<u8>, index: &Index, file: &ReplayFile) -> Result<(), ReplayError> {
    let start = out.len();
    serde_json::to_writer(&mut *out, index).map_err(|_| Invalid("index encoding failed"))?;
    out.pop(); // closing object delimiter
    fn hints(out: &mut Vec<u8>, start: usize, key: &[u8], rows: impl Iterator<Item = Value>) {
        let before = out.len();
        out.extend_from_slice(key);
        for (i, row) in rows.enumerate() {
            if i > 0 { out.push(b','); }
            if serde_json::to_writer(&mut *out, &row).is_err() || out.len() - start + 2 > MAX_INDEX {
                out.truncate(before);
                return;
            }
        }
        out.push(b']');
    }
    hints(out, start, br#","deaths":["#, file.events.iter().filter_map(|e| {
        if let ReplayEvent::Death { tick, victim, killer, dim, x, y, z } = *e {
            Some(serde_json::json!({"tick":tick,"victim":victim,"killer":(killer != u16::MAX).then_some(killer),
                "dim":dim,"x":x - file.header.origin_x as f32,"y":y,"z":z - file.header.origin_z as f32}))
        } else { None }
    }));
    hints(out, start, br#","markers":["#, file.markers.iter().filter(|m| !m.kind.starts_with("v8."))
        .map(|m| serde_json::json!({"tick":m.tick,"kind":m.kind,"label":m.label})));
    out.push(b'}');
    let len = out.len() - start;
    if len > MAX_INDEX || out.len() + 8 > MAX_FILE { return Err(Invalid("archive or index too large")); }
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(FOOTER);
    Ok(())
}

fn read_index(bytes: &[u8]) -> Result<(Index, usize), ReplayError> {
    if bytes.len() < 14 || bytes.len() > MAX_FILE || !bytes.ends_with(FOOTER) {
        return Err(Invalid("missing archive footer or invalid size"));
    }
    let footer = bytes.len() - 8;
    let len = u32::from_le_bytes(bytes[footer..footer + 4].try_into().unwrap()) as usize;
    if len > MAX_INDEX || len > footer - 6 { return Err(Invalid("invalid index length")); }
    let start = footer - len;
    let index: Index = serde_json::from_slice(&bytes[start..footer]).map_err(|_| Invalid("invalid index JSON"))?;
    if index.version != ARCHIVE_VERSION || index.segments.len() > MAX_SEGMENTS || index.roster_count > 4096 {
        return Err(Invalid("invalid index version or count"));
    }
    let mut next = 0u64;
    let mut offset = 6;
    let mut total = 0;
    for s in &index.segments {
        if s.offset != offset || s.length == 0 || s.length > start - offset || s.raw_length > MAX_RAW
            || s.raw_length > MAX_TOTAL - total || s.start > s.end || s.end > index.duration_ticks
        { return Err(Invalid("segment bounds")); }
        total += s.raw_length;
        offset += s.length;
        if s.required {
            if s.track != 1 || s.schema != 1 || s.codec != "gzip" {
                return Err(ReplayError::UnsupportedTrack { track: s.track, schema: s.schema, codec: s.codec.clone() });
            }
            if s.start as u64 != next { return Err(Invalid("timeline gap or overlap")); }
            next = s.end as u64 + 1;
        }
    }
    if offset != start || next != index.duration_ticks as u64 + 1 { return Err(Invalid("incomplete archive")); }
    Ok((index, start))
}

fn inflate(data: &[u8], expected: usize, raw: &mut Vec<u8>) -> Result<(), ReplayError> {
    raw.clear();
    let mut gz = GzDecoder::new(data);
    gz.by_ref().take(expected as u64 + 1).read_to_end(raw)?;
    if raw.len() != expected || !gz.into_inner().is_empty() { return Err(Invalid("segment length mismatch")); }
    // Never dispatch nested containers, regardless of what the index claims.
    if raw.get(..4) != Some(&BCREPLAY_MAGIC) || raw.get(4..6) != Some(&FORMAT_VERSION.to_le_bytes()) {
        return Err(Invalid("expected v7 checkpoint"));
    }
    Ok(())
}

pub(crate) fn decode(bytes: &[u8]) -> Result<ReplayFile, ReplayError> {
    let (index, _) = read_index(bytes)?;
    let mut raw = Vec::new();
    let mut result: Option<ReplayFile> = None;
    for s in &index.segments {
        let data = &bytes[s.offset..s.offset + s.length];
        if digest(data) != s.sha256 { return Err(Invalid("segment SHA-256 mismatch")); }
        if !s.required { continue; }
        inflate(data, s.raw_length, &mut raw)?;
        let page = ReplayFile::decode_raw(&raw)?;
        validate_rows(&page, s.end)?;
        if let Some(full) = &mut result {
            if full.header != page.header || full.meta_json != page.meta_json || full.item_meta != page.item_meta
                || full.embedded_arena != page.embedded_arena
            { return Err(Invalid("inconsistent checkpoint identity or dictionary")); }
            macro_rules! merge {
                ($field:ident, $limit:expr, $tick:expr) => {{
                    let seed = page.$field.partition_point(|r| ($tick)(r) < s.start);
                    if page.$field.len() - seed > $limit - full.$field.len() {
                        return Err(Invalid(concat!("archive count limit: ", stringify!($field))));
                    }
                    full.$field.extend(page.$field.into_iter().skip(seed));
                }};
            }
            merge!(deltas, MAX_DELTAS, |r: &BlockDelta| r.tick);
            merge!(poses, MAX_POSES, |r: &PoseSample| r.tick);
            merge!(events, MAX_EVENTS, event_tick);
            merge!(mobs, MAX_MOBS, |r: &crate::MobSample| r.tick);
            merge!(projectiles, MAX_PROJECTILES, |r: &crate::ProjectileSample| r.tick);
            merge!(inv_deltas, MAX_INV_DELTAS, |r: &InvDelta| r.tick);
            merge!(hud_deltas, MAX_HUD_DELTAS, |r: &HudDelta| r.tick);
            merge!(markers, MARKER_LIMIT, |r: &ReplayMarker| r.tick);
        } else {
            let h = &page.header;
            if h.round_id != index.run_id || h.mode != index.mode || h.duration_ticks != index.duration_ticks
                || h.roster.len() != index.roster_count || hex(&h.arena_sha256) != index.arena_sha256
                || metadata(&page.meta_json)? != index.meta
            { return Err(Invalid("archive identity mismatch")); }
            result = Some(page);
        }
    }
    result.ok_or(Invalid("no checkpoint"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HudState, ItemMetaEntry, ItemSlot, ReplayHeader, RosterEntry};

    fn sample() -> ReplayFile {
        let marker = |tick, kind: &str| ReplayMarker {
            tick,
            kind: kind.to_owned(),
            label: r#"{"slot":1,"dim":0,"x":1,"y":64,"z":1}"#.into(),
        };
        let block = |tick, dim, old_state, new_state| BlockDelta {
            tick, dim, x: 1, y: 64, z: 1, old_state, new_state,
        };
        let pose = |tick, x| PoseSample {
            tick, slot: 1, x, y: 64.0, z: 1.0, yaw: 0.0, pitch: 0.0, flags: 0,
            hp_half: 40, absorption: 0, held_item: 2, off_hand: 0, armor: [0; 4],
        };
        let item = ItemSlot { item_id: 2, count: 1, meta_id: 1 };
        ReplayFile {
            header: ReplayHeader {
                mc_data_version: 1, round_id: "run".into(), mode: "match".into(), started_at_ms: 0,
                duration_ticks: 1200, origin_x: 0, origin_z: 0, half_size: 16,
                arena_sha256: [0; 32], seeds: [-4, 8, 3],
                roster: vec![RosterEntry { slot: 1, uuid: [1; 16], name: "One".into(), team_color_rgb: 0 }],
            },
            deltas: vec![block(0, 0, 1, 2), block(2, 1, 4, 5), block(599, 0, 2, 3),
                block(600, 0, 3, 0), block(600, 0, 0, 1)],
            poses: vec![pose(31, 1.0), pose(602, 2.0), pose(1200, 3.0)],
            events: vec![ReplayEvent::Border { tick: 20, dim: 0, center_x: 1.0, center_z: 1.0, size: 30.0 },
                ReplayEvent::Swing { tick: 590, slot: 1, offhand: false },
                ReplayEvent::Death { tick: 1200, victim: 1, killer: u16::MAX, dim: 0, x: 1.0, y: 64.0, z: 1.0 }],
            markers: vec![marker(0, "v8.actions"), marker(10, "milestone"), marker(11, "v8.use"),
                marker(24, "v8.dig"), marker(588, "v8.progress"), marker(601, "v8.abort"), marker(602, "v8.stop")],
            meta_json: r#"{"status":"finished"}"#.into(),
            item_meta: vec![ItemMetaEntry { detail: r#"@8:{"text":"pick"}"#.into(), ..Default::default() }],
            inv_deltas: vec![InvDelta { tick: 42, player_slot: 1, inv_slot: 0, old_item: ItemSlot::EMPTY, new_item: item },
                InvDelta { tick: 600, player_slot: 1, inv_slot: 0, old_item: item, new_item: ItemSlot::EMPTY }],
            hud_deltas: vec![HudDelta { tick: 40, player_slot: 1, old: HudState::default(),
                new: HudState { selected_hotbar: 1, food: 20, xp_level: 5 } }],
            mobs: vec![], projectiles: vec![], embedded_arena: None,
        }
    }

    fn rewrite(bytes: &[u8], change: impl FnOnce(&mut Index)) -> Vec<u8> {
        let (mut index, pos) = read_index(bytes).unwrap();
        change(&mut index);
        let mut out = bytes[..pos].to_vec();
        write_index(&mut out, &index, &sample()).unwrap();
        out
    }

    #[test]
    fn exact_merge_and_independent_seek() {
        let f = sample();
        let bytes = f.encode_v8().unwrap();
        assert_eq!(bytes, f.encode_v8().unwrap());
        assert_eq!(ReplayFile::decode_gzip(&bytes).unwrap(), f);
        let (index, _) = read_index(&bytes).unwrap();
        let seek = |tick| {
            let s = index.segments.iter().find(|s| s.start <= tick && tick <= s.end).unwrap();
            ReplayFile::decode_gzip(&bytes[s.offset..s.offset + s.length]).unwrap()
        };
        let mid = seek(600);
        assert_eq!(mid.header, f.header);
        assert_eq!(mid.poses[0], f.poses[0]);
        assert_eq!(mid.events, f.events[..1]);
        assert_eq!(mid.deltas[0].old_state, 1);
        assert_eq!(mid.deltas[0].new_state, 3);
        assert_eq!(mid.deltas[1].dim, 1);
        assert_eq!(mid.deltas[2..], f.deltas[3..]);
        assert_eq!(mid.inv_deltas[0].new_item, f.inv_deltas[0].new_item);
        assert_eq!(mid.hud_deltas[0].new.xp_level, 5);
        assert_eq!(mid.markers[1..4], f.markers[2..5]);
        let last = seek(1200);
        assert_eq!(last.markers, f.markers[..1]);
        assert_eq!(last.deltas.len(), 1);
        assert_eq!(last.deltas[0].dim, 1);
        assert!(last.inv_deltas.is_empty());
    }

    #[test]
    fn reject_partial_corrupt_and_mismatched_archives() {
        let bytes = sample().encode_v8().unwrap();
        for n in [0, 5, 6, 14, bytes.len() / 2, bytes.len() - 1] {
            assert!(ReplayFile::decode_gzip(&bytes[..n]).is_err());
        }
        let mut broken = bytes.clone();
        broken[12] ^= 1;
        assert!(ReplayFile::decode_raw(&broken).is_err());
        for corrupt in [
            rewrite(&bytes, |i| i.segments[0].length = usize::MAX),
            rewrite(&bytes, |i| i.segments[1].start += 1),
            rewrite(&bytes, |i| i.segments[0].raw_length -= 1),
            rewrite(&bytes, |i| i.segments[0].raw_length += 1),
            rewrite(&bytes, |i| i.mode.clear()),
            rewrite(&bytes, |i| i.segments[0].schema = 2),
        ] {
            assert!(ReplayFile::decode_gzip(&corrupt).is_err());
        }
    }

    #[test]
    fn skip_opaque_optional_track_but_not_required() {
        let f = sample();
        let bytes = f.encode_v8().unwrap();
        let (mut index, pos) = read_index(&bytes).unwrap();
        let mut out = bytes[..pos].to_vec();
        let opaque = b"not gzip";
        out.extend_from_slice(opaque);
        index.segments.push(Segment {
            start: 10, end: 70, offset: pos, length: opaque.len(), raw_length: opaque.len(),
            sha256: digest(opaque), track: 42, required: false, codec: "future".into(), schema: 3,
        });
        write_index(&mut out, &index, &f).unwrap();
        assert_eq!(ReplayFile::decode_gzip(&out).unwrap(), f);
        let required = rewrite(&out, |i| i.segments.last_mut().unwrap().required = true);
        assert!(matches!(ReplayFile::decode_raw(&required), Err(ReplayError::UnsupportedTrack { track: 42, .. })));
    }

    #[test]
    fn seek_uses_latest_snapshots_and_honors_entity_removal() {
        let mut f = sample();
        let marker = |tick, kind: &str, label: &str| ReplayMarker {
            tick, kind: kind.into(), label: label.into(),
        };
        f.markers = vec![
            marker(5, "v8.hud", r#"{"slot":1,"food":20}"#),
            marker(30, "v8.entity", r#"{"eid":4}"#),
            marker(599, "v8.hud", r#"{"slot":1,"food":18}"#),
            marker(605, "v8.entity", r#"{"eid":4,"removed":true}"#),
        ];
        let bytes = f.encode_v8().unwrap();
        let (index, _) = read_index(&bytes).unwrap();
        let page = |s: &Segment| ReplayFile::decode_gzip(&bytes[s.offset..s.offset + s.length]).unwrap();
        assert_eq!(page(&index.segments[1]).markers, f.markers[1..]);
        assert_eq!(page(&index.segments[2]).markers, f.markers[2..3]);
        assert_eq!(ReplayFile::decode_raw(&bytes).unwrap(), f);
    }

    #[test]
    fn fourth_world_survives_legacy_stream_and_independent_checkpoint() {
        use crate::{ArenaChunk, ArenaSnapshot, MobSample, ProjectileSample, dimension, pose_flags};
        let dim = dimension::LOBBY;
        let mut f = sample();
        let arena = ArenaSnapshot {
            mc_data_version: 1, origin_x: 0, origin_z: 0, min_cx: 0, max_cx: 0, min_cz: 0, max_cz: 0,
            chunks: vec![ArenaChunk { dim, cx: 0, cz: 0, biomes_4x4: [0; 16], sections: vec![] }],
        };
        assert_eq!(ArenaSnapshot::decode_gzip(&arena.encode_gzip().unwrap()).unwrap(), arena);
        f.embedded_arena = Some(arena);
        f.deltas[1].dim = dim;
        f.poses[0].flags = pose_flags::with_dim(pose_flags::RIDING, dim);
        f.events.insert(1, ReplayEvent::Border {
            tick: 21, dim, center_x: 1.0, center_z: 1.0, size: 15.0,
        });
        if let ReplayEvent::Death { dim: death_dim, .. } = f.events.last_mut().unwrap() {
            *death_dim = dim;
        }
        f.mobs.push(MobSample {
            tick: 599, entity_id: 3, kind: 1, dim, x: 1.0, y: 64.0, z: 2.0, yaw: 0.0,
            hp_half: 10, max_hp_half: 10, flags: 0,
        });
        f.projectiles.push(ProjectileSample {
            tick: 599, entity_id: 4, kind: 1, dim, x: 2.0, y: 64.0, z: 2.0, yaw: 0.0, pitch: 0.0,
        });
        assert_eq!(ReplayFile::decode_gzip(&f.encode_gzip().unwrap()).unwrap(), f);
        let bytes = f.encode_v8().unwrap();
        assert_eq!(ReplayFile::decode_gzip(&bytes).unwrap(), f);
        let (index, _) = read_index(&bytes).unwrap();
        let s = &index.segments[1];
        let page = ReplayFile::decode_gzip(&bytes[s.offset..s.offset + s.length]).unwrap();
        assert_eq!(page.header.seeds, [-4, 8, 3]);
        assert_eq!(page.events, f.events[..2]);
        assert_eq!(page.deltas[1].dim, dim);
        assert_eq!(pose_flags::dim_of(page.poses[0].flags), dim);
        assert_eq!(page.mobs, f.mobs);
        assert_eq!(page.projectiles, f.projectiles);
        assert_eq!(page.embedded_arena, f.embedded_arena);
    }

    #[test]
    fn zero_duration_and_bad_references() {
        let mut f = sample();
        f.header.duration_ticks = 0;
        assert!(f.encode_v8().is_err());
        f.deltas.truncate(1);
        f.poses.clear();
        f.events.clear();
        f.markers.truncate(1);
        f.meta_json.clear();
        f.hud_deltas.clear();
        f.inv_deltas.truncate(1);
        f.inv_deltas[0].tick = 0;
        f.inv_deltas[0].new_item.meta_id = 2;
        assert!(f.encode_v8().is_err());
        f.inv_deltas.clear();
        assert_eq!(ReplayFile::decode_raw(&f.encode_v8().unwrap()).unwrap(), f);
        assert_eq!(ReplayFile::decode_gzip(&f.encode_gzip().unwrap()).unwrap(), f);
    }
}
