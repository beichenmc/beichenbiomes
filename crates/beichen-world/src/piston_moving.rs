//! Moving-piston block entity: port of
//! `PistonMovingBlockEntity` (26.3).
//!
//! The entity drives the two-tick extend/retract animation. `progress` rises by
//! 0.5 per tick (`tick`). At `progress >= 1` the entity writes the
//! final state into the cell (`tick`), or `final_tick` finishes the move early
//! (`finalTick`, `preRemoveSideEffects`).
//!
//! Storage: [`World::moving_pistons`] is the per-level ticking list, following the
//! `shulker_boxes` pattern. The chunk's block-entity compound mirrors each entry
//! on save (`saveAdditional`) and is read back on chunk install
//! (`loadAdditional`). Those chunk hooks are an addition: the shulker
//! register has no caller in this crate, so moving pistons would be lost across an
//! unload without them.
//!
//! Entity pushing (`moveCollidedEntities` / `moveStuckEntities`) is the host's
//! [`LevelAccess::push_moving_piston_entities`]; the geometry is in
//! [`crate::piston_push`]. The collision shape (`getCollisionShape`)
//! is [`MovingPiston::collision_boxes`]. Not ported: client `deathTicks`, the
//! block-entity update packet, and `initialOrientation` (`REDSTONE_EXPERIMENTS`
//! is off, so vanilla passes null).

use mc_data::block::{block_state_from_tag, block_state_to_tag, BlockState};
use mc_data::math::{Aabb, BlockPos, ChunkPos};
use mc_nbt::Compound;

use crate::access::LevelAccess;
use crate::blocks::dir;
use crate::blocks::piston::{is_moving, is_piston_base};
use crate::blocks::{prop, set};
use crate::neighbor;
use crate::postprocess;
use crate::state::World;

/// Block-entity id (`BlockEntityType.PISTON`).
const ID: &str = "minecraft:piston";

/// Per-entity state of `PistonMovingBlockEntity`.
#[derive(Clone, Debug, PartialEq)]
pub struct MovingPiston {
    /// `movedState`: the block being carried.
    pub moved: BlockState,
    /// `direction`: the 3D id of the piston facing (`Direction.get3DDataValue`).
    pub direction: u8,
    /// `extending`.
    pub extending: bool,
    /// `isSourcePiston`: the base that started the move.
    pub source: bool,
    /// `progress` in `[0, 1]`.
    pub progress: f32,
    /// `progressO`: `progress` at the start of the last tick.
    pub progress_o: f32,
    /// `lastTicked`: game time of the last tick.
    pub last_ticked: i64,
}

impl MovingPiston {
    /// Constructor (`PistonMovingBlockEntity`): progress starts at 0.
    pub fn new(moved: BlockState, direction: u8, extending: bool, source: bool) -> Self {
        Self { moved, direction, extending, source, progress: 0.0, progress_o: 0.0, last_ticked: 0 }
    }

    /// `PistonMovingBlockEntity.loadAdditional` (`PistonMovingBlockEntity`). Missing keys take the vanilla defaults.
    pub(crate) fn from_nbt(tag: &Compound) -> Self {
        let mut piston = Self::new(BlockState::AIR, dir::DOWN, false, false);
        piston.load_from_nbt(tag);
        piston
    }

    /// `loadAdditional` on an existing entry: `lastTicked` is not persisted,
    /// so the live stamp survives a compound write.
    pub(crate) fn load_from_nbt(&mut self, tag: &Compound) {
        self.moved = tag.get("blockState").and_then(block_state_from_tag).unwrap_or(BlockState::AIR);
        // `Direction.from3DDataValue` wraps with `Math.floorMod`.
        self.direction = tag.get_byte("facing").map(|b| (b as i32).rem_euclid(6) as u8).unwrap_or(dir::DOWN);
        self.extending = tag.get_bool("extending").unwrap_or(false);
        self.source = tag.get_bool("source").unwrap_or(false);
        self.progress = tag.get_float("progress").unwrap_or(0.0);
        self.progress_o = self.progress;
    }

    /// `Direction` the entity moves in (`PistonMovingBlockEntity.getMovementDirection`, `PistonMovingBlockEntity`).
    pub fn movement_direction(&self) -> u8 {
        if self.extending { self.direction } else { dir::opposite(self.direction) }
    }

    /// `PistonMovingBlockEntity.getCollisionRelatedBlockState` (`PistonMovingBlockEntity`): the state whose shape bounds the
    /// push area. A retracting source base uses a head with `short` from `progress`.
    pub fn collision_related_state(&self) -> BlockState {
        if !self.extending && self.source && is_piston_base(self.moved) {
            head_for(self.moved, self.progress > 0.25)
        } else {
            self.moved
        }
    }

    /// `PistonMovingBlockEntity.getCollisionShape` (`PistonMovingBlockEntity`) as block-local boxes.
    /// `noclip` is the `NOCLIP` thread-local: when it equals this entity's
    /// movement direction and the piston is still moving, only the source base's
    /// head shape stays solid, so the pushed entity passes through the moving block.
    pub fn collision_boxes(&self, noclip: Option<u8>) -> Vec<Aabb> {
        let mut out: Vec<Aabb> = Vec::new();
        // `pistonHeadShape` (`PistonMovingBlockEntity`): a retracting source base keeps its extended shape.
        if !self.extending && self.source && is_piston_base(self.moved) {
            out.extend_from_slice(set(self.moved, "extended", "true").collision_shape());
        }
        // `PistonMovingBlockEntity`.
        if self.progress < 1.0 && noclip == Some(self.movement_direction()) {
            return out;
        }
        // `PistonMovingBlockEntity`: the source piston draws a head (`short` when `extending != (1 - progress < 0.25)`).
        let block = if self.source {
            let short = self.extending != ((1.0_f32 - self.progress) < 0.25);
            head_for_direction(self.direction, short)
        } else {
            self.moved
        };
        // `PistonMovingBlockEntity`: `getExtendedProgress` is `progress - 1` extending, `1 - progress` retracting.
        let ext_f: f32 = if self.extending { self.progress - 1.0 } else { 1.0 - self.progress };
        let ext = ext_f as f64;
        let (sx, sy, sz) = dir::step(self.direction);
        let (dx, dy, dz) = (sx as f64 * ext, sy as f64 * ext, sz as f64 * ext);
        out.extend(block.collision_shape().iter().map(|b| b.moved(dx, dy, dz)));
        out
    }

    /// The boxes of [`Self::collision_boxes`] with no `NOCLIP` (the client-side view).
    pub fn collision_shape(&self) -> Vec<Aabb> {
        self.collision_boxes(None)
    }

    /// `PistonMovingBlockEntity.saveAdditional` (`PistonMovingBlockEntity`), plus the `id`/`x`/`y`/`z` the chunk expects.
    fn to_nbt(&self, pos: BlockPos) -> Compound {
        let mut tag = Compound::new();
        tag.put_str("id", ID);
        tag.put_int("x", pos.x);
        tag.put_int("y", pos.y);
        tag.put_int("z", pos.z);
        tag.insert("blockState", block_state_to_tag(self.moved));
        // `Direction.LEGACY_ID_CODEC` is `Codec.BYTE` (`core/Direction`).
        tag.put_byte("facing", self.direction as i8);
        tag.put_float("progress", self.progress_o);
        tag.put_bool("extending", self.extending);
        tag.put_bool("source", self.source);
        tag
    }
}

/// `Blocks.PISTON_HEAD` with `facing` from `direction`, `short`, and the type of `base`
/// (`PistonMovingBlockEntity` default type; the sticky type is kept from the moved base).
#[inline]
fn head_for(base: BlockState, short: bool) -> BlockState {
    let facing = crate::blocks::piston::facing(base);
    let sticky = crate::blocks::piston::is_sticky_base(base);
    crate::blocks::piston::head_state_with_short(facing, sticky, short)
}

/// Head with the entity's `direction` (`PistonMovingBlockEntity`), default type.
#[inline]
fn head_for_direction(direction: u8, short: bool) -> BlockState {
    crate::blocks::piston::head_state_with_short(direction, false, short)
}

/// `PistonMovingBlockEntity.finalTick` (`PistonMovingBlockEntity`): finish the move now when the cell still holds a moving piston.
/// The entry is dropped whether or not the cell matches (`removeBlockEntity`).
pub fn final_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    let Some(m) = server.world().moving_piston(pos) else { return };
    if m.progress_o >= 1.0 {
        return;
    }
    let (moved, source) = (m.moved, m.source);
    server.world_mut().remove_moving_piston(pos);
    if !is_moving(server.get_block(pos)) {
        return;
    }
    let new = if source { BlockState::AIR } else { postprocess::update_from_neighbour_shapes(server, pos, moved) };
    server.set_block(pos, new, 3);
    neighbor::neighbor_changed(server, pos, pos, new.block());
}

/// `PistonMovingBlockEntity.tick` (`PistonMovingBlockEntity`): advance one tick, and place the final state at `progress >= 1`.
fn tick(server: &mut impl LevelAccess, pos: BlockPos) {
    let now = server.world_ticks().game_time();
    let Some(m) = server.world_mut().moving_piston_mut(pos) else { return };
    m.last_ticked = now;
    m.progress_o = m.progress;
    if m.progress_o < 1.0 {
        // `PistonMovingBlockEntity`: `newProgress = progress + 0.5F`; entities first, then
        // progress is stored, clamped to 1.
        let new_progress = m.progress + 0.5;
        let snapshot = m.clone();
        server.push_moving_piston_entities(pos, &snapshot, new_progress);
        let Some(m) = server.world_mut().moving_piston_mut(pos) else { return };
        m.progress = new_progress.min(1.0);
        return;
    }
    let moved = m.moved;
    server.world_mut().remove_moving_piston(pos);
    if !is_moving(server.get_block(pos)) {
        return;
    }
    let new = postprocess::update_from_neighbour_shapes(server, pos, moved);
    if new.is_air() {
        server.set_block(pos, moved, 340);
        neighbor::update_or_destroy(server, moved, new, pos, 3);
    } else {
        let new = if prop(new, "waterlogged") == Some("true") { set(new, "waterlogged", "false") } else { new };
        server.set_block(pos, new, 67);
        neighbor::neighbor_changed(server, pos, pos, new.block());
    }
}

/// Tick every moving-piston entity in list order. Called from the BLOCK_ENTITIES phase
/// (`PistonMovingBlockEntity.tick`, `PistonMovingBlockEntity`).
/// `Level.tickBlockEntities` only visits a chunk's registered tickers and still
/// requires `Level.shouldTickBlocksAt` (`Level`): an unpromoted
/// (`Decorated`) chunk has no live ticker, and a chunk outside block-ticking
/// range is skipped.
pub fn tick_level(server: &mut impl LevelAccess) {
    tick_level_where(server, World::should_tick_block_entity_at);
}

/// Offline oracle levels tick all cells, without loading chunks or installing tickets.
pub fn tick_level_unfiltered(server: &mut impl LevelAccess) {
    tick_level_where(server, |_, _| true);
}

fn tick_level_where(server: &mut impl LevelAccess, ticking: impl Fn(&World, BlockPos) -> bool) {
    let world = server.world();
    let positions: Vec<BlockPos> = world
        .moving_pistons
        .iter()
        .map(|(p, _)| *p)
        .filter(|pos| ticking(world, *pos))
        .collect();
    for pos in positions {
        tick(server, pos);
    }
}

fn chunk_of(pos: BlockPos) -> ChunkPos {
    ChunkPos::new(pos.x >> 4, pos.z >> 4)
}

impl World {
    /// `MovingPistonBlock.getBlockEntity` (`MovingPistonBlock`): the live
    /// `PistonMovingBlockEntity` entry at `pos`, `None` when the cell holds none.
    #[inline]
    pub fn moving_piston(&self, pos: BlockPos) -> Option<&MovingPiston> {
        let &idx = self.moving_piston_index.get(&pos)?;
        self.moving_pistons.get(idx).map(|(_, m)| m)
    }

    #[inline]
    pub fn moving_piston_mut(&mut self, pos: BlockPos) -> Option<&mut MovingPiston> {
        let &idx = self.moving_piston_index.get(&pos)?;
        self.moving_pistons.get_mut(idx).map(|(_, m)| m)
    }

    /// Replace the entry at `pos`, or add one (`Level.setBlockEntity` for a moving piston).
    pub fn set_moving_piston(&mut self, pos: BlockPos, m: MovingPiston) {
        if let Some(&idx) = self.moving_piston_index.get(&pos) {
            self.moving_pistons[idx].1 = m;
        } else {
            let idx = self.moving_pistons.len();
            self.moving_pistons.push((pos, m));
            self.moving_piston_index.insert(pos, idx);
        }
    }

    /// Drop the entry at `pos` and its stored piston block entity (`removeBlockEntity`).
    /// Only a `minecraft:piston` entry is removed from the chunk, so other block entities survive.
    pub fn remove_moving_piston(&mut self, pos: BlockPos) -> Option<MovingPiston> {
        let idx = self.moving_piston_index.remove(&pos)?;
        let (_, m) = self.moving_pistons.remove(idx);
        // Preserve insertion order while keeping `moving_piston_index` exact.
        for (i, (p, _)) in self.moving_pistons.iter().enumerate().skip(idx) {
            self.moving_piston_index.insert(*p, i);
        }
        if let Some(lc) = self.chunks.get_mut(&chunk_of(pos)) {
            let is_piston = lc.chunk.block_entity(pos).and_then(|t| t.get_str("id")) == Some(ID);
            if is_piston {
                lc.chunk.remove_block_entity(pos);
            }
        }
        Some(m)
    }

    /// `PistonMovingBlockEntity.loadAdditional` (`PistonMovingBlockEntity`).
    /// Restore the moving-piston entries stored in `chunk` (the `loadAdditional` path).
    pub fn register_moving_pistons_in_chunk(&mut self, chunk: ChunkPos) {
        let found: Vec<(BlockPos, MovingPiston)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id") == Some(ID))
                    .map(|(p, t)| (*p, MovingPiston::from_nbt(t)))
                    .collect()
            })
            .unwrap_or_default();
        for (pos, m) in found {
            if !self.moving_piston_index.contains_key(&pos) {
                let idx = self.moving_pistons.len();
                self.moving_pistons.push((pos, m));
                self.moving_piston_index.insert(pos, idx);
            }
        }
    }


    /// Mirror one moving-piston entry into its chunk's block-entity compound
    /// (`PistonMovingBlockEntity.saveAdditional`, `PistonMovingBlockEntity`);
    /// the autosave persists it per entry through the queued `BePersist` sweep.
    pub fn persist_moving_piston(&mut self, pos: BlockPos) {
        if let Some(m) = self.moving_piston(pos).cloned() {
            self.set_block_entity(pos, m.to_nbt(pos));
        }
    }

    /// Persist and drop the moving-piston entries of a chunk that is unloading.
    pub fn unload_moving_pistons_in_chunk(&mut self, chunk: ChunkPos) {
        let inside: Vec<(BlockPos, MovingPiston)> =
            self.moving_pistons.iter().filter(|(p, _)| chunk_of(*p) == chunk).cloned().collect();
        if inside.is_empty() {
            return;
        }
        for (pos, m) in inside {
            self.set_block_entity(pos, m.to_nbt(pos));
        }
        self.moving_pistons.retain(|(p, _)| chunk_of(*p) != chunk);
        self.moving_piston_index.clear();
        for (i, (p, _)) in self.moving_pistons.iter().enumerate() {
            self.moving_piston_index.insert(*p, i);
        }
    }
}
