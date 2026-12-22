//! Tick-thread multi-slot block-delta sink and match/run replay recorder.
//!
//! Designed for zero-cost when idle and bounded, allocation-free recording on
//! the 20 TPS tick thread at 50+ players:
//! - [`BlockDeltaSink`] sits on `beichen_world::World` right next to
//!   `BlockJournal`, guarded by a single `slots.is_empty()` fast check.
//! - Supports both legacy single-match recording (`id = 0`) and multiple
//!   concurrent PvE slot recordings in the same dimension (`begin_slot(id, ...)`).
//! - [`MatchRecorder`] accumulates player poses, projectiles, 10 Hz mobs,
//!   discrete combat/border events, and PvE milestone markers, then hands
//!   ownership to a background thread on round/run end via O(1) move.

use rustc_hash::{FxHashMap, FxHashSet};

mod journal;
pub use journal::{JournalSeal, recover_journal};

use crate::format::{
    ArenaSnapshot, BlockDelta, HudDelta, HudState, INV_SLOTS, InvDelta, ItemMetaEntry, ItemSlot,
    MobSample, PoseSample, ProjectileSample, ReplayEvent, ReplayFile, ReplayHeader, ReplayMarker,
    RosterEntry, dimension, item_meta_flags,
};

/// Hard cap on recorded block deltas per round/run (supports tick-0 pre-match diffs + 2h 50p UHC).
pub const MAX_DELTAS: usize = 1_048_576;
/// Hard cap on recorded pose samples per round/run (supports 2h 50p UHC).
pub const MAX_POSES: usize = 4_194_304;
/// Hard cap on discrete combat/swing/border events per round/run (supports 2h 50p UHC).
pub const MAX_EVENTS: usize = 1_048_576;
/// Hard cap on 20 Hz transient projectile samples per round/run.
pub const MAX_PROJECTILES: usize = 524_288;
/// Hard cap on 10 Hz / 5 Hz living mob samples per run (supports 2h 50p UHC).
pub const MAX_MOBS: usize = 2_097_152;
/// Hard cap on named timeline markers per run.
pub const MAX_MARKERS: usize = 4_096;
/// Hard cap on total UTF-8 bytes across marker `kind` + `label` strings in v8 replays (96 MiB).
pub const MARKER_BYTES_LIMIT: usize = 96 * 1024 * 1024;
/// Hard cap on deduplicated item-metadata signatures per replay (v6+).
pub const MAX_ITEM_META: usize = 4_096;
/// Hard cap on bidirectional inventory slot deltas per replay (v6+, supports 2h 50p UHC).
pub const MAX_INV_DELTAS: usize = 1_048_576;
/// Hard cap on bidirectional HUD state deltas per replay (v6+, supports 2h 50p UHC).
pub const MAX_HUD_DELTAS: usize = 1_048_576;

/// Inclusive world-space box for scoped block-delta recording.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplayRegion {
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub min_z: i32,
    pub max_z: i32,
}

impl ReplayRegion {
    #[inline]
    pub fn contains(&self, x: i32, y: i32, z: i32) -> bool {
        x >= self.min_x
            && x <= self.max_x
            && z >= self.min_z
            && z <= self.max_z
            && y >= self.min_y
            && y <= self.max_y
    }

    pub fn center_x(&self) -> i32 {
        ((i64::from(self.min_x) + i64::from(self.max_x)) / 2) as i32
    }

    pub fn center_z(&self) -> i32 {
        ((i64::from(self.min_z) + i64::from(self.max_z)) / 2) as i32
    }

    pub fn half_size(&self) -> u16 {
        let hx = (i64::from(self.max_x) - i64::from(self.min_x)).abs() / 2;
        let hz = (i64::from(self.max_z) - i64::from(self.min_z)).abs() / 2;
        hx.max(hz).min(i64::from(u16::MAX)) as u16
    }
}

struct SlotDeltaState {
    id: u64,
    dim: u8,
    region: ReplayRegion,
    /// Optional coordinate offset subtracted from recorded world `(x, z)` so
    /// deltas align directly with a slot-local `(0, 0)` CoW `ArenaSnapshot`.
    offset_x: i32,
    offset_z: i32,
    current_tick: u32,
    /// Optional chunk allowlist (`(cx, cz)` in world chunk coordinates). When
    /// `Some`, only mutations inside already-captured chunks are recorded so
    /// uncaptured chunks in live-world UHC matches never consume delta budget.
    allowed_chunks: Option<FxHashSet<(i32, i32)>>,
    deltas: Vec<BlockDelta>,
    overflowed: bool,
}

/// Low-overhead multi-slot block-mutation sink mounted on `World` next to `BlockJournal`.
#[derive(Default)]
pub struct BlockDeltaSink {
    slots: Vec<SlotDeltaState>,
    /// Nesting depth of suppressed mutation scopes (e.g. cosmetic random-tick
    /// plant/soil growth). While `> 0`, [`Self::record`] is a fast no-op.
    suppress_depth: u32,
}

impl BlockDeltaSink {
    /// Start recording block changes for a named slot ID inside `region` in
    /// Overworld (`dim = 0`), subtracting `(offset_x, offset_z)`.
    pub fn begin_slot(
        &mut self,
        id: u64,
        region: ReplayRegion,
        offset_x: i32,
        offset_z: i32,
    ) {
        self.begin_slot_with_dim(id, dimension::OVERWORLD, region, offset_x, offset_z);
    }

    /// Start recording block changes for a named slot ID inside `region` for a
    /// specific replay dimension (`0 = Overworld, 1 = Nether, 2 = End, 3 = Lobby`),
    /// subtracting `(offset_x, offset_z)` from each recorded block coordinate.
    pub fn begin_slot_with_dim(
        &mut self,
        id: u64,
        dim: u8,
        region: ReplayRegion,
        offset_x: i32,
        offset_z: i32,
    ) {
        self.begin_slot_inner(id, dim, region, offset_x, offset_z, None);
    }

    /// Start recording block changes for a live-world slot that only accepts
    /// deltas inside explicitly captured chunks registered via [`Self::allow_chunk`]
    /// / [`Self::allow_chunks`].
    pub fn begin_live_slot_with_dim(
        &mut self,
        id: u64,
        dim: u8,
        region: ReplayRegion,
        offset_x: i32,
        offset_z: i32,
    ) {
        self.begin_slot_inner(
            id,
            dim,
            region,
            offset_x,
            offset_z,
            Some(FxHashSet::default()),
        );
    }

    fn begin_slot_inner(
        &mut self,
        id: u64,
        dim: u8,
        region: ReplayRegion,
        offset_x: i32,
        offset_z: i32,
        allowed_chunks: Option<FxHashSet<(i32, i32)>>,
    ) {
        let dim = dimension::clamp(dim);
        if let Some(existing) = self.slots.iter_mut().find(|s| s.id == id) {
            existing.dim = dim;
            existing.region = region;
            existing.offset_x = offset_x;
            existing.offset_z = offset_z;
            existing.current_tick = 0;
            existing.allowed_chunks = allowed_chunks;
            existing.deltas.clear();
            existing.overflowed = false;
            return;
        }
        self.slots.push(SlotDeltaState {
            id,
            dim,
            region,
            offset_x,
            offset_z,
            current_tick: 0,
            allowed_chunks,
            deltas: Vec::with_capacity(4_096),
            overflowed: false,
        });
    }

    /// Allow deltas in chunk `(cx, cz)` for a live-world slot `id`.
    #[inline]
    pub fn allow_chunk(&mut self, id: u64, cx: i32, cz: i32) {
        if let Some(s) = self.slots.iter_mut().find(|s| s.id == id)
            && let Some(ref mut allowed) = s.allowed_chunks
        {
            allowed.insert((cx, cz));
        }
    }

    /// Allow deltas in a batch of `(cx, cz)` chunks for a live-world slot `id`.
    pub fn allow_chunks(&mut self, id: u64, chunks: &[(i32, i32)]) {
        if chunks.is_empty() {
            return;
        }
        if let Some(s) = self.slots.iter_mut().find(|s| s.id == id)
            && let Some(ref mut allowed) = s.allowed_chunks
        {
            allowed.extend(chunks.iter().copied());
        }
    }

    /// Temporarily suppress recording (e.g. during cosmetic random-tick growth).
    /// Must be paired with [`Self::pop_suppress`].
    #[inline]
    pub fn push_suppress(&mut self) {
        self.suppress_depth = self.suppress_depth.saturating_add(1);
    }

    /// End a suppression scope started with [`Self::push_suppress`].
    #[inline]
    pub fn pop_suppress(&mut self) {
        self.suppress_depth = self.suppress_depth.saturating_sub(1);
    }

    #[inline]
    pub fn is_suppressed(&self) -> bool {
        self.suppress_depth > 0
    }

    /// Update the relative tick for `id`.
    #[inline]
    pub fn set_slot_tick(&mut self, id: u64, rel_tick: u32) {
        if let Some(s) = self.slots.iter_mut().find(|s| s.id == id) {
            s.current_tick = rel_tick;
        }
    }

    /// Append-only history until this slot is finished or restarted.
    pub fn slot_deltas(&self, id: u64) -> &[BlockDelta] {
        self.slots.iter().find(|s| s.id == id).map_or(&[], |s| &s.deltas)
    }

    /// Disarm recording for `id` and take ownership of its recorded deltas in O(1).
    pub fn finish_slot(&mut self, id: u64) -> Vec<BlockDelta> {
        if let Some(pos) = self.slots.iter().position(|s| s.id == id) {
            self.slots.swap_remove(pos).deltas
        } else {
            Vec::new()
        }
    }

    /// Legacy single-match API (uses reserved slot `id = 0` with zero offset).
    pub fn begin(&mut self, region: ReplayRegion) {
        self.begin_slot(0, region, 0, 0);
    }

    #[inline]
    pub fn active(&self) -> bool {
        !self.slots.is_empty()
    }

    #[inline]
    pub fn region(&self) -> Option<ReplayRegion> {
        self.slots.iter().find(|s| s.id == 0).map(|s| s.region)
    }

    #[inline]
    pub fn set_tick(&mut self, rel_tick: u32) {
        self.set_slot_tick(0, rel_tick);
    }

    #[inline]
    pub fn wants(&self, x: i32, y: i32, z: i32) -> bool {
        if self.slots.is_empty() || self.suppress_depth > 0 {
            return false;
        }
        let cx = x >> 4;
        let cz = z >> 4;
        self.slots.iter().any(|s| {
            s.region.contains(x, y, z)
                && s.allowed_chunks
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(&(cx, cz)))
        })
    }

    /// Record one real block change (`old_state != new_state`) into any active
    /// slot whose region (and optional captured-chunk allowlist) contains `(x, y, z)`.
    #[inline]
    pub fn record(&mut self, x: i32, y: i32, z: i32, old_state: u16, new_state: u16) {
        if old_state == new_state || self.slots.is_empty() || self.suppress_depth > 0 {
            return;
        }
        let cx = x >> 4;
        let cz = z >> 4;
        let y16 = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        for s in &mut self.slots {
            if !s.region.contains(x, y, z) {
                continue;
            }
            if let Some(ref allowed) = s.allowed_chunks
                && !allowed.contains(&(cx, cz))
            {
                continue;
            }
            if s.deltas.len() >= MAX_DELTAS {
                if !s.overflowed {
                    s.overflowed = true;
                    tracing::warn!(
                        slot_id = s.id,
                        cap = MAX_DELTAS,
                        "replay block-delta sink cap reached; dropping further deltas for this slot"
                    );
                }
                continue;
            }
            s.deltas.push(BlockDelta {
                tick: s.current_tick,
                dim: s.dim,
                x: x - s.offset_x,
                y: y16,
                z: z - s.offset_z,
                old_state,
                new_state,
            });
        }
    }

    pub fn len(&self) -> usize {
        self.slots.iter().map(|s| s.deltas.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Legacy single-match finish (`id = 0`).
    pub fn finish(&mut self) -> Vec<BlockDelta> {
        self.finish_slot(0)
    }
}

/// Active match/run recorder owned by `Server` while a round or PvE run is in progress.
pub struct MatchRecorder {
    pub start_server_tick: u64,
    pub mc_data_version: u32,
    pub round_id: String,
    pub mode: String,
    pub started_at_ms: u64,
    pub region: ReplayRegion,
    /// Coordinate offset subtracted when recording into a normalized `(0, 0)` arena.
    pub offset_x: i32,
    pub offset_z: i32,
    pub initial_arena: Option<ArenaSnapshot>,
    pub arena_sha256: [u8; 32],
    roster: Vec<RosterEntry>,
    slot_by_uuid: FxHashMap<[u8; 16], u16>,
    poses: Vec<PoseSample>,
    events: Vec<ReplayEvent>,
    projectiles: Vec<ProjectileSample>,
    mobs: Vec<MobSample>,
    markers: Vec<ReplayMarker>,
    marker_bytes: usize,
    marker_overflow: bool,
    journal: Option<JournalSeal>,
    meta_json: String,
    last_border: [Option<(f32, f32, f32)>; 4],
    // v6: per-player 41-slot inventory & HUD delta tracking
    item_meta: Vec<ItemMetaEntry>,
    item_meta_index: FxHashMap<ItemMetaEntry, u16>,
    inv_deltas: Vec<InvDelta>,
    hud_deltas: Vec<HudDelta>,
    last_inv_state_id: FxHashMap<u16, i32>,
    last_inv: FxHashMap<u16, [ItemSlot; INV_SLOTS]>,
    last_hud: FxHashMap<u16, HudState>,
    // v7: worldgen seeds [Overworld, Nether, End]
    seeds: [i64; 3],
}

impl MatchRecorder {
    pub fn new(
        start_server_tick: u64,
        mc_data_version: u32,
        round_id: String,
        mode: String,
        started_at_ms: u64,
        region: ReplayRegion,
        initial_arena: ArenaSnapshot,
    ) -> Self {
        let arena_sha256 = initial_arena.sha256();
        Self {
            start_server_tick,
            mc_data_version,
            round_id,
            mode,
            started_at_ms,
            region,
            offset_x: 0,
            offset_z: 0,
            initial_arena: Some(initial_arena),
            arena_sha256,
            roster: Vec::with_capacity(32),
            slot_by_uuid: FxHashMap::default(),
            poses: Vec::with_capacity(32_768),
            events: Vec::with_capacity(1024),
            projectiles: Vec::with_capacity(4096),
            mobs: Vec::new(),
            markers: Vec::new(),
            marker_bytes: 0,
            marker_overflow: false,
            journal: None,
            meta_json: String::new(),
            last_border: [None; 4],
            item_meta: Vec::new(),
            item_meta_index: FxHashMap::default(),
            inv_deltas: Vec::with_capacity(4_096),
            hud_deltas: Vec::with_capacity(2_048),
            last_inv_state_id: FxHashMap::default(),
            last_inv: FxHashMap::default(),
            last_hud: FxHashMap::default(),
            seeds: [0i64; 3],
        }
    }

    /// Create a lightweight normalized run recorder (used for PvE runs where the
    /// `.bcarena` is converted & hashed off-thread from a CoW `RegionSnapshot`
    /// and all coordinates are normalized by `-(offset_x, offset_z)`).
    #[allow(clippy::too_many_arguments)]
    pub fn new_normalized(
        start_server_tick: u64,
        mc_data_version: u32,
        round_id: String,
        mode: String,
        started_at_ms: u64,
        region: ReplayRegion,
        offset_x: i32,
        offset_z: i32,
        meta_json: String,
    ) -> Self {
        Self {
            start_server_tick,
            mc_data_version,
            round_id,
            mode,
            started_at_ms,
            region,
            offset_x,
            offset_z,
            initial_arena: None,
            arena_sha256: [0u8; 32],
            roster: Vec::with_capacity(16),
            slot_by_uuid: FxHashMap::default(),
            poses: Vec::with_capacity(8_192),
            events: Vec::with_capacity(512),
            projectiles: Vec::with_capacity(512),
            mobs: Vec::with_capacity(4_096),
            markers: Vec::with_capacity(64),
            marker_bytes: 0,
            marker_overflow: false,
            journal: None,
            meta_json,
            last_border: [None; 4],
            item_meta: Vec::new(),
            item_meta_index: FxHashMap::default(),
            inv_deltas: Vec::with_capacity(4_096),
            hud_deltas: Vec::with_capacity(2_048),
            last_inv_state_id: FxHashMap::default(),
            last_inv: FxHashMap::default(),
            last_hud: FxHashMap::default(),
            seeds: [0i64; 3],
        }
    }

    pub fn roster(&self) -> &[RosterEntry] {
        &self.roster
    }

    pub fn pose_count(&self) -> usize {
        self.poses.len()
    }

    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    pub fn projectile_count(&self) -> usize {
        self.projectiles.len()
    }

    pub fn mob_count(&self) -> usize {
        self.mobs.len()
    }

    pub fn marker_count(&self) -> usize {
        self.markers.len()
    }

    pub fn inv_delta_count(&self) -> usize {
        self.inv_deltas.len()
    }

    pub fn hud_delta_count(&self) -> usize {
        self.hud_deltas.len()
    }

    /// Intern a non-plain item's metadata (custom name, enchants/potion detail, glint)
    /// into the per-replay deduplicated table, returning its 1-based `meta_id`.
    /// Returns `0` when all fields are empty/default or the cap is reached.
    pub fn intern_item_meta(&mut self, custom_name: &str, detail: &str, glint: bool) -> u16 {
        let flags = if glint { item_meta_flags::GLINT } else { 0 };
        if custom_name.is_empty() && detail.is_empty() && flags == 0 {
            return 0;
        }
        let key = ItemMetaEntry {
            custom_name: custom_name.to_owned(),
            detail: detail.to_owned(),
            flags,
        };
        if let Some(&id) = self.item_meta_index.get(&key) {
            return id;
        }
        if self.item_meta.len() >= MAX_ITEM_META {
            return 0;
        }
        let id = (self.item_meta.len() + 1) as u16;
        self.item_meta.push(key.clone());
        self.item_meta_index.insert(key, id);
        id
    }

    /// Fast O(1) check whether a player's `Inventory::state_id` changed since their
    /// last recorded inventory snapshot (or they haven't been snapshotted yet).
    #[inline]
    pub fn inventory_needs_sample(&self, player_slot: u16, state_id: i32) -> bool {
        self.last_inv_state_id.get(&player_slot) != Some(&state_id)
    }

    /// Diff a player's 41 survival slots against their shadow copy and emit
    /// bidirectional [`InvDelta`]s only for slots that actually changed.
    pub fn record_inventory_snapshot(
        &mut self,
        tick: u32,
        player_slot: u16,
        state_id: i32,
        current: [ItemSlot; INV_SLOTS],
    ) {
        self.last_inv_state_id.insert(player_slot, state_id);
        let prev = self
            .last_inv
            .entry(player_slot)
            .or_insert([ItemSlot::EMPTY; INV_SLOTS]);
        for (i, &new_item) in current.iter().enumerate() {
            let old_item = prev[i];
            if old_item != new_item {
                prev[i] = new_item;
                if self.inv_deltas.len() < MAX_INV_DELTAS {
                    self.inv_deltas.push(InvDelta {
                        tick,
                        player_slot,
                        inv_slot: i as u8,
                        old_item,
                        new_item,
                    });
                }
            }
        }
    }

    /// Record a player's HUD state (`selected_hotbar`, `food`, `xp_level`) only
    /// when it differs from their last recorded [`HudState`].
    pub fn sample_hud(&mut self, tick: u32, player_slot: u16, new: HudState) {
        let prev = self.last_hud.get(&player_slot).copied();
        if prev == Some(new) {
            return;
        }
        let old = prev.unwrap_or_default();
        self.last_hud.insert(player_slot, new);
        if self.hud_deltas.len() < MAX_HUD_DELTAS {
            self.hud_deltas.push(HudDelta {
                tick,
                player_slot,
                old,
                new,
            });
        }
    }

    #[inline]
    pub fn rel_tick(&self, server_tick: u64) -> u32 {
        server_tick.saturating_sub(self.start_server_tick) as u32
    }

    /// Intern a participant UUID into a compact `u16` slot.
    pub fn intern_player(&mut self, uuid: [u8; 16], name: &str, team_color_rgb: u32) -> u16 {
        if let Some(&slot) = self.slot_by_uuid.get(&uuid) {
            return slot;
        }
        let slot = self.roster.len() as u16;
        self.roster.push(RosterEntry {
            slot,
            uuid,
            name: name.to_owned(),
            team_color_rgb,
        });
        self.slot_by_uuid.insert(uuid, slot);
        slot
    }

    /// Intern a participant UUID or update their display name & team color if
    /// already rostered (e.g. UHC `/revive` into a recreated team or team change).
    pub fn intern_player_or_update(&mut self, uuid: [u8; 16], name: &str, team_color_rgb: u32) -> u16 {
        if let Some(&slot) = self.slot_by_uuid.get(&uuid) {
            if let Some(entry) = self.roster.get_mut(slot as usize) {
                if !name.is_empty() {
                    entry.name = name.to_owned();
                }
                entry.team_color_rgb = team_color_rgb;
            }
            return slot;
        }
        self.intern_player(uuid, name, team_color_rgb)
    }

    pub fn slot_of(&self, uuid: &[u8; 16]) -> Option<u16> {
        self.slot_by_uuid.get(uuid).copied()
    }

    pub fn push_pose(&mut self, sample: PoseSample) {
        if self.poses.len() < MAX_POSES {
            self.poses.push(sample);
        }
    }

    pub fn push_event(&mut self, event: ReplayEvent) {
        if self.events.len() < MAX_EVENTS {
            self.events.push(event);
        }
    }

    pub fn push_projectile(&mut self, sample: ProjectileSample) {
        if self.projectiles.len() < MAX_PROJECTILES {
            self.projectiles.push(sample);
        }
    }

    pub fn push_mob(&mut self, sample: MobSample) {
        if self.mobs.len() < MAX_MOBS {
            self.mobs.push(sample);
        }
    }

    pub fn push_marker(&mut self, tick: u32, kind: String, label: String) {
        let v8 = self.journal.is_some();
        let cap = if v8 { crate::v8::MARKER_LIMIT } else { MAX_MARKERS };
        let bytes = self.marker_bytes + kind.len() + label.len();
        if self.markers.len() < cap - usize::from(v8 && !self.marker_overflow)
            && (!v8 || (bytes <= MARKER_BYTES_LIMIT
                && kind.len() <= u16::MAX as usize && label.len() <= u16::MAX as usize))
        {
            self.marker_bytes = bytes;
            self.markers.push(ReplayMarker { tick, kind, label });
        } else if !self.marker_overflow {
            self.marker_overflow = true;
            tracing::warn!(
                run = %self.round_id,
                tick,
                count = self.markers.len(),
                cap,
                bytes,
                byte_cap = MARKER_BYTES_LIMIT,
                "replay marker budget exceeded; timeline incomplete"
            );
            if v8 {
                self.markers.push(ReplayMarker {
                    tick,
                    kind: "archive.gap".into(),
                    label: "marker budget exceeded".into(),
                });
            }
        }
    }

    pub fn set_meta_json(&mut self, meta_json: String) {
        if let Some(j) = &mut self.journal {
            j.meta_dirty = true;
        }
        self.meta_json = meta_json;
    }

    /// Emit a `Border` event in Overworld (`dim = 0`) only when center/size moved by >0.05 blocks.
    pub fn sample_border(&mut self, tick: u32, center_x: f32, center_z: f32, size: f32) {
        self.sample_border_dim(tick, dimension::OVERWORLD, center_x, center_z, size);
    }

    /// Emit a `Border` event for a specific dimension only when center/size moved by >0.05 blocks.
    pub fn sample_border_dim(
        &mut self,
        tick: u32,
        dim: u8,
        center_x: f32,
        center_z: f32,
        size: f32,
    ) {
        let dim = dimension::clamp(dim);
        let idx = dim as usize;
        let changed = match self.last_border[idx] {
            None => true,
            Some((lx, lz, ls)) => {
                (lx - center_x).abs() > 0.05
                    || (lz - center_z).abs() > 0.05
                    || (ls - size).abs() > 0.05
            }
        };
        if changed {
            self.last_border[idx] = Some((center_x, center_z, size));
            self.push_event(ReplayEvent::Border {
                tick,
                dim,
                center_x,
                center_z,
                size,
            });
        }
    }

    /// Produce the finished [`ReplayFile`] (optionally embedding the arena for
    /// single-file local playback).
    pub fn finalize(
        self,
        deltas: Vec<BlockDelta>,
        end_server_tick: u64,
        embed_arena: bool,
    ) -> ReplayFile {
        let duration_ticks = end_server_tick.saturating_sub(self.start_server_tick) as u32;
        let origin_x = self.region.center_x() - self.offset_x;
        let origin_z = self.region.center_z() - self.offset_z;
        ReplayFile {
            header: ReplayHeader {
                mc_data_version: self.mc_data_version,
                round_id: self.round_id,
                mode: self.mode,
                started_at_ms: self.started_at_ms,
                duration_ticks,
                origin_x,
                origin_z,
                half_size: self.region.half_size(),
                arena_sha256: self.arena_sha256,
                roster: self.roster,
                seeds: self.seeds,
            },
            deltas,
            poses: self.poses,
            events: self.events,
            projectiles: self.projectiles,
            mobs: self.mobs,
            markers: self.markers,
            meta_json: self.meta_json,
            embedded_arena: if embed_arena {
                self.initial_arena
            } else {
                None
            },
            item_meta: self.item_meta,
            inv_deltas: self.inv_deltas,
            hud_deltas: self.hud_deltas,
        }
    }

    /// Record raw worldgen seeds for `[Overworld, Nether, End]` in the v7 header.
    pub fn set_seeds(&mut self, seeds: [i64; 3]) {
        self.seeds = seeds;
    }

    /// Set the raw worldgen seed for a single replay dimension (`0..=2`).
    pub fn set_seed(&mut self, dim: u8, seed: i64) {
        if let Some(slot) = self.seeds.get_mut(dim as usize) {
            *slot = seed;
        }
    }
}

/// Coalesce same-tick mutations at identical `(dim, x, y, z)` coordinates:
/// - `A -> B` followed by `B -> C` within the same tick collapses to `A -> C`.
/// - Transient `A -> B -> A` roundtrips within the same tick are dropped.
/// - Raw `A -> A` no-ops are dropped.
///
/// Exact tick boundaries and chronological order across different ticks are
/// preserved so forward AND reverse `seek_tick` scrubbing remain bit-exact.
pub fn coalesce_block_deltas(deltas: Vec<BlockDelta>) -> Vec<BlockDelta> {
    if deltas.is_empty() {
        return deltas;
    }
    let mut out = Vec::with_capacity(deltas.len());
    let mut tick_buf: Vec<BlockDelta> = Vec::with_capacity(64);
    let mut tick_idx: FxHashMap<(u8, i32, i16, i32), usize> = FxHashMap::default();
    let mut cur_tick = deltas[0].tick;

    let flush = |buf: &mut Vec<BlockDelta>,
                 map: &mut FxHashMap<(u8, i32, i16, i32), usize>,
                 out: &mut Vec<BlockDelta>| {
        for d in buf.drain(..) {
            if d.old_state != d.new_state {
                out.push(d);
            }
        }
        map.clear();
    };

    for d in deltas {
        if d.old_state == d.new_state {
            continue;
        }
        if d.tick != cur_tick {
            flush(&mut tick_buf, &mut tick_idx, &mut out);
            cur_tick = d.tick;
        }
        let key = (d.dim, d.x, d.y, d.z);
        if let Some(&idx) = tick_idx.get(&key) {
            tick_buf[idx].new_state = d.new_state;
        } else {
            let idx = tick_buf.len();
            tick_buf.push(d);
            tick_idx.insert(key, idx);
        }
    }
    flush(&mut tick_buf, &mut tick_idx, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{
        ArenaChunk, ArenaSection, BCARENA_MAGIC, BCREPLAY_MAGIC, SECTION_VOXELS, dimension,
        mob_flags, mob_kind, pose_flags, projectile_kind,
    };

    fn sample_arena() -> ArenaSnapshot {
        let mut voxels = [0u16; SECTION_VOXELS];
        for z in 0..16 {
            for x in 0..16 {
                voxels[(z << 4) | x] = 9;
            }
        }
        voxels[(1 << 8) | (3 << 4) | 5] = 1;
        let sec = ArenaSection::from_voxels(4, &voxels).expect("non-empty");
        ArenaSnapshot {
            mc_data_version: 4700,
            origin_x: 0,
            origin_z: 0,
            min_cx: -1,
            max_cx: 0,
            min_cz: -1,
            max_cz: 0,
            chunks: vec![
                ArenaChunk {
                    dim: dimension::OVERWORLD,
                    cx: 0,
                    cz: 0,
                    biomes_4x4: [1; 16],
                    sections: vec![sec.clone()],
                },
                ArenaChunk {
                    dim: dimension::NETHER,
                    cx: 0,
                    cz: 0,
                    biomes_4x4: [2; 16],
                    sections: vec![sec],
                },
            ],
        }
    }

    #[test]
    fn arena_and_replay_v5_multidim_roundtrip_gzip() {
        let arena = sample_arena();
        let gz = arena.encode_gzip().expect("encode arena");
        let decoded_arena = ArenaSnapshot::decode_gzip(&gz).expect("decode arena");
        assert_eq!(arena, decoded_arena);
        assert_eq!(arena.sha256(), decoded_arena.sha256());
        assert_eq!(decoded_arena.chunks[0].dim, dimension::OVERWORLD);
        assert_eq!(decoded_arena.chunks[1].dim, dimension::NETHER);

        let region = ReplayRegion {
            min_x: -1000,
            max_x: 1000,
            min_y: -64,
            max_y: 320,
            min_z: -1000,
            max_z: 1000,
        };
        let mut ow_sink = BlockDeltaSink::default();
        let mut nether_sink = BlockDeltaSink::default();
        ow_sink.begin_slot_with_dim(1, dimension::OVERWORLD, region, 0, 0);
        nether_sink.begin_slot_with_dim(1, dimension::NETHER, region, 0, 0);
        ow_sink.set_slot_tick(1, 12);
        ow_sink.record(10, 64, -5, 0, 14);
        ow_sink.record(10, 64, -5, 14, 14); // no-op skipped
        nether_sink.set_slot_tick(1, 40);
        nether_sink.record(12, 70, 4, 87, 0);

        let mut deltas = ow_sink.finish_slot(1);
        deltas.extend(nether_sink.finish_slot(1));
        deltas.sort_by_key(|d| d.tick);
        assert_eq!(deltas.len(), 2);
        assert_eq!(deltas[0].dim, dimension::OVERWORLD);
        assert_eq!(deltas[1].dim, dimension::NETHER);

        let mut rec = MatchRecorder::new(
            1000,
            4700,
            "uhc-test-1".into(),
            "uhc".into(),
            1_795_900_000_000,
            region,
            arena,
        );
        rec.set_meta_json(r#"{"kind":"uhc","team_mode":"To2","scenarios":["CutClean"]}"#.into());
        let p0 = rec.intern_player([1u8; 16], "PlayerOne", 0xef4444);
        let p0_updated = rec.intern_player_or_update([1u8; 16], "PlayerOne", 0x3b82f6);
        assert_eq!(p0, p0_updated);

        rec.sample_border_dim(0, dimension::OVERWORLD, 0.0, 0.0, 2000.0);
        rec.sample_border_dim(0, dimension::NETHER, 0.0, 0.0, 250.0);
        rec.sample_border_dim(50, dimension::OVERWORLD, 0.0, 0.0, 2000.0); // unchanged skipped
        rec.sample_border_dim(60, dimension::OVERWORLD, 0.0, 0.0, 500.0);
        rec.push_pose(PoseSample {
            tick: 0,
            slot: p0,
            x: 10.5,
            y: 65.0,
            z: -5.25,
            yaw: 90.0,
            pitch: -15.0,
            flags: pose_flags::with_dim(pose_flags::ALIVE | pose_flags::SPRINTING, dimension::OVERWORLD),
            hp_half: 20,
            absorption: 4,
            held_item: 42,
            off_hand: 100,
            armor: [200, 201, 202, 203],
        });
        // Player portals into the Nether
        rec.push_pose(PoseSample {
            tick: 30,
            slot: p0,
            x: 12.0,
            y: 71.0,
            z: 4.0,
            yaw: 180.0,
            pitch: 0.0,
            flags: pose_flags::with_dim(pose_flags::ALIVE, dimension::NETHER),
            hp_half: 18,
            absorption: 0,
            held_item: 42,
            off_hand: 100,
            armor: [200, 201, 202, 203],
        });
        rec.push_projectile(ProjectileSample {
            tick: 35,
            entity_id: 77,
            kind: projectile_kind::ARROW,
            dim: dimension::NETHER,
            x: 14.0,
            y: 72.0,
            z: 6.0,
            yaw: 45.0,
            pitch: -10.0,
        });
        rec.push_mob(MobSample {
            tick: 30,
            entity_id: 501,
            kind: mob_kind::PIGLIN_BRUTE,
            dim: dimension::NETHER,
            x: 18.5,
            y: 71.0,
            z: -2.0,
            yaw: 270.0,
            hp_half: 50,
            max_hp_half: 50,
            flags: 0,
        });
        rec.push_mob(MobSample {
            tick: 34,
            entity_id: 501,
            kind: mob_kind::PIGLIN_BRUTE,
            dim: dimension::NETHER,
            x: 17.75,
            y: 71.0,
            z: -2.5,
            yaw: 265.0,
            hp_half: 42,
            max_hp_half: 50,
            flags: mob_flags::HURT,
        });
        rec.push_event(ReplayEvent::Death {
            tick: 55,
            victim: p0,
            killer: u16::MAX,
            dim: dimension::NETHER,
            x: 16.0,
            y: 71.0,
            z: -1.0,
        });
        rec.push_marker(12, "pvp".into(), "¡PvP activado!".into());
        rec.push_marker(60, "border".into(), "¡Meetup! Borde → ±250m".into());

        let replay = rec.finalize(deltas, 1060, true);
        let gz_replay = replay.encode_gzip().expect("encode replay");
        let decoded = ReplayFile::decode_gzip(&gz_replay).expect("decode replay");

        assert_eq!(decoded.header, replay.header);
        assert_eq!(decoded.header.roster[0].team_color_rgb, 0x3b82f6);
        assert_eq!(decoded.deltas, replay.deltas);
        assert_eq!(pose_flags::dim_of(decoded.poses[0].flags), dimension::OVERWORLD);
        assert_eq!(pose_flags::dim_of(decoded.poses[1].flags), dimension::NETHER);
        assert_eq!(decoded.projectiles.len(), 1);
        assert_eq!(decoded.projectiles[0].dim, dimension::NETHER);
        assert_eq!(decoded.mobs.len(), 2);
        assert_eq!(decoded.mobs[0].dim, dimension::NETHER);
        assert_eq!(decoded.mobs[1].dim, dimension::NETHER);
        assert_eq!(decoded.mobs[1].hp_half, 42);
        assert_eq!(decoded.mobs[1].flags, mob_flags::HURT);
        assert_eq!(decoded.events.len(), 4); // 3 borders + 1 death
        match decoded.events[3] {
            ReplayEvent::Death { dim, .. } => assert_eq!(dim, dimension::NETHER),
            other => panic!("expected Death event, got {other:?}"),
        }
        assert_eq!(decoded.markers.len(), 2);
        assert!(decoded.meta_json.contains("\"kind\":\"uhc\""));
    }

    #[test]
    fn decodes_legacy_v4_arena_and_replay_bytes() {
        // Construct a minimal valid v4 BCAR blob (no dim byte per chunk).
        let mut raw_arena = Vec::new();
        raw_arena.extend_from_slice(&BCARENA_MAGIC);
        raw_arena.extend_from_slice(&4u16.to_le_bytes());
        raw_arena.extend_from_slice(&4700u32.to_le_bytes()); // mc_data_version
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // origin_x
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // origin_z
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // min_cx
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // max_cx
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // min_cz
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // max_cz
        raw_arena.extend_from_slice(&1u32.to_le_bytes()); // chunk_count = 1
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // cx
        raw_arena.extend_from_slice(&0i32.to_le_bytes()); // cz
        raw_arena.extend_from_slice(&[0u8; 32]); // 16 x u16 biomes
        raw_arena.push(1u8); // sec_count = 1
        raw_arena.push(4u8); // sy = 4
        raw_arena.extend_from_slice(&1u16.to_le_bytes()); // palette len = 1 (uniform)
        raw_arena.extend_from_slice(&9u16.to_le_bytes()); // block state = 9

        let arena = ArenaSnapshot::decode_raw(&raw_arena).expect("decode v4 arena");
        assert_eq!(arena.chunks.len(), 1);
        assert_eq!(arena.chunks[0].dim, dimension::OVERWORLD);

        // Construct a minimal valid v4 BCRP blob (no dim bytes on deltas/events/proj/mobs).
        let mut raw_rep = Vec::new();
        raw_rep.extend_from_slice(&BCREPLAY_MAGIC);
        raw_rep.extend_from_slice(&4u16.to_le_bytes());
        raw_rep.extend_from_slice(&4700u32.to_le_bytes());
        raw_rep.extend_from_slice(&2u16.to_le_bytes());
        raw_rep.extend_from_slice(b"r1");
        raw_rep.extend_from_slice(&3u16.to_le_bytes());
        raw_rep.extend_from_slice(b"pve");
        raw_rep.extend_from_slice(&0u64.to_le_bytes()); // started_at_ms
        raw_rep.extend_from_slice(&100u32.to_le_bytes()); // duration_ticks
        raw_rep.extend_from_slice(&0i32.to_le_bytes()); // origin_x
        raw_rep.extend_from_slice(&0i32.to_le_bytes()); // origin_z
        raw_rep.extend_from_slice(&32u16.to_le_bytes()); // half_size
        raw_rep.extend_from_slice(&[0u8; 32]); // arena_sha256
        raw_rep.extend_from_slice(&0u16.to_le_bytes()); // roster_len
        // 1 block delta (v4 layout, no dim byte)
        raw_rep.extend_from_slice(&1u32.to_le_bytes());
        raw_rep.push(5u8); // dt = 5
        raw_rep.extend_from_slice(&1i16.to_le_bytes()); // rx
        raw_rep.extend_from_slice(&64i16.to_le_bytes()); // y
        raw_rep.extend_from_slice(&2i16.to_le_bytes()); // rz
        raw_rep.extend_from_slice(&0u16.to_le_bytes()); // old
        raw_rep.extend_from_slice(&1u16.to_le_bytes()); // new
        // 0 poses
        raw_rep.extend_from_slice(&0u32.to_le_bytes());
        // 1 Border event (v4 layout, no dim byte)
        raw_rep.extend_from_slice(&1u32.to_le_bytes());
        raw_rep.push(3u8);
        raw_rep.extend_from_slice(&0u32.to_le_bytes());
        raw_rep.extend_from_slice(&0.0f32.to_le_bytes());
        raw_rep.extend_from_slice(&0.0f32.to_le_bytes());
        raw_rep.extend_from_slice(&200.0f32.to_le_bytes());
        // 0 projectiles, 0 mobs, 0 markers, empty meta_json, no embedded arena
        raw_rep.extend_from_slice(&0u32.to_le_bytes());
        raw_rep.extend_from_slice(&0u32.to_le_bytes());
        raw_rep.extend_from_slice(&0u32.to_le_bytes());
        raw_rep.extend_from_slice(&0u32.to_le_bytes());
        raw_rep.push(0u8);

        let rep = ReplayFile::decode_raw(&raw_rep).expect("decode v4 replay");
        assert_eq!(rep.deltas.len(), 1);
        assert_eq!(rep.deltas[0].dim, dimension::OVERWORLD);
        assert_eq!(rep.events.len(), 1);
        match rep.events[0] {
            ReplayEvent::Border { dim, size, .. } => {
                assert_eq!(dim, dimension::OVERWORLD);
                assert!((size - 200.0).abs() < 0.01);
            }
            other => panic!("expected Border, got {other:?}"),
        }
    }

    #[test]
    fn multi_slot_block_delta_sink_normalizes_and_isolates() {
        let mut sink = BlockDeltaSink::default();
        let r1 = ReplayRegion {
            min_x: 1000,
            max_x: 1063,
            min_y: 0,
            max_y: 128,
            min_z: 2000,
            max_z: 2063,
        };
        let r2 = ReplayRegion {
            min_x: 3000,
            max_x: 3063,
            min_y: 0,
            max_y: 128,
            min_z: 4000,
            max_z: 4063,
        };
        sink.begin_slot(1, r1, 1000, 2000);
        sink.begin_slot(2, r2, 3000, 4000);
        sink.set_slot_tick(1, 5);
        sink.set_slot_tick(2, 9);
        sink.record(1010, 64, 2020, 1, 0);
        sink.record(3005, 70, 4007, 41, 0);
        sink.record(500, 64, 500, 1, 0); // outside both

        let d1 = sink.finish_slot(1);
        assert_eq!(d1.len(), 1);
        assert_eq!((d1[0].x, d1[0].y, d1[0].z, d1[0].tick), (10, 64, 20, 5));
        assert!(sink.active());

        let d2 = sink.finish_slot(2);
        assert_eq!(d2.len(), 1);
        assert_eq!((d2[0].x, d2[0].y, d2[0].z, d2[0].tick), (5, 70, 7, 9));
        assert!(!sink.active());
    }

    #[test]
    fn live_slot_ignores_uncaptured_chunks_and_suppressed_scopes() {
        let mut sink = BlockDeltaSink::default();
        let region = ReplayRegion {
            min_x: -2000,
            max_x: 2000,
            min_y: -64,
            max_y: 319,
            min_z: -2000,
            max_z: 2000,
        };
        sink.begin_live_slot_with_dim(1, dimension::OVERWORLD, region, 0, 0);
        sink.set_slot_tick(1, 10);

        // Uncaptured chunk (0, 0) must not be wanted or recorded.
        assert!(!sink.wants(5, 64, 5));
        sink.record(5, 64, 5, 1, 0);
        assert_eq!(sink.len(), 0);

        // Once chunk (0, 0) and (-1, -1) are captured/allowed, deltas inside them record.
        sink.allow_chunks(1, &[(0, 0), (-1, -1)]);
        assert!(sink.wants(5, 64, 5));
        assert!(sink.wants(-1, 64, -1));
        assert!(!sink.wants(16, 64, 0)); // chunk (1, 0) still uncaptured

        sink.record(5, 64, 5, 1, 0);
        sink.record(-1, 64, -1, 2, 3);
        sink.record(16, 64, 0, 1, 0); // ignored (uncaptured chunk)

        // Nested suppression skips cosmetic growth mutations without affecting outer recording.
        sink.push_suppress();
        assert!(!sink.wants(5, 64, 5));
        sink.record(5, 64, 5, 0, 9);
        sink.push_suppress();
        sink.record(5, 64, 5, 0, 10);
        sink.pop_suppress();
        assert!(sink.is_suppressed());
        sink.record(5, 64, 5, 0, 11);
        sink.pop_suppress();
        assert!(!sink.is_suppressed());

        sink.record(6, 64, 5, 4, 5);

        let deltas = sink.finish_slot(1);
        assert_eq!(deltas.len(), 3);
        assert_eq!((deltas[0].x, deltas[0].z, deltas[0].old_state, deltas[0].new_state), (5, 5, 1, 0));
        assert_eq!((deltas[1].x, deltas[1].z, deltas[1].old_state, deltas[1].new_state), (-1, -1, 2, 3));
        assert_eq!((deltas[2].x, deltas[2].z, deltas[2].old_state, deltas[2].new_state), (6, 5, 4, 5));
    }

    #[test]
    fn replay_v6_inventory_and_hud_deltas_roundtrip_gzip() {
        let arena = sample_arena();
        let region = ReplayRegion {
            min_x: -16,
            max_x: 15,
            min_y: 0,
            max_y: 127,
            min_z: -16,
            max_z: 15,
        };
        let mut rec = MatchRecorder::new(
            100,
            4700,
            "v6-test".to_string(),
            "uhc".to_string(),
            1_700_000_000_000,
            region,
            arena,
        );
        let s0 = rec.intern_player([1u8; 16], "Steve", 0xef4444);
        assert!(rec.inventory_needs_sample(s0, 1));

        let m_sword = rec.intern_item_meta("Excalibur", "Sharpness III, Fire Aspect I", true);
        assert_eq!(m_sword, 1);
        // Deduplication: identical signature returns the exact same meta_id.
        assert_eq!(
            rec.intern_item_meta("Excalibur", "Sharpness III, Fire Aspect I", true),
            1
        );
        let m_head = rec.intern_item_meta("Golden Head", "", true);
        assert_eq!(m_head, 2);

        let mut inv1 = [ItemSlot::EMPTY; INV_SLOTS];
        inv1[0] = ItemSlot { item_id: 750, count: 1, meta_id: m_sword };
        inv1[1] = ItemSlot { item_id: 802, count: 6, meta_id: 0 };
        inv1[2] = ItemSlot { item_id: 803, count: 2, meta_id: m_head };
        inv1[36] = ItemSlot { item_id: 770, count: 1, meta_id: 0 };
        inv1[40] = ItemSlot { item_id: 999, count: 1, meta_id: 0 };
        rec.record_inventory_snapshot(0, s0, 1, inv1);
        assert!(!rec.inventory_needs_sample(s0, 1));
        assert_eq!(rec.inv_delta_count(), 5);

        // Eat 1 golden apple at tick 40 and switch hotbar + eat food.
        let mut inv2 = inv1;
        inv2[1].count = 5;
        rec.record_inventory_snapshot(40, s0, 2, inv2);
        assert_eq!(rec.inv_delta_count(), 6);

        rec.sample_hud(0, s0, HudState { selected_hotbar: 0, food: 20, xp_level: 0 });
        rec.sample_hud(10, s0, HudState { selected_hotbar: 0, food: 20, xp_level: 0 }); // unchanged -> skipped
        rec.sample_hud(40, s0, HudState { selected_hotbar: 1, food: 18, xp_level: 3 });
        assert_eq!(rec.hud_delta_count(), 2);

        let rep = rec.finalize(Vec::new(), 200, true);
        let gz = rep.encode_gzip().expect("encode v6");
        let dec = ReplayFile::decode_gzip(&gz).expect("decode v6");

        assert_eq!(dec.item_meta.len(), 2);
        assert_eq!(dec.item_meta[0].custom_name, "Excalibur");
        assert_eq!(dec.item_meta[0].detail, "Sharpness III, Fire Aspect I");
        assert_eq!(dec.item_meta[0].flags, item_meta_flags::GLINT);
        assert_eq!(dec.item_meta[1].custom_name, "Golden Head");

        assert_eq!(dec.inv_deltas.len(), 6);
        assert_eq!(dec.inv_deltas[5].tick, 40);
        assert_eq!(dec.inv_deltas[5].inv_slot, 1);
        assert_eq!(dec.inv_deltas[5].old_item.count, 6);
        assert_eq!(dec.inv_deltas[5].new_item.count, 5);

        assert_eq!(dec.hud_deltas.len(), 2);
        assert_eq!(dec.hud_deltas[1].tick, 40);
        assert_eq!(dec.hud_deltas[1].old, HudState { selected_hotbar: 0, food: 20, xp_level: 0 });
        assert_eq!(dec.hud_deltas[1].new, HudState { selected_hotbar: 1, food: 18, xp_level: 3 });
    }

    #[test]
    fn coalesce_block_deltas_merges_same_tick_and_drops_noops() {
        let raw = vec![
            // Tick 5: A(1) -> B(2) -> C(3) collapses to A(1) -> C(3)
            BlockDelta { tick: 5, dim: 0, x: 10, y: 64, z: -2, old_state: 1, new_state: 2 },
            BlockDelta { tick: 5, dim: 0, x: 10, y: 64, z: -2, old_state: 2, new_state: 3 },
            // Tick 5: transient A(7) -> B(8) -> A(7) drops completely
            BlockDelta { tick: 5, dim: 0, x: 11, y: 64, z: -2, old_state: 7, new_state: 8 },
            BlockDelta { tick: 5, dim: 0, x: 11, y: 64, z: -2, old_state: 8, new_state: 7 },
            // Tick 5: different dim at same xyz must NOT merge
            BlockDelta { tick: 5, dim: 1, x: 10, y: 64, z: -2, old_state: 87, new_state: 0 },
            // Tick 6: separate tick at same xyz must NOT merge with tick 5
            BlockDelta { tick: 6, dim: 0, x: 10, y: 64, z: -2, old_state: 3, new_state: 0 },
        ];
        let out = coalesce_block_deltas(raw);
        assert_eq!(out.len(), 3);
        assert_eq!((out[0].tick, out[0].dim, out[0].old_state, out[0].new_state), (5, 0, 1, 3));
        assert_eq!((out[1].tick, out[1].dim, out[1].old_state, out[1].new_state), (5, 1, 87, 0));
        assert_eq!((out[2].tick, out[2].dim, out[2].old_state, out[2].new_state), (6, 0, 3, 0));
    }

    #[test]
    fn arena_v7_bitpacking_all_widths_and_replay_seeds_roundtrip() {
        // Build sections exercising 0, 1, 2, 4, 8, and 16-bit packed widths.
        let make_sec = |sy: i8, pal_count: usize| -> ArenaSection {
            let mut vox = [0u16; SECTION_VOXELS];
            for (i, slot) in vox.iter_mut().enumerate() {
                *slot = ((i % pal_count) + 1) as u16;
            }
            ArenaSection::from_voxels(sy, &vox).expect("non-empty section")
        };
        let secs = vec![
            make_sec(0, 1),   // 0 bits (uniform)
            make_sec(1, 2),   // 1 bit  (512 B)
            make_sec(2, 4),   // 2 bits (1024 B)
            make_sec(3, 12),  // 4 bits (2048 B)
            make_sec(4, 30),  // 8 bits (4096 B)
            make_sec(5, 300), // 16 bits (8192 B)
        ];
        let arena = ArenaSnapshot {
            mc_data_version: 4700,
            origin_x: 0,
            origin_z: 0,
            min_cx: 0,
            max_cx: 0,
            min_cz: 0,
            max_cz: 0,
            chunks: vec![ArenaChunk {
                dim: dimension::OVERWORLD,
                cx: 0,
                cz: 0,
                biomes_4x4: [1; 16],
                sections: secs,
            }],
        };
        let raw = arena.encode_raw();
        // Verify bit-packing shrank 1/2/4-bit sections vs legacy 1-byte/voxel (which was 4*4096 = 16384 B for secs 1..4)
        // Expected index bytes: 0 + 512 + 1024 + 2048 + 4096 + 8192 = 15872 B
        assert!(raw.len() < 17_000, "v7 bit-packed raw arena was {} bytes", raw.len());
        let dec_arena = ArenaSnapshot::decode_raw(&raw).expect("decode v7 arena");
        assert_eq!(arena, dec_arena);

        let region = ReplayRegion { min_x: -16, max_x: 15, min_y: 0, max_y: 127, min_z: -16, max_z: 15 };
        let mut rec = MatchRecorder::new(0, 4700, "v7-seeds".into(), "uhc".into(), 123, region, arena);
        rec.set_seeds([1234567890123456789, -987654321098765432, 42]);
        let rep = rec.finalize(Vec::new(), 100, true);
        let gz = rep.encode_gzip().expect("encode v7 replay");
        let dec = ReplayFile::decode_gzip(&gz).expect("decode v7 replay");
        assert_eq!(dec.header.seeds, [1234567890123456789, -987654321098765432, 42]);
        assert_eq!(dec.embedded_arena, rep.embedded_arena);
    }

    #[test]
    fn replay_region_extreme_bounds_do_not_overflow() {
        let r = ReplayRegion {
            min_x: i32::MIN,
            max_x: i32::MAX,
            min_y: -64,
            max_y: 319,
            min_z: 1_500_000_000,
            max_z: 2_000_000_000,
        };
        assert_eq!(r.center_x(), 0);
        assert_eq!(r.center_z(), 1_750_000_000);
        assert_eq!(r.half_size(), u16::MAX);
    }

    #[test]
    fn v8_marker_byte_budget_emits_single_archive_gap() {
        let dir = std::env::temp_dir().join(format!("bcr_marker_cap_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let region = ReplayRegion { min_x: -16, max_x: 15, min_y: 0, max_y: 63, min_z: -16, max_z: 15 };
        let mut rec = MatchRecorder::new_normalized(0, 4700, "cap-test".into(), "uhc".into(), 1, region, 0, 0, "{}".into());
        rec.start_journal(&dir);
        let big = "x".repeat(60_000);
        let count_to_fill = MARKER_BYTES_LIMIT / big.len() + 2;
        for tick in 0..count_to_fill as u32 {
            rec.push_marker(tick, "v8.test".into(), big.clone());
        }
        assert!(rec.marker_overflow);
        let last = rec.markers.last().expect("archive.gap marker");
        assert_eq!(last.kind, "archive.gap");
        assert_eq!(rec.markers.iter().filter(|m| m.kind == "archive.gap").count(), 1);
        drop(rec);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
