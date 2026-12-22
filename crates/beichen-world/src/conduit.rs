//! Conduit block entity state — port of
//! `ConduitBlockEntity` (26.2).
//!
//! World-side half: the 3x3x3 water test and the frame count of `updateShape`
//! (`ConduitBlockEntity`), the per-level BE list, and the NBT
//! shape. The host (`beichen-server::gameplay::conduit`) owns the 40-tick
//! cadence, the player effects, the hostile attack, the sounds and the
//! client sync, because those touch players and mobs.
//!
//! Not modelled: the client-only `tickCount`/`activeRotation` animation and
//! the `isHunting` flag (the client recomputes both from its own scan), and
//! the persisted `Target` (an `EntityReference`; the port keys entities by
//! eid, so the target is re-selected after a chunk unload instead of being
//! read back).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};

use crate::access::LevelAccess;
use crate::state::World;

/// `ConduitBlockEntity.MIN_ACTIVE_SIZE`: frame blocks needed to activate.
pub const MIN_ACTIVE_SIZE: usize = 16;
/// `ConduitBlockEntity.MIN_KILL_SIZE`: frame blocks needed to hunt.
pub const MIN_KILL_SIZE: usize = 42;
/// `ConduitBlockEntity.KILL_RANGE`: the hunt range and the leash
/// distance of the current target.
pub const KILL_RANGE: f64 = 8.0;

/// `ConduitBlockEntity.VALID_BLOCKS`.
const VALID_BLOCKS: [&str; 4] = [
    "minecraft:prismarine",
    "minecraft:prismarine_bricks",
    "minecraft:sea_lantern",
    "minecraft:dark_prismarine",
];

/// `Level.isWaterAt` (`Level`): the block's fluid state is water, i.e.
/// a water block or a waterlogged block.
pub fn is_water_at(state: BlockState) -> bool {
    let p = state.physics();
    p.waterlogged || p.fluid_type == crate::fluid::FluidKind::WATER.id()
}

/// `ConduitBlockEntity.updateShape`: the number of valid frame
/// blocks, or `0` when any cell of the 3x3x3 core around `pos` is not water
/// (the scan returns before the frame loop, leaving `effectBlocks` empty).
///
/// The frame is the 5x5x5 shell minus the 3x3x3 core, kept to the
/// face-centre cross. Callers compare the result with
/// [`MIN_ACTIVE_SIZE`] and [`MIN_KILL_SIZE`].
pub fn frame_count(server: &impl LevelAccess, pos: BlockPos) -> usize {
    for ox in -1..=1 {
        for oy in -1..=1 {
            for oz in -1..=1 {
                if !is_water_at(server.get_block(BlockPos::new(pos.x + ox, pos.y + oy, pos.z + oz))) {
                    return 0;
                }
            }
        }
    }
    let mut count = 0;
    for ox in -2..=2i32 {
        for oy in -2..=2i32 {
            for oz in -2..=2i32 {
                let (ax, ay, az) = (ox.abs(), oy.abs(), oz.abs());
                // `(ax > 1 || ay > 1 || az > 1) && (on a face-centre cross)`
                // : the shell, minus the edge and corner cells.
                let shell = ax > 1 || ay > 1 || az > 1;
                let cross = (ox == 0 && (ay == 2 || az == 2))
                    || (oy == 0 && (ax == 2 || az == 2))
                    || (oz == 0 && (ax == 2 || ay == 2));
                if !(shell && cross) {
                    continue;
                }
                let state = server.get_block(BlockPos::new(pos.x + ox, pos.y + oy, pos.z + oz));
                if VALID_BLOCKS.contains(&state.block().name()) {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Persisted and runtime state of one conduit (`ConduitBlockEntity` fields
/// the server reads).
#[derive(Clone, Debug, Default)]
pub struct Conduit {
    /// `isActive`: the last 40-tick scan found at least [`MIN_ACTIVE_SIZE`]
    /// frame blocks.
    pub is_active: bool,
    /// `destroyTarget` as the eid of the hunted mob (the `EntityReference`
    /// is not persisted; see the module note).
    pub destroy_target: Option<i32>,
    /// `nextAmbientSoundActivation`.
    pub next_ambient_sound_activation: i64,
}

impl Conduit {
    /// The BE NBT the client receives (`saveCustomOnly`): the `Target`
    /// UUID int array when a target is set (`EntityReference.store`), else
    /// nothing beyond the BE header written by [`World::ensure_conduit`].
    pub fn to_client_nbt(pos: BlockPos, target: Option<uuid::Uuid>) -> Compound {
        let mut tag = Compound::new();
        tag.insert("id", Tag::String("minecraft:conduit".to_string()));
        tag.insert("x", Tag::Int(pos.x));
        tag.insert("y", Tag::Int(pos.y));
        tag.insert("z", Tag::Int(pos.z));
        if let Some(uuid) = target {
            let w = uuid.as_u128();
            tag.insert(
                "Target",
                Tag::IntArray(vec![
                    (w >> 96) as u32 as i32,
                    (w >> 64) as u32 as i32,
                    (w >> 32) as u32 as i32,
                    w as u32 as i32,
                ]),
            );
        }
        tag
    }
}

impl World {
    /// Register the conduit BE at `pos` if missing. A fresh placement also
    /// writes the BE header into the chunk so clients receive a block entity
    /// (`ConduitBlock.newBlockEntity`, `ConduitBlock`).
    pub fn ensure_conduit(&mut self, pos: BlockPos) {
        if self.conduits.iter().any(|(p, _)| *p == pos) {
            return;
        }
        self.conduits.push((pos, Conduit::default()));
        if self.block_entity(pos).is_none() {
            self.set_block_entity(pos, Conduit::to_client_nbt(pos, None));
        }
    }

    /// Drop the conduit BE at `pos` (the block was replaced).
    pub fn remove_conduit(&mut self, pos: BlockPos) {
        self.conduits.retain(|(p, _)| *p != pos);
    }

    pub fn conduit(&self, pos: BlockPos) -> Option<&Conduit> {
        self.conduits.iter().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    pub fn conduit_mut(&mut self, pos: BlockPos) -> Option<&mut Conduit> {
        self.conduits.iter_mut().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    /// Scan a freshly loaded chunk for conduit BEs.
    pub fn register_conduits_in_chunk(&mut self, chunk: ChunkPos) {
        let found: Vec<BlockPos> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:conduit" | "conduit")))
                    .map(|(p, _)| *p)
                    .collect()
            })
            .unwrap_or_default();
        for p in found {
            if !self.conduits.iter().any(|(q, _)| *q == p) {
                self.conduits.push((p, Conduit::default()));
            }
        }
    }

    /// Drop the conduit BEs of a chunk that is about to unload. The header
    /// NBT already lives in the chunk, so nothing is written back.
    pub fn unload_conduits_in_chunk(&mut self, chunk: ChunkPos) {
        self.conduits.retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}
