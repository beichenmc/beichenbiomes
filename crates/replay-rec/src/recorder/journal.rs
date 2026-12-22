//! Local write-ahead spool. Each frame is a v7 payload with absolute ticks,
//! a roster snapshot, incremental item dictionary and append-only tracks.
//! No codec, filesystem access or blocking sends on the sampling thread.

use super::*;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

const INTERVAL: u32 = 20;
const MAX_FRAME: usize = 32 << 20;
const MAX_DISK: u64 = 512 << 20;
const MAX_FRAMES: u32 = 65_536;
const MAGIC: &[u8; 4] = b"BCJ1";
const REPLACE_BLOCKS: u8 = 1;
const UPDATE_META: u8 = 2;
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Cursor {
    poses: usize,
    events: usize,
    projectiles: usize,
    mobs: usize,
    markers: usize,
    item_meta: usize,
    inv_deltas: usize,
    hud_deltas: usize,
    blocks: Vec<usize>,
}

// Only advance a cursor after the whole frame enters the bounded queue. The
// in-memory recorder remains authoritative if storage stalls or fails.
macro_rules! batch {
    ($src:ident, $cursor:ident, $header:expr, $deltas:expr, $meta:expr) => {
        ReplayFile {
            header: $header,
            deltas: $deltas,
            embedded_arena: None,
            meta_json: if $meta { $src.meta_json.clone() } else { String::new() },
            poses: $src.poses[$cursor.poses..].to_vec(),
            events: $src.events[$cursor.events..].to_vec(),
            projectiles: $src.projectiles[$cursor.projectiles..].to_vec(),
            mobs: $src.mobs[$cursor.mobs..].to_vec(),
            markers: $src.markers[$cursor.markers..].to_vec(),
            item_meta: $src.item_meta[$cursor.item_meta..].to_vec(),
            inv_deltas: $src.inv_deltas[$cursor.inv_deltas..].to_vec(),
            hud_deltas: $src.hud_deltas[$cursor.hud_deltas..].to_vec(),
        }
    };
}

struct Frame {
    data: ReplayFile,
    flags: u8,
}

/// Transfer with the final replay to its writer. Dropping closes the queue
/// without waiting for disk, leaving an interrupted run recoverable.
pub struct JournalSeal {
    tx: Option<mpsc::SyncSender<Box<Frame>>>,
    worker: Option<JoinHandle<Option<PathBuf>>>,
    discard: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
    path: Option<PathBuf>,
    cursor: Cursor,
    next_tick: u32,
    delayed: bool,
    pub(super) meta_dirty: bool,
}

impl MatchRecorder {
    /// Enable v8 capture in a private local spool directory. Never derive a
    /// filesystem path from a plugin-supplied run ID.
    pub fn start_journal(&mut self, dir: &Path) {
        if self.journal.is_some() {
            return;
        }
        let path = dir.join(format!("{}-{}-{}.bcjournal", self.started_at_ms,
            std::process::id(), NEXT_ID.fetch_add(1, Ordering::Relaxed)));
        let (tx, rx) = mpsc::sync_channel(3);
        let discard = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));
        let cancel = discard.clone();
        let error = failed.clone();
        let worker = thread::Builder::new().name("replay-journal".into())
            .spawn(move || spool(path, rx, &cancel, &error))
            .map_err(|err| {
                failed.store(true, Ordering::Release);
                tracing::error!(%err, "could not start replay journal");
            }).ok();
        self.journal = Some(JournalSeal {
            tx: Some(tx), worker, discard, failed, path: None,
            cursor: Cursor::default(), next_tick: 0, delayed: false, meta_dirty: true,
        });
        self.journal_tick(0, std::iter::empty());
        // The first real sample (including tick-zero world edits) is due now.
        if let Some(j) = &mut self.journal {
            j.next_tick = 0;
        }
    }

    /// Supply full sink histories in stable binding order. Only new tails are
    /// copied, once a second, even for long multi-world matches.
    pub fn journal_tick<'a>(&mut self, tick: u32, blocks: impl IntoIterator<Item = &'a [BlockDelta]>) {
        let Some(j) = &mut self.journal else { return };
        if tick < j.next_tick || j.failed.load(Ordering::Acquire) {
            return;
        }
        j.next_tick = tick.saturating_add(INTERVAL);
        let c = &j.cursor;
        // Bound the *owned* queue entries before copying a burst or a long
        // backlog. In particular a tiny marker count can hide huge strings.
        let mut bytes = std::mem::size_of_val(&self.poses[c.poses..])
            + std::mem::size_of_val(&self.events[c.events..])
            + std::mem::size_of_val(&self.projectiles[c.projectiles..])
            + std::mem::size_of_val(&self.mobs[c.mobs..])
            + std::mem::size_of_val(&self.inv_deltas[c.inv_deltas..])
            + std::mem::size_of_val(&self.hud_deltas[c.hud_deltas..])
            + std::mem::size_of_val(&self.markers[c.markers..])
            + std::mem::size_of_val(&self.item_meta[c.item_meta..])
            + self.markers[c.markers..].iter().map(|m| m.kind.len() + m.label.len()).sum::<usize>()
            + self.item_meta[c.item_meta..].iter().map(|m| m.custom_name.len() + m.detail.len()).sum::<usize>();
        if bytes > MAX_FRAME || self.meta_json.len() > 256 * 1024 || self.roster.len() > 4096
            || self.round_id.len() > 65535 || self.mode.len() > 65535
            || self.roster.iter().any(|r| r.name.len() > 65535)
        {
            j.failed.store(true, Ordering::Release);
            tracing::error!(tick, "replay journal batch budget exceeded");
            return;
        }
        let mut lengths = Vec::with_capacity(c.blocks.len());
        let mut deltas = Vec::new();
        for (i, rows) in blocks.into_iter().enumerate() {
            let start = c.blocks.get(i).copied().unwrap_or_default();
            if start > rows.len() || rows.len() - start > MAX_DELTAS - deltas.len() {
                j.failed.store(true, Ordering::Release);
                tracing::error!(tick, "replay journal sink reset or block budget exceeded");
                return;
            }
            bytes += std::mem::size_of_val(&rows[start..]);
            if bytes > MAX_FRAME {
                j.failed.store(true, Ordering::Release);
                tracing::error!(tick, "replay journal block batch budget exceeded");
                return;
            }
            lengths.push(rows.len());
            deltas.extend_from_slice(&rows[start..]);
        }
        if lengths.len() < c.blocks.len() {
            j.failed.store(true, Ordering::Release);
            tracing::error!(tick, "missing replay journal sink");
            return;
        }
        let header = ReplayHeader {
            mc_data_version: self.mc_data_version,
            round_id: self.round_id.clone(), mode: self.mode.clone(),
            started_at_ms: self.started_at_ms, duration_ticks: tick,
            origin_x: self.region.center_x() - self.offset_x,
            origin_z: self.region.center_z() - self.offset_z,
            half_size: self.region.half_size(), arena_sha256: self.arena_sha256,
            roster: self.roster.clone(), seeds: self.seeds,
        };
        let frame = Box::new(Frame {
            data: batch!(self, c, header, deltas, j.meta_dirty),
            flags: if j.meta_dirty { UPDATE_META } else { 0 },
        });
        let Some(tx) = &j.tx else { return };
        match tx.try_send(frame) {
            Ok(()) => {
                j.delayed = false;
                j.meta_dirty = false;
                j.cursor = Cursor {
                    poses: self.poses.len(), events: self.events.len(),
                    projectiles: self.projectiles.len(), mobs: self.mobs.len(),
                    markers: self.markers.len(), item_meta: self.item_meta.len(),
                    inv_deltas: self.inv_deltas.len(), hud_deltas: self.hud_deltas.len(),
                    blocks: lengths,
                };
            }
            Err(mpsc::TrySendError::Full(_)) => {
                if !j.delayed {
                    tracing::warn!(tick, "replay journal queue full; retaining unsent records");
                    j.delayed = true;
                }
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                j.failed.store(true, Ordering::Release);
                tracing::error!(tick, "replay journal disconnected");
            }
        }
    }

    pub fn take_journal(&mut self) -> Option<JournalSeal> {
        self.journal.take()
    }
}

impl JournalSeal {
    /// Writer thread only, before sorting or coalescing any of the tracks.
    pub fn seal(&mut self, replay: &ReplayFile) {
        let Some(tx) = self.tx.take() else { return };
        if !self.failed.load(Ordering::Acquire) {
            let c = &self.cursor;
            // Disarmed sinks are concatenated without boundaries. If any grew
            // since the last sample, replace the block track atomically rather
            // than guessing offsets from the dimension (which can repeat).
            let written = c.blocks.iter().sum::<usize>();
            let overflow = replay.deltas.len() > MAX_DELTAS;
            let replace = overflow
                || written > replay.deltas.len()
                || (c.blocks.len() > 1 && written != replay.deltas.len());
            let deltas = if replace {
                // Replace atomically with a bounded prefix so overflow runs keep
                // this final frame's poses/events/markers/other tracks.
                replay.deltas[..replay.deltas.len().min(MAX_DELTAS)].to_vec()
            } else {
                replay.deltas[written..].to_vec()
            };
            let frame = Frame {
                data: batch!(replay, c, replay.header.clone(), deltas, true),
                flags: UPDATE_META | if replace { REPLACE_BLOCKS } else { 0 },
            };
            if tx.send(Box::new(frame)).is_err() {
                tracing::error!("replay journal tail not accepted");
            }
        }
        drop(tx);
        if let Some(worker) = self.worker.take() {
            match worker.join() {
                Ok(path) => self.path = path,
                Err(_) => tracing::error!("replay journal worker panicked"),
            }
        }
    }

    /// Call only after the final archive has been durably published.
    pub fn committed(self) {
        if let Some(path) = self.path {
            remove(&path);
        }
    }

    /// Explicit cancellation (including below-minimum runs). The receiver
    /// removes only the file it created, even if its queue was full.
    pub fn discard(self) {
        self.discard.store(true, Ordering::Release);
    }
}

fn remove(path: &Path) {
    if let Err(err) = std::fs::remove_file(path) {
        tracing::warn!(%err, path = %path.display(), "could not remove replay journal");
    }
}

fn spool(path: PathBuf, rx: mpsc::Receiver<Box<Frame>>, discard: &AtomicBool, failed: &AtomicBool) -> Option<PathBuf> {
    let open = || {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        OpenOptions::new().create_new(true).write(true).open(&path)
    };
    let mut file = match open() {
        Ok(file) => file,
        Err(err) => {
            failed.store(true, Ordering::Release);
            tracing::error!(%err, path = %path.display(), "cannot open replay journal");
            return None;
        }
    };
    let mut chain = Chain::default();
    let mut write_failed = false;
    for frame in rx {
        if discard.load(Ordering::Acquire) { break; }
        // A producer-side budget failure must not invalidate earlier frames
        // still waiting in the queue. Never append past a failed disk write.
        if !write_failed && let Err(err) = chain.append(&mut file, *frame) {
            write_failed = true;
            failed.store(true, Ordering::Release);
            tracing::error!(%err, path = %path.display(), "replay journal incomplete; preserving prefix");
        }
    }
    drop(file);
    if discard.load(Ordering::Acquire) {
        remove(&path);
        None
    } else {
        Some(path)
    }
}

#[derive(Default)]
struct Chain {
    previous: [u8; 32],
    count: u32,
    bytes: u64,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid or over-budget replay journal frame")
}

impl Chain {
    fn digest(&self, prefix: &[u8], raw: &[u8]) -> [u8; 32] {
        Sha256::new().chain_update(self.previous).chain_update(prefix).chain_update(raw).finalize().into()
    }

    fn reserve(&mut self, len: usize) -> io::Result<()> {
        self.bytes += 9 + len as u64 + 32;
        self.count += 1;
        if self.bytes > MAX_DISK || self.count > MAX_FRAMES || !(6..=MAX_FRAME).contains(&len) {
            return Err(invalid());
        }
        Ok(())
    }

    fn append(&mut self, file: &mut File, mut frame: Frame) -> io::Result<()> {
        let data = &mut frame.data;
        if data.deltas.len() > MAX_DELTAS || data.header.roster.len() > 4096
            || data.meta_json.len() > 256 * 1024
            || data.item_meta.iter().any(|m| m.custom_name.len() > 65535 || m.detail.len() > 65535)
            || data.deltas.iter().any(|d| {
                i16::try_from(i64::from(d.x) - i64::from(data.header.origin_x)).is_err()
                    || i16::try_from(i64::from(d.z) - i64::from(data.header.origin_z)).is_err()
            })
        { return Err(invalid()); }
        if !data.deltas.is_sorted_by_key(|d| d.tick) {
            data.deltas.sort_by_key(|d| d.tick);
        }
        let raw = data.encode_raw();
        self.reserve(raw.len())?;
        let mut prefix = [0; 9];
        prefix[..4].copy_from_slice(MAGIC);
        prefix[4] = frame.flags;
        prefix[5..].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        self.previous = self.digest(&prefix, &raw);
        file.write_all(&prefix)?;
        file.write_all(&raw)?;
        file.write_all(&self.previous)?;
        file.sync_data()
    }

    fn read(&mut self, file: &mut File) -> io::Result<Frame> {
        let mut prefix = [0; 9];
        file.read_exact(&mut prefix)?;
        if &prefix[..4] != MAGIC || prefix[4] & !(REPLACE_BLOCKS | UPDATE_META) != 0 { return Err(invalid()); }
        let len = u32::from_le_bytes(prefix[5..].try_into().unwrap()) as usize;
        self.reserve(len)?;
        let mut raw = vec![0; len];
        file.read_exact(&mut raw)?;
        let mut digest = [0; 32];
        file.read_exact(&mut digest)?;
        if digest != self.digest(&prefix, &raw) || raw[..4] != crate::BCREPLAY_MAGIC
            || raw[4..6] != crate::FORMAT_VERSION.to_le_bytes()
        { return Err(invalid()); }
        self.previous = digest;
        let data = ReplayFile::decode_raw(&raw).map_err(|_| invalid())?;
        Ok(Frame { data, flags: prefix[4] })
    }
}

fn merge(out: &mut ReplayFile, frame: Frame) -> io::Result<()> {
    let next = frame.data;
    let replace = frame.flags & REPLACE_BLOCKS != 0;
    if next.header.round_id != out.header.round_id || next.header.started_at_ms != out.header.started_at_ms
        || next.header.duration_ticks < out.header.duration_ticks || next.header.roster.len() > 4096
        || next.embedded_arena.is_some() || next.meta_json.len() > 256 * 1024
        || next.deltas.len() > MAX_DELTAS
        || out.poses.len() + next.poses.len() > MAX_POSES
        || out.events.len() + next.events.len() > MAX_EVENTS
        || out.projectiles.len() + next.projectiles.len() > MAX_PROJECTILES
        || out.mobs.len() + next.mobs.len() > MAX_MOBS
        || out.markers.len() + next.markers.len() > crate::v8::MARKER_LIMIT
        || out.item_meta.len() + next.item_meta.len() > MAX_ITEM_META
        || out.inv_deltas.len() + next.inv_deltas.len() > MAX_INV_DELTAS
        || out.hud_deltas.len() + next.hud_deltas.len() > MAX_HUD_DELTAS
        || next.inv_deltas.iter().any(|d| {
            let n = out.item_meta.len() + next.item_meta.len();
            d.inv_slot as usize >= INV_SLOTS || d.old_item.meta_id as usize > n || d.new_item.meta_id as usize > n
        })
    { return Err(invalid()); }
    out.header = next.header;
    if frame.flags & UPDATE_META != 0 { out.meta_json = next.meta_json; }
    if replace {
        out.deltas = next.deltas;
    } else {
        // Keep recovery bounded while still merging later frames and tracks.
        let room = MAX_DELTAS.saturating_sub(out.deltas.len());
        out.deltas.extend(next.deltas.into_iter().take(room));
    }
    out.poses.extend(next.poses);
    out.events.extend(next.events);
    out.projectiles.extend(next.projectiles);
    out.mobs.extend(next.mobs);
    out.markers.extend(next.markers);
    out.item_meta.extend(next.item_meta);
    out.inv_deltas.extend(next.inv_deltas);
    out.hud_deltas.extend(next.hud_deltas);
    Ok(())
}

/// Read an interrupted local spool without modifying it. Never skip a torn or
/// corrupt record to resume later in the file, and never infer a win from a
/// summary that reached the journal but not the final archive.
pub fn recover_journal(path: &Path) -> io::Result<ReplayFile> {
    let mut file = File::open(path)?;
    let mut chain = Chain::default();
    let mut out = chain.read(&mut file)?.data;
    if out.embedded_arena.is_some() || out.item_meta.len() > MAX_ITEM_META
        || out.header.roster.len() > 4096 || out.meta_json.len() > 256 * 1024
    { return Err(invalid()); }
    loop {
        match chain.read(&mut file) {
            Ok(frame) => {
                if merge(&mut out, frame).is_err() { break; }
            }
            Err(err) if matches!(err.kind(), io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData) => break,
            Err(err) => return Err(err),
        }
    }
    if !out.deltas.is_sorted_by_key(|d| d.tick) { out.deltas.sort_by_key(|d| d.tick); }
    let mut meta = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&out.meta_json)
        .unwrap_or_default();
    meta.insert("won".into(), false.into());
    meta.insert("result".into(), "interrupted".into());
    meta.insert("incomplete".into(), true.into());
    meta.insert("gap_after_tick".into(), out.header.duration_ticks.into());
    out.meta_json = serde_json::Value::Object(meta).to_string();
    if out.markers.len() < crate::v8::MARKER_LIMIT {
        out.markers.push(ReplayMarker {
            tick: out.header.duration_ticks, kind: "archive.gap".into(),
            label: "recording interrupted".into(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorder() -> MatchRecorder {
        MatchRecorder::new_normalized(
            0, 100, "../not-a-filename".into(), "test".into(), 900,
            ReplayRegion::default(), 0, 0, r#"{"origin":7}"#.into(),
        )
    }

    fn change(tick: u32, dim: u8) -> BlockDelta {
        BlockDelta { tick, dim, x: 1, y: 65, z: 2, old_state: 2, new_state: 3 }
    }

    #[test]
    fn interrupted_tail_recovers_last_whole_batch_and_dictionary() {
        let mut r = recorder();
        r.set_seeds([123, 456, 789]);
        r.set_seed(3, 900);
        r.intern_player([1; 16], "first", 1);
        r.start_journal(&std::env::temp_dir());
        let a = [change(0, 3), change(19, 3)];
        let b = [change(1, 0), change(18, 0)];
        let id = r.intern_item_meta("named", "", true);
        r.sample_border_dim(0, 3, 0., 0., 12.);
        r.sample_border_dim(0, 2, 0., 0., 12.);
        r.journal_tick(1, [&a[..1], &b[..1]]);
        let mut slots = [ItemSlot::EMPTY; INV_SLOTS];
        slots[3] = ItemSlot { item_id: 1, count: 2, meta_id: id };
        r.record_inventory_snapshot(19, 0, 1, slots);
        r.intern_player_or_update([1; 16], "updated", 2);
        r.journal_tick(21, [&a[..], &b[..]]);
        r.set_meta_json(r#"{"won":true,"result":"won"}"#.into());
        r.push_marker(22, "end".into(), "tail".into());
        let mut seal = r.take_journal().unwrap();
        let replay = r.finalize(vec![a[0], a[1], change(22, 3), b[0], b[1]], 22, false);
        seal.seal(&replay);
        let path = seal.path.clone().unwrap();
        let full = recover_journal(&path).unwrap();
        assert_eq!(full.deltas, [a[0], b[0], b[1], a[1], change(22, 3)]);
        assert_eq!(full.markers[0].kind, "end");
        let meta: serde_json::Value = serde_json::from_str(&full.meta_json).unwrap();
        assert_eq!(meta["won"], false);
        assert_eq!(meta["result"], "interrupted");
        let mut raw = std::fs::read(&path).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        for len in [raw.len(), raw.len() - 33] {
            std::fs::write(&path, &raw[..len]).unwrap();
            let prefix = recover_journal(&path).unwrap();
            assert_eq!(prefix.header.duration_ticks, 21);
            assert_eq!(prefix.header.seeds, [123, 456, 789]);
            assert_eq!(prefix.header.roster[0].name, "updated");
            assert_eq!(prefix.events.len(), 2);
            assert_eq!(prefix.deltas, [a[0], b[0], b[1], a[1]]);
            assert_eq!(prefix.item_meta[0].custom_name, "named");
            assert_eq!(prefix.inv_deltas[0].new_item, slots[3]);
            assert_eq!(prefix.markers[0].kind, "archive.gap");
            assert_eq!(serde_json::from_str::<serde_json::Value>(&prefix.meta_json).unwrap()["origin"], 7);
            prefix.encode_v8().unwrap();
        }
        seal.committed();
        assert!(!path.exists());
    }

    #[test]
    fn cancellation_closes_worker_without_waiting_for_queue_space() {
        let mut r = recorder();
        r.start_journal(&std::env::temp_dir());
        let mut seal = r.take_journal().unwrap();
        let handle = seal.worker.take().unwrap();
        seal.discard();
        assert!(handle.join().unwrap().is_none());
    }

    #[test]
    fn recovery_caps_overflow_deltas_and_keeps_final_tracks() {
        let mut r = recorder();
        r.start_journal(&std::env::temp_dir());
        let count = MAX_DELTAS + 4;
        let deltas: Vec<BlockDelta> = (0..count)
            .map(|i| BlockDelta {
                tick: 1,
                dim: (i % 2) as u8,
                x: (i % 1024) as i32,
                y: (64 + ((i / 1024) % 64)) as i16,
                z: (i / 65536) as i32,
                old_state: 1,
                new_state: 2,
            })
            .collect();
        // Frames written before seal accumulate past MAX_DELTAS without replacement.
        r.journal_tick(1, [&deltas[..MAX_DELTAS]]);
        r.journal_tick(21, [&deltas[..count]]);
        // The final non-delta track must survive the capped replacement frame.
        r.push_marker(22, "end".into(), "tail".into());
        let mut seal = r.take_journal().unwrap();
        let replay = r.finalize(deltas, 22, false);
        seal.seal(&replay);
        let path = seal.path.clone().unwrap();
        let full = recover_journal(&path).unwrap();
        assert_eq!(full.deltas.len(), MAX_DELTAS);
        assert_eq!(full.header.duration_ticks, 22);
        assert!(full.markers.iter().any(|m| m.kind == "end" && m.label == "tail"));
        assert!(full.markers.iter().any(|m| m.kind == "archive.gap"));
        assert!(full.markers.is_sorted_by_key(|m| m.tick));
        let meta: serde_json::Value = serde_json::from_str(&full.meta_json).unwrap();
        assert_eq!(meta["incomplete"], true);
        seal.committed();
        assert!(!path.exists());
    }

    #[test]
    fn v8_marker_budget_keeps_fidelity_and_exposes_overflow() {
        let mut r = recorder();
        r.start_journal(&std::env::temp_dir());
        for tick in 0..=MAX_MARKERS as u32 {
            r.push_marker(tick, "use".into(), "action".into());
        }
        assert_eq!(r.marker_count(), MAX_MARKERS + 1);
        r.push_marker(5000, "use".into(), "x".repeat(65536));
        r.push_marker(5001, "use".into(), "x".repeat(65536));
        assert_eq!(r.markers.last().unwrap().kind, "archive.gap");
        assert_eq!(r.marker_count(), MAX_MARKERS + 2);
        let mut seal = r.take_journal().unwrap();
        let worker = seal.worker.take().unwrap();
        seal.discard();
        assert!(worker.join().unwrap().is_none());
    }
}
