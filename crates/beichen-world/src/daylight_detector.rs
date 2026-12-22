//! Daylight detector block entity — `DaylightDetectorBlockEntity` (26.3) and the ticker of
//! `DaylightDetectorBlock.getTicker` (`DaylightDetectorBlock`).
//!
//! The block entity has no fields (`DaylightDetectorBlockEntity`), so the only per-level state is the list of
//! detector positions, which the host ticks every 20 game ticks (`tickEntity`). The signal (`POWER`) and the
//! `INVERTED` toggle live in the block state (`DaylightDetectorBlock`). The chunk writes the block entity
//! header for any block that has one (`LevelChunk.setBlockState`), so nothing is persisted beyond that.
//!
//! The per-detector update (`updateSignalStrength`) is in `blocks::redstone`; the host driver is
//! `beichen_server::gameplay::daylight_detector::tick`.

use mc_data::math::{BlockPos, ChunkPos};

use crate::access::LevelAccess;
use crate::state::World;

/// `DaylightDetectorBlock.tickEntity`: the detectors update when `level.getGameTime() % 20L == 0L`.
const TICK_INTERVAL: i64 = 20;

/// The block whose block entity is a `DaylightDetectorBlockEntity`.
const DETECTOR: &str = "minecraft:daylight_detector";

impl World {
    /// Register the detector at `pos` if missing (`DaylightDetectorBlock.newBlockEntity`).
    pub fn ensure_daylight_detector(&mut self, pos: BlockPos) {
        if !self.daylight_detectors.contains(&pos) {
            self.daylight_detectors.push(pos);
        }
    }

    /// Drop the detector at `pos` (the block was replaced).
    pub fn remove_daylight_detector(&mut self, pos: BlockPos) {
        self.daylight_detectors.retain(|p| *p != pos);
    }

    /// Scan a freshly loaded chunk for detector block entities.
    pub fn register_daylight_detectors_in_chunk(&mut self, chunk: ChunkPos) {
        let found: Vec<BlockPos> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id")
                            .is_some_and(|id| matches!(id, DETECTOR | "daylight_detector"))
                    })
                    .map(|(p, _)| *p)
                    .collect()
            })
            .unwrap_or_default();
        for p in found {
            if !self.daylight_detectors.contains(&p) {
                self.daylight_detectors.push(p);
            }
        }
    }

    /// Drop the detectors of a chunk that is about to unload. Their block entities hold no state, so nothing is written back.
    pub fn unload_daylight_detectors_in_chunk(&mut self, chunk: ChunkPos) {
        self.daylight_detectors
            .retain(|p| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

/// `DaylightDetectorBlock.getTicker` and `tickEntity` for every detector of a level. A level
/// without sky light has no ticker, and the ticks run on the 20-tick cadence only. The signal each tick computes
/// (`DaylightDetectorBlock.updateSignalStrength`) reads `Level.getSkyDarken` through `World::sky_darken`, which already
/// carries this level's rain and thunder layers.
pub fn tick_detectors<A: LevelAccess>(access: &mut A) {
    if access.world_ticks().game_time() % TICK_INTERVAL != 0
        || access.world().daylight_detectors.is_empty()
    {
        return;
    }
    if !access.dimension_spec().has_skylight {
        return;
    }
    let mut i = 0;
    while let Some(&pos) = access.world().daylight_detectors.get(i) {
        i += 1;
        if !access.world().should_tick_block_entity_at(pos) {
            continue;
        }
        let state = access.get_block(pos);
        if state.block().name() == DETECTOR {
            crate::blocks::redstone::daylight_update_signal_strength(access, pos, state);
        }
    }
}
