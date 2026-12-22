//! The worldgen region's `Block.updateFromNeighbourShapes` host.
//!
//! Vanilla runs the per-piece shape pass inside
//! `StructureTemplate.placeInWorld` (`StructureTemplate`) and
//! `updateShapeAtEdge`, i.e. *while* a structure piece is being
//! placed: a banner that has lost its support is air before the next piece
//! writes next to it, and later pieces never see the stale cell. The port
//! used to defer every one of those shape updates to the promotion replay
//! (`beichen_world::postprocess`), where the support may already exist again.
//!
//! [`HostShapeUpdater`] closes that gap: it runs this crate's
//! [`crate::blocks::update_shape`] dispatch (`ShapeRoute`) over an adapter
//! that serves the reads from the worldgen proto-chunk region
//! ([`RegionShapeHost`]), and the generator driver installs it
//! (`mc_worldgen::chunkgen::GenDriver::set_shape_updater`).
//!
//! Surface divergences, matching the rest of the worldgen write path:
//! scheduled ticks are dropped (the proto chunks carry no tick list — the
//! same reason `StructureLevel::schedule_fluid_tick` is a no-op), block
//! entities are not consulted (`potent_sulfur`'s countdown reset), and the
//! light layers read their absent-chunk defaults (block 0, sky 15) because
//! worldgen has no light engine yet.

use std::sync::atomic::{AtomicU64, Ordering};

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use crate::access::ShapeContext;
use crate::blocks::BlockBehaviors;
use crate::dimension::DimensionSpec;
use crate::fluid::FluidKind;
use crate::update::EntityId;

/// `Block.updateFromNeighbourShapes` (`Block`) over the
/// beichen-world shape dispatch, for the worldgen region.
///
/// `Send + Sync` because the generator pool's worker threads share one
/// instance per level (`mc_worldgen::structure::world::ShapeUpdater`).
pub struct HostShapeUpdater {
    behaviors: BlockBehaviors,
    dimension: DimensionSpec,
    /// `Level.getRandom()` stream base: the level seed, sampled through the
    /// same counter scheme as `WorldTicks::game_rng` (the region has no tick
    /// queue to own the counter).
    rng_seed: u64,
    rng_index: AtomicU64,
}

impl HostShapeUpdater {
    /// The updater for the level `dimension_id` (`minecraft:overworld`,
    /// `minecraft:the_nether`, `minecraft:the_end`) of the world seeded
    /// `seed`.
    pub fn new(dimension_id: &str, seed: i64) -> Self {
        Self {
            // The vanilla shape rules, whatever feature flags the server runs
            // with: worldgen must match the reference generator.
            behaviors: BlockBehaviors::build(crate::blocks::BehaviorGates::ALL),
            dimension: DimensionSpec::for_dimension(dimension_id),
            rng_seed: seed as u64,
            rng_index: AtomicU64::new(0),
        }
    }
}

impl mc_worldgen::structure::world::ShapeUpdater for HostShapeUpdater {
    #[inline(always)]
    fn is_shape_noop(&self, state: BlockState) -> bool {
        self.behaviors.is_shape_noop(state)
    }

    #[inline(always)]
    fn is_shape_noop_dir(
        &self,
        state: BlockState,
        direction: mc_worldgen::feature::Direction,
    ) -> bool {
        self.behaviors.is_shape_noop_dir(state, direction.data3d())
    }

    fn update_shape(
        &self,
        level: &mut dyn mc_worldgen::structure::world::StructureLevel,
        pos: BlockPos,
        state: BlockState,
        direction: mc_worldgen::feature::Direction,
        neighbour_pos: BlockPos,
        neighbour_state: BlockState,
    ) -> BlockState {
        if self.behaviors.is_shape_noop_dir(state, direction.data3d()) {
            return state;
        }
        let mut scheduled = Vec::new();
        let new_state = {
            let mut host = RegionShapeHost {
                level,
                behaviors: &self.behaviors,
                dimension: self.dimension,
                rng: &self.rng_index,
                rng_seed: self.rng_seed,
                scheduled: &mut scheduled,
            };
            crate::blocks::update_shape(
                &mut host,
                pos,
                state,
                direction.data3d(),
                neighbour_pos,
                neighbour_state,
            )
        };
        // `ticks.scheduleTick(pos, this, 1)` (`LeavesBlock`,
        // `StructureTemplate`): `WorldGenRegion`'s tick access
        // stores these with the proto chunk (`WorldGenRegion`) and
        // they run after promotion; the region records them so the diff
        // harness can model the post-tick relaxation.
        for scheduled_pos in scheduled {
            level.schedule_leaf_tick(scheduled_pos);
        }
        new_state
    }
}

/// The [`ShapeContext`] adapter over one worldgen region. Every block read
/// and write goes to the proto-chunk region the piece is being placed into.
struct RegionShapeHost<'a> {
    level: &'a mut dyn mc_worldgen::structure::world::StructureLevel,
    behaviors: &'a BlockBehaviors,
    dimension: DimensionSpec,
    rng_seed: u64,
    rng: &'a AtomicU64,
    /// Block ticks the shape rules schedule (`schedule_block_tick`), kept
    /// for `StructureLevel::schedule_leaf_tick`.
    scheduled: &'a mut Vec<BlockPos>,
}

impl ShapeContext for RegionShapeHost<'_> {
    fn behaviors(&self) -> &BlockBehaviors {
        self.behaviors
    }

    fn get_block(&self, pos: BlockPos) -> BlockState {
        self.level.block_state(pos)
    }

    /// `WorldGenRegion.setBlock(pos, state, flags)`
    /// (`WorldGenRegion`): the proto-chunk write. The postprocess
    /// bit is not modelled here — `StructureLevel::set_block_state` writes
    /// with flags 2 like `StructurePiece.placeBlock`.
    fn set_block(&mut self, pos: BlockPos, state: BlockState, _flags: u32) -> Option<BlockState> {
        let old = self.level.block_state(pos);
        self.level.set_block_state(pos, state);
        Some(old)
    }

    /// `Level.destroyBlock` (Level) without drops: the cell
    /// becomes its fluid's legacy block (`FluidState.createLegacyBlock`),
    /// like the promotion replay host.
    fn destroy_block(&mut self, pos: BlockPos, _drop: bool, _breaker: Option<EntityId>) -> bool {
        let old = self.level.block_state(pos);
        if old.is_air() {
            return false;
        }
        static LAVA_SOURCE: std::sync::LazyLock<Option<BlockState>> = std::sync::LazyLock::new(|| {
            mc_data::block::state_from_name_and_props("minecraft:lava", &[("level", "0")])
        });
        static WATER_SOURCE: std::sync::LazyLock<Option<BlockState>> = std::sync::LazyLock::new(|| {
            mc_data::block::state_from_name_and_props("minecraft:water", &[("level", "0")])
        });
        let replacement = match old.block().name() {
            "minecraft:lava" => *LAVA_SOURCE,
            "minecraft:water" => *WATER_SOURCE,
            _ if old.property("waterlogged") == Some("true") => *WATER_SOURCE,
            _ => Some(BlockState::AIR),
        }
        .unwrap_or(BlockState::AIR);
        self.level.set_block_state(pos, replacement);
        true
    }

    /// `WorldGenRegion.getBlockTicks()` writes into the proto chunk's tick
    /// lists (`WorldGenRegion` → `ProtoChunkTicks.schedule`):
    /// stored with the chunk, run after promotion. The region records them
    /// for the diff harness's relaxation (`StructureLevel::
    /// schedule_leaf_tick`); the fluid-tick no-op follows the same rule for
    /// fluids, which the harness models separately.
    fn schedule_block_tick(&mut self, pos: BlockPos, _block: Block, _delay: i32, _priority: i32) {
        self.scheduled.push(pos);
    }

    fn schedule_fluid_tick(&mut self, _pos: BlockPos, _fluid: FluidKind, _delay: i32) {}

    fn min_y(&self) -> i32 {
        self.level.min_y()
    }

    fn max_y(&self) -> i32 {
        self.level.min_y() + self.level.height_span()
    }

    fn dimension_spec(&self) -> DimensionSpec {
        self.dimension
    }

    /// `Level.getRandom()`: a level-seeded stream per draw, the same
    /// `GameRng::stream(base, index)` scheme `WorldTicks::game_rng` uses.
    fn game_rng(&mut self) -> mc_random::GameRng {
        let index = self.rng.fetch_add(1, Ordering::Relaxed);
        mc_random::GameRng::stream(self.rng_seed, index)
    }

    /// A worldgen region has no level `LegacyRandomSource` (the region draws from the worldgen stream); see
    /// [`ShapeContext::level_random`].
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource> {
        None
    }

    /// No rule store on the worldgen surface; the shape rules that read a
    /// gamerule are none.
    fn gamerule_int(&self, _rule: &str) -> i64 {
        0
    }

    /// `Level.getBrightness(LightLayer.BLOCK, pos)` before the light engine
    /// has run: the absent-chunk default (`0`), matching
    /// `crate::blocks::misc::block_light_of`'s engine read of a section
    /// without a stored block layer.
    fn block_light_at(&self, _pos: BlockPos) -> i32 {
        0
    }

    /// `Level.getBrightness(LightLayer.SKY, pos)` before the light engine has
    /// run: the absent-chunk default (`15`).
    fn sky_light_at(&self, _pos: BlockPos) -> i32 {
        15
    }

    /// `Level.getSkyDarken()` — worldgen has no time of day to darken the sky
    /// with, so the daylight value (`0`) is used.
    fn sky_darken(&self) -> i32 {
        0
    }

    fn day_time(&self) -> i64 {
        0
    }

    /// The proto chunk has no block-entity store for potent sulfur; vanilla
    /// would call `resetCountdown()` on the fresh block entity only.
    fn potent_sulfur_reset_countdown(&mut self, _pos: BlockPos) {}

    /// `ComparatorBlock.getOutputSignal` over the region's stored block entity
    /// (templates write the `OutputSignal` of a placed comparator).
    fn comparator_output_signal(&self, pos: BlockPos) -> i32 {
        self.level.block_entity(pos).and_then(|tag| tag.get_int("OutputSignal")).unwrap_or(0)
    }

    fn has_scheduled_block_tick(&self, _pos: BlockPos, _block: Block) -> bool {
        false
    }
}

/// The dimension id a generator preset runs (`mc-worldgen`'s preset names).
pub fn preset_dimension(preset: &str) -> &'static str {
    match preset {
        "nether" => "minecraft:the_nether",
        "end" => "minecraft:the_end",
        _ => "minecraft:overworld",
    }
}
