//! Headless `LevelAccess` host over an offline [`World`]: the promotion replay
//! (`post_process_generation`) run without a ticking server.
//!
//! Vanilla runs `LevelChunk.postProcessGeneration` (`LevelChunk`)
//! when a generated chunk is promoted to a full, ticking chunk
//! (`ChunkMap.prepareTickingChunk`, `ChunkMap`), so a saved
//! reference chunk holds the neighbour-shape and fluid ticks of every mark
//! worldgen recorded. Two hosts need that replay without a server: the
//! `worldgen-diff` harness (`xtask/src/worldgen_replay.rs`) and the live-path
//! chunkgen acceptance test (`crates/testkit/tests/chunkgen.rs`), which must
//! compare the live chunk against a proto promoted the same way.
//!
//! The host is block states and their neighbour-shape updates only: no
//! players, entities, block events or POI records, so item drops and sounds
//! from a block that a shape update pops are not produced (no block state
//! changes with them).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_protocol::item::ItemStack;
use mc_protocol::Identifier;
use mc_world::chunk::HeightRange;
use mc_worldgen::feature::region::FeatureChunk;

use crate::access::{LevelAccess, PlayerProbe};
use crate::blocks::{BehaviorGates, BlockBehaviors};
use crate::game_event::SourceFlags;
use crate::spawn::EntitySpawnRequest;
use crate::state::World;
use crate::ticks::WorldTicks;
use crate::update::{flags, EntityId};

/// Headless `LevelAccess` over one offline [`World`].
pub struct OfflineLevel {
    pub world: World,
    behaviors: BlockBehaviors,
    ticks: WorldTicks,
    dimension: Identifier,
    /// `dimension` as a string, cached at construction (`LevelAccess::dimension_name`).
    dimension_name: String,
    range: HeightRange,
    has_sky: bool,
    /// `CollectingNeighborUpdater` queue of this level.
    neighbor_queue: crate::neighbor::NeighborQueue,
}

impl OfflineLevel {
    /// A fresh offline world (`World::open_at`'s headless form: no
    /// `level.dat`, no generator, no IO threads) for a level of `range` in
    /// `dimension` (`minecraft:overworld`, `minecraft:the_nether`,
    /// `minecraft:the_end`).
    pub fn new(range: HeightRange, dimension: &str) -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!(
            "beichen-offline-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let dimension_id = if dimension.contains(':') {
            dimension.to_string()
        } else {
            format!("minecraft:{dimension}")
        };
        let has_sky = dimension_id.ends_with(":overworld");
        // The replay's own sky rule (above — `init_light` rebuilds the
        // engine with it); the initial engine only stands until then.
        let world = World::open_at(dir, false, None, 1, range, has_sky)
            .map_err(|e| format!("offline world: {e}"))?;
        Ok(Self {
            world,
            // The vanilla rules, whatever feature flags the host runs with:
            // the replay must match the reference generator.
            behaviors: BlockBehaviors::build(BehaviorGates {
                fluids: true,
                fire: true,
                falling: true,
                scheduled_ticks: true,
            }),
            ticks: WorldTicks::new(),
            dimension: dimension_id
                .parse()
                .unwrap_or_else(|_| Identifier::vanilla("overworld")),
            dimension_name: dimension_id.clone(),
            neighbor_queue: Default::default(),
            range,
            has_sky,
        })
    }

    /// Install a decorated proto chunk as a resident offline chunk
    /// (`ChunkStatusTasks.full` + `proto_to_chunk`).
    pub fn insert_proto(&mut self, pos: ChunkPos, proto: &FeatureChunk) {
        self.world
            .insert_offline_chunk(crate::chunkgen::proto_to_chunk(pos, proto));
    }

    /// `ThreadedLevelLightEngine.initializeLight` + `lightChunk` over every
    /// resident chunk: vanilla promotes a chunk only after the LIGHT
    /// statuses, so the shape pass reads a flood-filled light map.
    pub fn init_light(&mut self) {
        self.world.initialize_offline_light(self.has_sky);
    }

    /// Run `postProcessGeneration` for every position, in the order given.
    pub fn promote_all(&mut self, positions: impl IntoIterator<Item = ChunkPos>) {
        for pos in positions {
            crate::postprocess::post_process_generation(self, pos);
        }
    }

    pub fn range(&self) -> HeightRange {
        self.range
    }

    pub fn has_sky(&self) -> bool {
        self.has_sky
    }
}

impl LevelAccess for OfflineLevel {
    fn neighbor_queue(&mut self) -> &mut crate::neighbor::NeighborQueue {
        &mut self.neighbor_queue
    }

    fn world(&self) -> &World {
        &self.world
    }

    fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    fn behaviors(&self) -> &BlockBehaviors {
        &self.behaviors
    }

    fn world_ticks(&self) -> &WorldTicks {
        &self.ticks
    }

    fn world_ticks_mut(&mut self) -> &mut WorldTicks {
        &mut self.ticks
    }

    fn get_block(&self, pos: BlockPos) -> BlockState {
        self.world.block_state(pos)
    }

    fn dimension(&self) -> &Identifier {
        &self.dimension
    }

    fn dimension_name(&self) -> &str {
        &self.dimension_name
    }

    fn min_y(&self) -> i32 {
        self.range.min_y
    }

    fn max_y(&self) -> i32 {
        self.range.max_y()
    }

    /// `Level.setBlock` (Level) without the player and POI tail:
    /// the write, `onRemove`/`onPlace`, the optional neighbour update and the
    /// shape cascade that `UPDATE_KNOWN_SHAPE` gates.
    fn set_block(&mut self, pos: BlockPos, state: BlockState, update_flags: u32) -> Option<BlockState> {
        let old = self.world.block_state(pos);
        if !self.world.set_block(pos, state) {
            return None;
        }
        crate::behavior::on_state_replaced(self, pos, old, state, update_flags);
        // `Level.setBlock` (Level): the post-write tail runs only while
        // `onPlace` left `state` in place; a nested write skips it.
        if self.world.block_state(pos) != state {
            return Some(old);
        }
        if update_flags & flags::UPDATE_NEIGHBORS != 0 {
            crate::behavior::update_neighbors_at(self, pos, old.block());
            // `Level.setBlock` (Level): a new analog source re-runs the comparators.
            if crate::blocks::analog::has_analog_output(state) {
                crate::behavior::update_neighbour_for_output_signal(self, pos, state.block());
            }
        }
        if update_flags & flags::UPDATE_KNOWN_SHAPE == 0 {
            let nf = update_flags & !33;
            crate::behavior::update_indirect_neighbour_shapes(self, pos, old, nf);
            crate::behavior::update_neighbour_shapes(self, pos, state, nf, flags::UPDATE_LIMIT - 1);
            crate::behavior::update_indirect_neighbour_shapes(self, pos, state, nf);
        }
        Some(old)
    }

    /// `Level.destroyBlock` (Level) without drops: the cell
    /// becomes its fluid's legacy block (`FluidState.createLegacyBlock`).
    fn destroy_block(&mut self, pos: BlockPos, _drop: bool, _breaker: Option<EntityId>) -> bool {
        let old = self.get_block(pos);
        if old.is_air() {
            return false;
        }
        self.set_block(pos, crate::update::legacy_block_for(old), flags::UPDATE_ALL).is_some()
    }

    fn broadcast_level_event_at(&mut self, _event: i32, _pos: BlockPos, _data: i32) {}

    fn broadcast_sound_at(&mut self, _pos: BlockPos, _sound: &'static str, _volume: f32, _pitch: f32) {}

    fn broadcast_sound_vec(&mut self, _pos: mc_data::math::Vec3, _sound: &'static str, _volume: f32, _pitch: f32) {}

    fn spawn_item_entity_at(&mut self, _pos: BlockPos, _stack: ItemStack) {}

    fn drop_item_stack_at(&mut self, _pos: BlockPos, _stack: ItemStack) {}

    fn push_spawn_request(&mut self, _req: EntitySpawnRequest) {}

    /// The vanilla rule defaults (`GameRules`' static initializers, via
    /// [`crate::gamerules::default_int`]): a reference world generated by a
    /// fresh vanilla server carries the default rules, and the replay's fluid
    /// pass reads two of them — `WaterFluid.canConvertToSource`
    /// (`WaterFluid`) and `LavaFluid.canConvertToSource`
    /// (`LavaFluid`) gate infinite-source formation
    /// (`FlowingFluid`) behind `water_source_conversion` (default
    /// **true**, `GameRules`) and `lava_source_conversion` (default
    /// false, `GameRules`). Answering 0 for every rule turned the
    /// water rule off, so a falling-water cell next to two sources stayed
    /// flowing where vanilla converts it to a source.
    fn gamerule_int(&self, rule: &str) -> i64 {
        crate::gamerules::default_int(rule)
    }

    fn difficulty(&self) -> &str {
        "normal"
    }

    /// `ServerLevel` default simulation distance.
    fn simulation_distance(&self) -> i32 {
        10
    }

    fn any_player(&self, _f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool {
        false
    }

    fn for_each_player_chunk(&self, _f: &mut dyn FnMut(ChunkPos)) {}

    fn game_event_source(&self, _eid: EntityId) -> Option<SourceFlags> {
        None
    }

    /// The replay level holds no entities, so no UUID resolves (`ServerLevel.getEntity(UUID)`).
    fn entity_eid_by_uuid(&self, _uuid: uuid::Uuid) -> Option<EntityId> {
        None
    }
}
