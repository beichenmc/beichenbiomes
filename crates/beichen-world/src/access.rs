//! `LevelAccess` — the narrow `ServerLevel`/`LevelWriter` seam between the
//! world simulation and the server that hosts it.
//!
//! Every world-simulation function in this crate is generic over
//! `S: LevelAccess` instead of taking a concrete server type: block code
//! needs `set_block`/`schedule_*`/`world_ticks`, nothing more. The trait is
//! static-dispatch only (generics, no `dyn`) — a tick-path call through it
//! compiles to the same code as a direct `Server` method call.
//!
//! Vanilla analogue: block/fluid code in vanilla takes `Level`/`LevelAccessor`
//! /`ServerLevel`; here the impl is `beichen_server::Server` and the seam
//! carries the few `ServerLevel` extras vanilla reads through it (difficulty,
//! simulation distance, player positions, gamerules, broadcast).

use crate::blocks::BlockBehaviors;
use crate::game_event::{GameEvent, GameEventCtx, SourceFlags};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use mc_protocol::item::ItemStack;

use crate::fluid::FluidKind;
use crate::spawn::EntitySpawnRequest;
use crate::state::World;
use crate::ticks::WorldTicks;
use crate::update::EntityId;

/// Read-only probe of one connected player (world simulation only ever
/// reads position, chunk and the spectator flag — `DistanceManager`-
/// equivalent reachability tests).
#[derive(Clone, Copy, Debug)]
pub struct PlayerProbe {
    /// `Entity.getId` — the player eid (`GameEvent.Context.sourceEntity`
    /// resolution for game events emitted by players).
    pub eid: EntityId,
    /// Feet position (`Entity.position`).
    pub pos: Vec3,
    /// `Entity.chunkPosition`.
    pub chunk: ChunkPos,
    /// `Player.isSpectator` (`GAMEMODE_SPECTATOR`) — spectator players don't
    /// trigger fire spread or block-tick residency in vanilla terms.
    pub spectator: bool,
    /// `Player.isCreative` — `PlayerDetector.NO_CREATIVE_PLAYERS`
    /// (`trial_spawner`) skips creatives.
    pub creative: bool,
    /// `Entity.isAlive` (`EntitySelector.LIVING_ENTITY_STILL_ALIVE`) —
    /// `hasNearbyAlivePlayer` skips dead/respawning players.
    pub alive: bool,
    /// `Entity.isSteppingCarefully` = `isShiftKeyDown`
    /// (`Entity`) — the `VibrationSystem.User
    /// .isValidVibration` sneak check (`VibrationSystem`).
    pub sneaking: bool,
    /// The chest cells of this player's open chest menu (`(left, right)`,
    /// equal for a single chest), `None` when no chest menu is open.
    pub open_chest: Option<(BlockPos, BlockPos)>,
}

/// What world simulation needs from its host (`ServerLevel` + the config/
/// player slices vanilla reaches through it). Implemented by the server's
/// tick-thread owner; all methods map 1:1 onto its existing fields/methods.
pub trait LevelAccess {
    /// The loaded world (`ServerLevel` chunk store + `Level` block access).
    fn world(&self) -> &World;
    /// Mutable world access for the block hooks that touch block-entity
    /// state — `PotentSulfurBlock.validBlockState`'s `resetCountdown`
    /// (`PotentSulfurBlock`) reads
    /// `level.getBlockEntity(pos)` through it.
    fn world_mut(&mut self) -> &mut World;
    /// Per-block behavior table, pre-filtered by the profile's feature set
    /// at boot (`BlockBehaviors::build` — disabled `Kind`s are `Plain`):
    /// every runtime `classify` reads through this instead of re-checking
    /// feature flags per call.
    fn behaviors(&self) -> &BlockBehaviors;
    /// Scheduled-tick + `Level.random`/`randValue` state.
    fn world_ticks(&self) -> &WorldTicks;
    fn world_ticks_mut(&mut self) -> &mut WorldTicks;

    /// `Level.getBlockState` — the host's `set_block` pipeline's read half.
    fn get_block(&self, pos: BlockPos) -> BlockState;
    /// Same-chunk fast path for multi-cell read loops (leaf distance):
    /// `Some(chunk)` only when this host's [`get_block`](Self::get_block)
    /// returns exactly `chunk.get_block(cell)` for every cell in `cp`
    /// (hot-resident chunk store, height-range AIR rule included).
    /// The default `None` keeps callers on the per-cell `get_block`
    /// fallback — hosts with synthetic or region reads, and hosts whose
    /// `world()` is unreachable, override nothing and observe no change.
    /// Overrides must be pure probes satisfying that identity; a `Some`
    /// borrow is tied to `&self`, so no `&mut` call may intervene between
    /// resolving it and reading through it.
    fn hot_chunk(&self, _cp: ChunkPos) -> Option<&mc_world::Chunk> {
        None
    }
    /// `Level.dimension()` — the level's dimension id
    /// (`minecraft:overworld` / `minecraft:the_nether` / `minecraft:the_end`).
    /// Portal code branches on it (`BaseFireBlock.inPortalDimension`,
    /// `NetherPortalBlock.getPortalDestination`).
    fn dimension(&self) -> &mc_protocol::Identifier;
    /// `dimension()` as a `&str`, WITHOUT allocating. Per-tick paths (fire
    /// burnout, portal spawn, snow-golem melt, bee-hive rules) key the
    /// environment attributes by this string; `Identifier` has no `&str` view,
    /// so implementations cache it at construction.
    fn dimension_name(&self) -> &str;
    /// `Level.environmentAttributes()`'s dimension-typed constants — the
    /// `DimensionSpec` resolved for `dimension()` (the dimension type's
    /// `attributes` block: `bed_rule`, `respawn_anchor_works`,
    /// `water_evaporates`, `fast_lava`, `has_ender_dragon_fight`, …).
    /// Hosts without a spec concept get the overworld-shaped default —
    /// every env attribute reads as the overworld value (all false).
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec {
        crate::dimension::DimensionSpec::for_dimension(self.dimension_name())
    }
    /// Active plugin-owned regional fluid override covering `pos`, if any.
    fn fluid_rules_at(&self, _pos: BlockPos) -> Option<crate::fluid_regions::FluidRegionRules> {
        None
    }
    /// Whether lava flowing from `from_pos` to `to_pos` is permitted by active
    /// `contain_lava` regions.
    fn lava_flow_allowed(&self, _from_pos: BlockPos, _to_pos: BlockPos) -> bool {
        true
    }
    /// Paper `tick-rates.grass-spread` (default `1`; `<= 0` disables).
    fn grass_spread_rate(&self) -> i32 {
        1
    }
    /// Paper `tick-rates.dry-farmland` (default `1`; `<= 0` disables).
    fn dry_farmland_rate(&self) -> i32 {
        1
    }
    /// Paper `tick-rates.wet-farmland` (default `1`; `<= 0` disables).
    fn wet_farmland_rate(&self) -> i32 {
        1
    }
    /// `Level.getMinY()` — the level's build floor (`DimensionType.minY`).
    fn min_y(&self) -> i32;
    /// `Level.getMaxY()` — exclusive content ceiling.
    fn max_y(&self) -> i32;
    /// `Level.getWorldBorder().isWithinBounds(pos)` (`WorldBorder`). Hosts without a world
    /// border (the offline and probe worlds) answer `true`.
    fn is_within_world_border(&self, _pos: BlockPos) -> bool {
        true
    }
    /// `Level.setBlock` — host runs the vanilla mutation pipeline
    /// (onRemove/onPlace hooks, neighbor updates, client block updates).
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState>;
    /// `Level.destroyBlock`.
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool;
    /// `PistonMovingBlockEntity.moveCollidedEntities` + `moveStuckEntities`
    /// (`PistonMovingBlockEntity`): push the entities of this level that
    /// the piston at `pos` sweeps over, from `piston.progress` to `new_progress`.
    /// Only a host that holds entities overrides it; the offline and probe worlds have none.
    fn push_moving_piston_entities(&mut self, _pos: BlockPos, _piston: &crate::piston_moving::MovingPiston, _new_progress: f32) {}
    /// The analog reading of an item frame at `cell` facing `facing` (see
    /// [`ShapeContext::frame_analog_in_cell`]). Only a host with entities answers.
    fn item_frame_analog_at(&self, _cell: BlockPos, _facing: u8) -> Option<i32> {
        None
    }
    /// The feet-less centre of entity `eid` in this level (`Entity.position`), `None` when absent.
    fn entity_pos(&self, _eid: EntityId) -> Option<Vec3> {
        None
    }
    /// `DetectorRailBlock.getInteractingMinecartOfType(level, pos, AbstractMinecart.class,
    /// CONTAINER_ENTITY_SELECTOR)` → `getRedstoneSignalFromContainer` (`DetectorRailBlock`):
    /// the signal of the first container minecart on the rail cell at `pos`.
    fn container_minecart_signal_at(&self, _pos: BlockPos) -> Option<i32> {
        None
    }
    /// `DetectorRailBlock.getInteractingMinecartOfType(level, pos, AbstractMinecart.class, e -> true)`
    /// (`DetectorRailBlock`): whether any minecart's box overlaps `area`.
    /// Only a host with entities answers.
    fn minecart_in_box(&self, _area: mc_data::math::Aabb) -> bool {
        false
    }
    /// `TripWireBlock.checkPressed` (`TripWireBlock:checkPressed`): whether an entity that
    /// does not ignore block triggers overlaps `area` (`level.getEntities(null, area)`). Only a
    /// host with entities answers; the offline and probe worlds have none.
    fn entity_in_trigger_box(&self, _area: mc_data::math::Aabb) -> bool {
        false
    }
    /// `BasePressurePlateBlock.getSignalStrength`'s `level.getEntitiesOfClass` over `TOUCH_AABB`: the number of
    /// entities overlapping `area`, or with `living_only` only living ones (`LivingEntity`: players, mobs,
    /// armor stands, the dragon). Wooden plates use `Entity.class`; the weighted plates count all entities.
    /// Only a host with entities answers.
    fn plate_entities_in_box(&self, _area: mc_data::math::Aabb, _living_only: bool) -> usize {
        0
    }
    /// `ButtonBlock.checkPressed`'s `level.getEntitiesOfClass(AbstractArrow.class, box)`: the
    /// id of the first arrow-class entity (arrow, spectral arrow, trident) whose box overlaps
    /// `area`. Only a host with entities answers.
    fn arrow_in_box(&self, _area: mc_data::math::Aabb) -> Option<EntityId> {
        None
    }
    /// `CollectingNeighborUpdater` queue of this level: `addAndRun` pushes onto
    /// it and `runUpdates` drains it. Each level owns its own queue.
    fn neighbor_queue(&mut self) -> &mut crate::neighbor::NeighborQueue;

    /// `ScheduledTickAccess.scheduleTick(pos, Block, delay, priority)` —
    /// default impl mirrors the host body (`LevelAccessor.createTick` +
    /// the loaded-chunk gate `LevelTicks.schedule` applies). No-ops when
    /// the profile left `scheduled_ticks` off (nothing drains the queue).
    fn schedule_block_tick(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32) {
        if !self.behaviors().scheduled_ticks() {
            return;
        }
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        let chunk = self.world().chunk(cp);
        // A saved tick owns its key before unpack, including during generation replay
        // (`LevelChunkTicks`).
        if chunk.is_some() && self.world().has_saved_block_tick(pos, block) {
            return;
        }
        let loaded = chunk.is_some();
        if self.world_ticks_mut().schedule_block(pos, block, delay, priority, loaded)
            && let Some(lc) = self.world_mut().chunks.get_mut(&cp)
        {
            lc.chunk.set_dirty(true);
        }
    }
    /// `ScheduledTickAccess.scheduleTick(pos, Fluid, delay)` — NORMAL
    /// priority (vanilla never schedules fluids at another priority).
    /// No-ops when `fluids`/`scheduled_ticks` are off — a queued fluid
    /// tick would never drain and `hasScheduledTick` would lie.
    /// Saved ticks also reserve their key (`LevelChunkTicks`).
    fn schedule_fluid_tick(&mut self, pos: BlockPos, fluid: FluidKind, delay: i32) {
        if !self.behaviors().scheduled_ticks() || !self.behaviors().fluids() {
            return;
        }
        let cp = ChunkPos::new(pos.x >> 4, pos.z >> 4);
        let chunk = self.world().chunk(cp);
        if chunk.is_some() && self.world().has_saved_fluid_tick(pos, fluid) {
            return;
        }
        let loaded = chunk.is_some();
        if self.world_ticks_mut().schedule_fluid(pos, fluid, delay, loaded)
            && let Some(lc) = self.world_mut().chunks.get_mut(&cp)
        {
            lc.chunk.set_dirty(true);
        }
    }

    /// `ServerLevel.levelEvent` — queued on the level's `level_events`
    /// (drained by the host's `LEVEL_EVENT_FLUSH` section into player
    /// packets); `&mut` because the events buffer lives on the level.
    fn broadcast_level_event_at(&mut self, event: i32, pos: BlockPos, data: i32);
    /// `Level.playSound(null, pos, sound, SoundSource.BLOCKS, volume, pitch)`
    /// for block triggers (big dripleaf tilt up/down) — queued on the
    /// level's `sounds` (drained by `Server::flush_level_events`).
    fn broadcast_sound_at(&mut self, pos: BlockPos, sound: &'static str, volume: f32, pitch: f32);
    /// Parity probe hook: a scheduled block or fluid tick is about to run, in `LevelTicks.runCollectedTicks` order,
    /// with the trigger and priority it was queued with. Hosts ignore it (no-op default).
    fn scheduled_tick_runs(&mut self, _pos: BlockPos, _key: crate::ticks::RunKey, _trigger: i64, _priority: i32) {}
    /// `Level.playSound(null, x, y, z, …)` at an exact position (`TntBlock`,
    /// `PrimedTnt` at the cell's bottom centre). The block-position form above uses the cell centre.
    fn broadcast_sound_vec(&mut self, pos: mc_data::math::Vec3, sound: &'static str, volume: f32, pitch: f32);
    /// Records `actor` as the entity whose action the sounds and level events queued from now on carry (`Level::acting`
    /// in the server), and returns the previous one. A host that keeps no such record ignores it.
    fn set_acting(&mut self, _actor: Option<i32>) -> Option<i32> {
        None
    }
    /// Keeps the entity whose action is in progress (`Level::acting`) against the pressure plate at `pos`, so its
    /// release click, which runs on a scheduled tick with no entity, still carries that player
    /// (`BasePressurePlateBlock.checkPressed`). Without an acting entity it clears the record. A host that keeps no
    /// such record ignores it.
    fn keep_plate_actor(&mut self, _pos: BlockPos) {}
    /// Takes back the entity kept for the plate at `pos` by [`LevelAccess::keep_plate_actor`], if any.
    fn take_plate_actor(&mut self, _pos: BlockPos) -> Option<i32> {
        None
    }
    /// `Level.blockEvent(pos, block, b0, b1)` (`PotentSulfurBlock.onPlace`,
    /// `PotentSulfurBlock`) — queued on the level's `block_events`
    /// (drained by `Server::flush_level_events` into
    /// `ClientboundBlockEventPacket`); the BE `triggerEvent` half runs at
    /// the call site (`containers::broadcast_block_event`'s convention).
    fn broadcast_block_event_at(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        let _ = (pos, b0, b1, block);
    }
    /// `ServerLevel.blockEvent` for piston triggers: queued on the world's
    /// `block_event_queue` and run by `block_event::run_block_events` in the
    /// block-event window (`ServerLevel`). Piston events broadcast
    /// only once handled (`ServerLevel`).
    fn queue_block_event(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        self.world_mut().queue_block_event(pos, b0, b1, block);
    }
    /// Lift entities standing in the top 1/16 slab when farmland or dirt path
    /// turns back into full-height dirt.
    fn push_entities_up_from_soil(&mut self, _pos: BlockPos) {}
    /// `Level.addFreshEntity` for item drops (`Block.dropResources`).
    fn spawn_item_entity_at(&mut self, pos: BlockPos, stack: ItemStack);
    /// `Containers.dropItemStack` (`Containers`) at the raw block coordinates: no scatter.
    fn drop_item_stack_at(&mut self, pos: BlockPos, stack: ItemStack);
    /// `Level.addFreshEntity` for block-originated spawns (falling blocks,
    /// primed TNT) — queued on the host, drained in its tick.
    fn push_spawn_request(&mut self, req: EntitySpawnRequest);

    /// `GameRules.getInt` over the host's rule store (unknown rule → 0,
    /// like vanilla's unregistered-key fallback).
    fn gamerule_int(&self, rule: &str) -> i64;

    /// `Level.getDifficulty` as the config difficulty string
    /// (`"peaceful".."hard"` — fire spread maps it like
    /// `Difficulty.getId`).
    fn difficulty(&self) -> &str;
    /// `options.simulationDistance` (chunk radius used by
    /// `isPositionTickingWithEntitiesLoaded`/`forEachBlockTickingChunk`).
    fn simulation_distance(&self) -> i32;

    /// Gameplay RNG for host randomness that is not a port-exact vanilla
    /// stream (loot rolls, growth jitter). Defaults to entropy (mock
    /// hosts); the real host derives every stream from one boot seed, so a
    /// seeded server replays identically.
    fn game_rng(&mut self) -> mc_random::GameRng {
        mc_random::GameRng::entropy()
    }

    /// `ServerLevel.getRandomSequence(key)` (`LootContext`): the world's named sequence, taken out for one
    /// draw. `None` on a host without named sequences (worldgen, mocks); the draw then uses the level random.
    fn take_random_sequence(&mut self, _key: &str) -> Option<mc_random::XoroshiroRandomSource> {
        None
    }
    /// Writes back the sequence [`Self::take_random_sequence`] handed out, advanced by the draw.
    fn put_random_sequence(&mut self, _key: &str, _rng: mc_random::XoroshiroRandomSource) {}

    /// Any connected player satisfying `pred` (non-destructive peek —
    /// the host answers without exposing its player collection). Used for
    /// `canSpreadFireAround`-style proximity tests; fires per scheduled
    /// fire tick, not per block.
    fn any_player(&self, f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool;
    /// `ChestBlockEntity.getEntitiesWithContainerOpen().isEmpty()`
    /// (`WeatheringCopperChestBlock.randomTick`): true when a connected
    /// player has a chest menu open on `pos` or on its pair half.
    fn chest_open_at(&self, pos: BlockPos) -> bool {
        self.any_player(&mut |p| p.open_chest.is_some_and(|(a, b)| a == pos || b == pos))
    }
    /// `ChestBlockEntity.getOpenCount(level, pos)` (`ChestBlockEntity`): the connected players whose chest menu is
    /// open on this block entity (the clicked half). Zero without players.
    fn chest_open_count(&self, _pos: BlockPos) -> i32 {
        0
    }
    /// `JukeboxBlock.ownSignal` (`JukeboxBlock`): the jukebox's song player is playing.
    fn jukebox_playing(&self, pos: BlockPos) -> bool {
        self.world().jukebox(pos).is_some_and(|j| j.player.is_playing())
    }
    /// `ChestBlock.isCatSittingOnChest` (`ChestBlock`): a cat in the sitting pose inside the cell above `pos`.
    fn cat_sitting_on_chest(&self, _pos: BlockPos) -> bool {
        false
    }
    /// `WardenSpawnTracker.tryWarn` (`WardenSpawnTracker`) — the
    /// sculk-shrieker warning ladder. The trackers live on the host's player
    /// records (`ServerPlayer.wardenSpawnTracker`) and the nearby-warden gate
    /// scans the host's entity store, so the host runs the vanilla flow:
    /// 48-block nearby-warden check, the nearby players + the
    /// trigger, any-cooldown block, then the shared
    /// increase. Returns the new shared warning level, or `None`
    /// when vanilla returns `OptionalInt.empty()`.
    fn warden_try_warn(&mut self, pos: BlockPos, trigger: EntityId) -> Option<i32> {
        let _ = (pos, trigger);
        None
    }
    /// Run `f` once per connected player's chunk position (the
    /// `PLAYER_SIMULATION` ticket sources of the level's ticket snapshot).
    fn for_each_player_chunk(&self, f: &mut dyn FnMut(ChunkPos));

    /// The level's simulation ticket snapshot — which chunks are
    /// entity-ticking and block-ticking (`crate::tickets`). Built once per
    /// tick by the host (`Server::refresh_tickets`), read everywhere else,
    /// so the per-tick cost stays O(1) per lookup instead of a scan over the
    /// player list per entity or per chunk.
    fn tickets(&self) -> &crate::tickets::TicketLevels {
        self.world().tickets()
    }

    /// Queue a ticket-snapshot rebuild for the next read: the host answers by
    /// rebuilding from its own player list (`World::refresh_tickets`). Mock
    /// hosts recompute immediately from the world's ticket sets and an empty
    /// player list.
    fn refresh_tickets(&mut self) {
        let sim = self.simulation_distance();
        let mut players: Vec<ChunkPos> = Vec::new();
        self.for_each_player_chunk(&mut |cp| players.push(cp));
        self.world_mut().refresh_tickets(players.into_iter(), sim);
    }

    /// `SaplingBlock.advanceTree`'s `TreeGrower.growTree` arm
    /// (`SaplingBlock`, `TreeGrower`): run the
    /// worldgen feature placement for the sapling's grower on the live
    /// level — the host owns the `ConfiguredFeature` registry and the
    /// `FeatureLevel` bridge (`ServerLevel` places features on itself in
    /// vanilla). `true` when the tree grew. Default: no tree growth (mock
    /// hosts).
    fn grow_tree(&mut self, pos: BlockPos, state: BlockState) -> bool {
        let _ = (pos, state);
        false
    }

    /// `PortalCreateEvent` veto (`BaseFireBlock.onPlace`,
    /// `BaseFireBlock`): consulted before
    /// [`crate::portal::try_light_portal`] writes the portal blocks. `reason`
    /// is the Bukkit `CreateReason` name (`fire` is the only reason this path
    /// emits). Hosts without a mode answer `true` (vanilla lights it).
    fn portal_create_allowed(&mut self, pos: BlockPos, reason: &str) -> bool {
        let _ = (pos, reason);
        true
    }

    /// `InventoryPickupItemEvent` veto (`HopperBlockEntity.suckInItems`):
    /// consulted before a hopper pulls the ground item `stack` at `pos` into
    /// itself. Hosts without a mode answer `true` (vanilla takes it).
    fn hopper_pickup_allowed(&mut self, pos: BlockPos, stack: &ItemStack) -> bool {
        let _ = (pos, stack);
        true
    }

    /// Active server loot-table registry (vanilla base + datapack overrides).
    /// `None` on minimal mock hosts, which fall back to `mc_loot::LootTables::vanilla()`.
    fn loot_tables(&self) -> Option<&mc_loot::LootTables> {
        None
    }

    /// Active server enchantment registry for block loot rolls.
    fn loot_enchantments(&self) -> Option<&mc_loot::Enchantments> {
        None
    }

    /// Active datapack item-modifier registry for block loot rolls.
    fn loot_item_modifiers(&self) -> Option<&dyn mc_loot::ItemModifierLookup> {
        None
    }

    /// Active datapack predicate registry for block loot rolls.
    fn loot_predicates(&self) -> Option<&dyn mc_loot::PredicateLookup> {
        None
    }

    /// Current level weather `(raining, thundering)` for `weather_check` loot conditions.
    fn loot_weather(&self) -> Option<(bool, bool)> {
        None
    }

    /// Current level day time in ticks for `time_check` loot conditions.
    fn loot_day_time(&self) -> Option<i64> {
        None
    }

    /// `LootGenerateEvent` seam for block drops
    /// (`LootModifierListener.onBlockDropItem` synthetic bridge): fired from
    /// `update::drop_block_resources` after the loot table ran and before
    /// the drops are spawned. `table` is the `minecraft:blocks/<id>` key;
    /// `drops` is mutable (`event.getLoot()`).
    fn block_loot_hook(&mut self, table: &str, drops: &mut Vec<mc_protocol::item::ItemStack>) {
        let _ = (table, drops);
    }

    /// `LeavesDecayEvent` (`LeavesBlock.randomTick`, Paper patch:
    /// `LeavesBlock`) — a decaying leaf is about to drop and be
    /// removed. `extra_drops` collects stacks to spawn at the block center
    /// after the vanilla drop list (`AppleRateListener.onLeavesDecay`'s
    /// `dropItemNaturally`, `AppleRateListener`).
    fn leaves_decay_hook(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        extra_drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) {
        let _ = (pos, state, extra_drops);
    }

    /// Synchronous piston push/retract veto for protection plugins.
    /// Returns `true` to allow the piston move, `false` to cancel it before
    /// any world block is mutated.
    #[allow(clippy::too_many_arguments)]
    fn block_piston_allowed(
        &mut self,
        piston: BlockPos,
        direction: u8,
        extending: bool,
        moved_from: &[BlockPos],
        moved_to: &[BlockPos],
        destroyed: &[BlockPos],
    ) -> bool {
        let _ = (piston, direction, extending, moved_from, moved_to, destroyed);
        true
    }

    /// Synchronous fluid-flow veto (`water` / `lava`) for protection plugins.
    /// Returns `true` to allow flow from `from` into `to`, `false` to cancel.
    fn block_from_to_allowed(&mut self, from: BlockPos, to: BlockPos, fluid: &str) -> bool {
        let _ = (from, to, fluid);
        true
    }

    /// Synchronous fire spread / burnout / lava-ignition veto for protection plugins.
    /// Returns `true` to allow `source` to ignite/burn `target`, `false` to cancel.
    fn block_spread_allowed(&mut self, source: BlockPos, target: BlockPos, block: &str) -> bool {
        let _ = (source, target, block);
        true
    }

    /// The `GameEvent.Context.sourceEntity` flags `VibrationSystem.User
    /// .isValidVibration` (`VibrationSystem`) reads at
    /// delivery time (`Entity.isSpectator` `Entity`,
    /// `isSteppingCarefully`, `dampensVibrations`).
    /// `None` when the entity is not live on this host.
    fn game_event_source(&self, eid: EntityId) -> Option<SourceFlags>;

    /// `ServerLevel.getEntity(UUID)` (`VibrationInfo.getEntity`, `VibrationInfo`): the
    /// live runtime id of the entity with this UUID on this level, used to resolve a vibration
    /// restored from its saved UUID. `None` when the entity is not loaded here.
    fn entity_eid_by_uuid(&self, uuid: uuid::Uuid) -> Option<EntityId>;

    /// `LevelAccessor.gameEvent(Holder<GameEvent>, Vec3, GameEvent.Context)`
    /// (`LevelAccessor`, `ServerLevel`) — post a
    /// game event at `position`, delivering to every registered listener
    /// within the event's notification radius
    /// ([`crate::game_event::post`]).
    fn game_event(&mut self, event: GameEvent, position: Vec3, ctx: GameEventCtx) {
        let source = ctx.source.and_then(|eid| self.game_event_source(eid));
        let game_time = self.world_ticks().game_time();
        let visited = crate::game_event::listeners_in_range(
            self.world(),
            position,
            event.notification_radius(),
        );
        let back_signals = crate::sculk_sensor::calibrated_back_signals(self, event, &visited);
        crate::game_event::post_with_listeners(
            self.world_mut(),
            game_time,
            event,
            position,
            &ctx,
            source,
            &back_signals,
            visited,
        );
    }

    /// `LevelAccessor.gameEvent(Holder<GameEvent>, BlockPos, Context)`
    /// (`LevelAccessor`) — the block-position overload posts at
    /// the cell centre.
    fn game_event_at(&mut self, event: GameEvent, pos: BlockPos, ctx: GameEventCtx) {
        self.game_event(event, crate::game_event::center_of(pos), ctx);
    }
}

/// The slice of the level `Block.updateShape`'s dispatch reads and writes —
/// `blocks::update_shape` and every survival/shape helper it reaches.
///
/// Two hosts implement it: every [`LevelAccess`] (blanket impl below, so the
/// server and the replay harness are one-liners) and the worldgen region
/// adapter (`beichen_world::chunkgen`'s shape updater), which serves reads
/// from the proto-chunk region instead of a live `World` — the shape pass
/// `StructureTemplate.placeInWorld` runs while a piece is placed
/// (`StructureTemplate`) has no light engine and no tick queue
/// yet.
pub trait ShapeContext {
    /// See [`LevelAccess::behaviors`].
    fn behaviors(&self) -> &BlockBehaviors;
    /// `Level.getBlockState`.
    fn get_block(&self, pos: BlockPos) -> BlockState;
    /// `Level.setBlock`.
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState>;
    /// `Level.destroyBlock`.
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool;
    /// `ScheduledTickAccess.scheduleTick(pos, Block, delay, priority)`.
    fn schedule_block_tick(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32);
    /// `ScheduledTickAccess.scheduleTick(pos, Fluid, delay)`.
    fn schedule_fluid_tick(&mut self, pos: BlockPos, fluid: FluidKind, delay: i32);
    /// `Level.getMinY()`.
    fn min_y(&self) -> i32;
    /// `Level.getMaxY()`.
    fn max_y(&self) -> i32;
    /// `Level.dimension()`'s `DimensionType` constants.
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec;
    /// Active plugin-owned regional fluid override covering `pos`, if any.
    fn fluid_rules_at(&self, _pos: BlockPos) -> Option<crate::fluid_regions::FluidRegionRules> {
        None
    }
    /// Host gameplay randomness (`Level.getRandom`-shaped; not the worldgen
    /// stream).
    fn game_rng(&mut self) -> mc_random::GameRng;
    /// `Level.getRandom()`: the level's `LegacyRandomSource` for shape updates that draw from the level stream (the
    /// coral die tick, `CoralBlock` and `BaseCoralPlantTypeBlock`). `None` where the host has no level
    /// stream (a worldgen region); those callers fall back to [`Self::game_rng`].
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource>;
    /// `GameRules.getInt`.
    fn gamerule_int(&self, rule: &str) -> i64;
    /// `Level.getBrightness(LightLayer.BLOCK, pos)`.
    fn block_light_at(&self, pos: BlockPos) -> i32;
    /// `Level.getBrightness(LightLayer.SKY, pos)`.
    fn sky_light_at(&self, pos: BlockPos) -> i32;
    /// `Level.getSkyDarken()`.
    fn sky_darken(&self) -> i32;
    /// `Level.getDayTime()` (`LevelData.getDayTime`).
    fn day_time(&self) -> i64;
    /// `LevelTicks.hasScheduledTick(pos, block)` — the
    /// `ScheduledTickAccess.hasScheduledTick` read of
    /// `SpeleothemBlock.updateShape` (`SpeleothemBlock`).
    fn has_scheduled_block_tick(&self, pos: BlockPos, block: Block) -> bool;
    /// `PotentSulfurBlock.validBlockState`'s `resetCountdown()`
    /// (`PotentSulfurBlock`): the block entity's countdown reset,
    /// when the cell holds one.
    fn potent_sulfur_reset_countdown(&mut self, pos: BlockPos);
    /// `ComparatorBlock.getOutputSignal` (`ComparatorBlock`): the
    /// `OutputSignal` in the comparator's block entity, `0` when the cell holds none.
    fn comparator_output_signal(&self, pos: BlockPos) -> i32;
    /// `BlockState.hasAnalogOutputSignal` (`blocks::analog::has_analog_output`). A host with
    /// no block-entity state (worldgen) answers false.
    fn has_analog_output(&self, _state: BlockState) -> bool {
        false
    }
    /// `BlockState.getAnalogOutputSignal` (`blocks::analog::analog_output`) at `pos` read from
    /// `direction`. A host with no block-entity state answers 0.
    fn analog_output_at(&self, _pos: BlockPos, _state: BlockState, _direction: u8) -> i32 {
        0
    }
    /// The analog reading of the item frame at `cell` facing `facing`
    /// (`ItemFrame.getAnalogOutput`, `ItemFrame`), `None` without one.
    fn frame_analog_in_cell(&self, _cell: BlockPos, _facing: u8) -> Option<i32> {
        None
    }
    /// `ChestBlock.isCatSittingOnChest` (`ChestBlock`): a cat in the sitting pose inside the cell above `pos`.
    /// `ChestBlock.isChestBlockedAt` is this or a conductor above the chest.
    fn cat_sitting_on_chest(&self, _pos: BlockPos) -> bool {
        false
    }
    /// The open-viewer count of the chest at `pos` (`ChestBlockEntity.getOpenCount`), read by a trapped chest's signal
    /// (`TrappedChestBlock.ownSignal`, `TrappedChestBlock`).
    fn chest_open_count(&self, _pos: BlockPos) -> i32 {
        0
    }
    /// `JukeboxBlock.ownSignal` (`JukeboxBlock`), read by the redstone signal of a jukebox.
    fn jukebox_playing(&self, _pos: BlockPos) -> bool {
        false
    }
    /// The moving-piston block entity at `pos`
    /// (`PistonMovingBlockEntity`), for `MovingPistonBlock`'s
    /// block-entity-driven collision/support shapes
    /// (`MovingPistonBlock`, `PistonMovingBlockEntity`).
    /// A host without block-entity state answers `None` (the worldgen region).
    fn moving_piston_at(&self, _pos: BlockPos) -> Option<&crate::piston_moving::MovingPiston> {
        None
    }
}


impl<T: LevelAccess + ?Sized> ShapeContext for T {
    fn behaviors(&self) -> &BlockBehaviors {
        LevelAccess::behaviors(self)
    }
    fn get_block(&self, pos: BlockPos) -> BlockState {
        LevelAccess::get_block(self, pos)
    }
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
        LevelAccess::set_block(self, pos, state, flags)
    }
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool {
        LevelAccess::destroy_block(self, pos, drop, breaker)
    }
    fn schedule_block_tick(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32) {
        LevelAccess::schedule_block_tick(self, pos, block, delay, priority)
    }
    fn schedule_fluid_tick(&mut self, pos: BlockPos, fluid: FluidKind, delay: i32) {
        LevelAccess::schedule_fluid_tick(self, pos, fluid, delay)
    }
    fn min_y(&self) -> i32 {
        LevelAccess::min_y(self)
    }
    fn max_y(&self) -> i32 {
        LevelAccess::max_y(self)
    }
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec {
        LevelAccess::dimension_spec(self)
    }
    fn fluid_rules_at(&self, pos: BlockPos) -> Option<crate::fluid_regions::FluidRegionRules> {
        LevelAccess::fluid_rules_at(self, pos)
    }
    fn game_rng(&mut self) -> mc_random::GameRng {
        LevelAccess::game_rng(self)
    }
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource> {
        Some(&mut LevelAccess::world_ticks_mut(self).random)
    }
    fn gamerule_int(&self, rule: &str) -> i64 {
        LevelAccess::gamerule_int(self, rule)
    }
    fn block_light_at(&self, pos: BlockPos) -> i32 {
        crate::blocks::misc::block_light_of(self.world(), pos)
    }
    fn sky_light_at(&self, pos: BlockPos) -> i32 {
        crate::blocks::misc::sky_light_of(self.world(), pos)
    }
    fn sky_darken(&self) -> i32 {
        self.world().sky_darken()
    }
    fn day_time(&self) -> i64 {
        self.world().level_dat.time_of_day
    }
    /// `LevelChunkTicks` includes not-yet-unpacked ticks.
    fn has_scheduled_block_tick(&self, pos: BlockPos, block: Block) -> bool {
        self.world_ticks().blocks.has_scheduled(pos, block)
            || self.world().has_saved_block_tick(pos, block)
    }
    fn comparator_output_signal(&self, pos: BlockPos) -> i32 {
        LevelAccess::world(self)
            .block_entity(pos)
            .and_then(|tag| tag.get_int("OutputSignal"))
            .unwrap_or(0)
    }
    fn has_analog_output(&self, state: BlockState) -> bool {
        crate::blocks::analog::has_analog_output(state)
    }
    fn analog_output_at(&self, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
        crate::blocks::analog::analog_output(self, pos, state, direction)
    }
    fn frame_analog_in_cell(&self, cell: BlockPos, facing: u8) -> Option<i32> {
        LevelAccess::item_frame_analog_at(self, cell, facing)
    }
    fn chest_open_count(&self, pos: BlockPos) -> i32 {
        LevelAccess::chest_open_count(self, pos)
    }
    fn jukebox_playing(&self, pos: BlockPos) -> bool {
        LevelAccess::jukebox_playing(self, pos)
    }
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool {
        LevelAccess::cat_sitting_on_chest(self, pos)
    }

    fn potent_sulfur_reset_countdown(&mut self, pos: BlockPos) {
        if let Some(ps) = self.world_mut().potent_sulfur_mut(pos) {
            ps.reset_countdown();
        }
    }

    fn moving_piston_at(&self, pos: BlockPos) -> Option<&crate::piston_moving::MovingPiston> {
        LevelAccess::world(self).moving_piston(pos)
    }
}

impl LevelAccess for &mut (dyn LevelAccess + '_) {
    #[inline(always)]
    fn world(&self) -> &World { (**self).world() }
    #[inline(always)]
    fn world_mut(&mut self) -> &mut World { (**self).world_mut() }
    #[inline(always)]
    fn behaviors(&self) -> &BlockBehaviors { (**self).behaviors() }
    #[inline(always)]
    fn world_ticks(&self) -> &WorldTicks { (**self).world_ticks() }
    #[inline(always)]
    fn world_ticks_mut(&mut self) -> &mut WorldTicks { (**self).world_ticks_mut() }
    #[inline(always)]
    fn get_block(&self, pos: BlockPos) -> BlockState { (**self).get_block(pos) }
    #[inline(always)]
    fn hot_chunk(&self, cp: ChunkPos) -> Option<&mc_world::Chunk> { (**self).hot_chunk(cp) }
    #[inline(always)]
    fn dimension(&self) -> &mc_protocol::Identifier { (**self).dimension() }
    #[inline(always)]
    fn dimension_name(&self) -> &str { (**self).dimension_name() }
    #[inline(always)]
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec { (**self).dimension_spec() }
    #[inline(always)]
    fn fluid_rules_at(&self, pos: BlockPos) -> Option<crate::fluid_regions::FluidRegionRules> {
        (**self).fluid_rules_at(pos)
    }
    #[inline(always)]
    fn lava_flow_allowed(&self, from_pos: BlockPos, to_pos: BlockPos) -> bool {
        (**self).lava_flow_allowed(from_pos, to_pos)
    }
    #[inline(always)]
    fn min_y(&self) -> i32 { (**self).min_y() }
    #[inline(always)]
    fn max_y(&self) -> i32 { (**self).max_y() }
    #[inline(always)]
    fn is_within_world_border(&self, pos: BlockPos) -> bool { (**self).is_within_world_border(pos) }
    #[inline(always)]
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
        (**self).set_block(pos, state, flags)
    }
    #[inline(always)]
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool {
        (**self).destroy_block(pos, drop, breaker)
    }
    #[inline(always)]
    fn push_moving_piston_entities(
        &mut self,
        pos: BlockPos,
        piston: &crate::piston_moving::MovingPiston,
        new_progress: f32,
    ) {
        (**self).push_moving_piston_entities(pos, piston, new_progress)
    }
    #[inline(always)]
    fn item_frame_analog_at(&self, cell: BlockPos, facing: u8) -> Option<i32> {
        (**self).item_frame_analog_at(cell, facing)
    }
    #[inline(always)]
    fn entity_pos(&self, eid: EntityId) -> Option<Vec3> { (**self).entity_pos(eid) }
    #[inline(always)]
    fn container_minecart_signal_at(&self, pos: BlockPos) -> Option<i32> {
        (**self).container_minecart_signal_at(pos)
    }
    #[inline(always)]
    fn minecart_in_box(&self, area: mc_data::math::Aabb) -> bool { (**self).minecart_in_box(area) }
    #[inline(always)]
    fn entity_in_trigger_box(&self, area: mc_data::math::Aabb) -> bool { (**self).entity_in_trigger_box(area) }
    #[inline(always)]
    fn plate_entities_in_box(&self, area: mc_data::math::Aabb, living_only: bool) -> usize {
        (**self).plate_entities_in_box(area, living_only)
    }
    #[inline(always)]
    fn arrow_in_box(&self, area: mc_data::math::Aabb) -> Option<EntityId> { (**self).arrow_in_box(area) }
    #[inline(always)]
    fn neighbor_queue(&mut self) -> &mut crate::neighbor::NeighborQueue { (**self).neighbor_queue() }
    #[inline(always)]
    fn schedule_block_tick(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32) {
        (**self).schedule_block_tick(pos, block, delay, priority)
    }
    #[inline(always)]
    fn schedule_fluid_tick(&mut self, pos: BlockPos, fluid: FluidKind, delay: i32) {
        (**self).schedule_fluid_tick(pos, fluid, delay)
    }
    #[inline(always)]
    fn broadcast_level_event_at(&mut self, event: i32, pos: BlockPos, data: i32) {
        (**self).broadcast_level_event_at(event, pos, data)
    }
    #[inline(always)]
    fn broadcast_sound_at(&mut self, pos: BlockPos, sound: &'static str, volume: f32, pitch: f32) {
        (**self).broadcast_sound_at(pos, sound, volume, pitch)
    }
    #[inline(always)]
    fn scheduled_tick_runs(&mut self, pos: BlockPos, key: crate::ticks::RunKey, trigger: i64, priority: i32) {
        (**self).scheduled_tick_runs(pos, key, trigger, priority)
    }
    #[inline(always)]
    fn broadcast_sound_vec(&mut self, pos: mc_data::math::Vec3, sound: &'static str, volume: f32, pitch: f32) {
        (**self).broadcast_sound_vec(pos, sound, volume, pitch)
    }
    #[inline(always)]
    fn set_acting(&mut self, actor: Option<i32>) -> Option<i32> { (**self).set_acting(actor) }
    #[inline(always)]
    fn keep_plate_actor(&mut self, pos: BlockPos) { (**self).keep_plate_actor(pos) }
    #[inline(always)]
    fn take_plate_actor(&mut self, pos: BlockPos) -> Option<i32> { (**self).take_plate_actor(pos) }
    #[inline(always)]
    fn broadcast_block_event_at(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        (**self).broadcast_block_event_at(pos, b0, b1, block)
    }
    #[inline(always)]
    fn queue_block_event(&mut self, pos: BlockPos, b0: u8, b1: u8, block: Block) {
        (**self).queue_block_event(pos, b0, b1, block)
    }
    #[inline(always)]
    fn push_entities_up_from_soil(&mut self, pos: BlockPos) {
        (**self).push_entities_up_from_soil(pos)
    }
    #[inline(always)]
    fn spawn_item_entity_at(&mut self, pos: BlockPos, stack: ItemStack) {
        (**self).spawn_item_entity_at(pos, stack)
    }
    #[inline(always)]
    fn drop_item_stack_at(&mut self, pos: BlockPos, stack: ItemStack) {
        (**self).drop_item_stack_at(pos, stack)
    }
    #[inline(always)]
    fn push_spawn_request(&mut self, req: EntitySpawnRequest) { (**self).push_spawn_request(req) }
    #[inline(always)]
    fn gamerule_int(&self, rule: &str) -> i64 { (**self).gamerule_int(rule) }
    #[inline(always)]
    fn difficulty(&self) -> &str { (**self).difficulty() }
    #[inline(always)]
    fn simulation_distance(&self) -> i32 { (**self).simulation_distance() }
    #[inline(always)]
    fn game_rng(&mut self) -> mc_random::GameRng { (**self).game_rng() }
    #[inline(always)]
    fn take_random_sequence(&mut self, key: &str) -> Option<mc_random::XoroshiroRandomSource> {
        (**self).take_random_sequence(key)
    }
    #[inline(always)]
    fn put_random_sequence(&mut self, key: &str, rng: mc_random::XoroshiroRandomSource) {
        (**self).put_random_sequence(key, rng)
    }
    #[inline(always)]
    fn any_player(&self, f: &mut dyn FnMut(&PlayerProbe) -> bool) -> bool { (**self).any_player(f) }
    #[inline(always)]
    fn chest_open_at(&self, pos: BlockPos) -> bool { (**self).chest_open_at(pos) }
    #[inline(always)]
    fn chest_open_count(&self, pos: BlockPos) -> i32 { (**self).chest_open_count(pos) }
    #[inline(always)]
    fn jukebox_playing(&self, pos: BlockPos) -> bool { (**self).jukebox_playing(pos) }
    #[inline(always)]
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool { (**self).cat_sitting_on_chest(pos) }
    #[inline(always)]
    fn warden_try_warn(&mut self, pos: BlockPos, trigger: EntityId) -> Option<i32> {
        (**self).warden_try_warn(pos, trigger)
    }
    #[inline(always)]
    fn for_each_player_chunk(&self, f: &mut dyn FnMut(ChunkPos)) { (**self).for_each_player_chunk(f) }
    #[inline(always)]
    fn tickets(&self) -> &crate::tickets::TicketLevels { (**self).tickets() }
    #[inline(always)]
    fn refresh_tickets(&mut self) { (**self).refresh_tickets() }
    #[inline(always)]
    fn grow_tree(&mut self, pos: BlockPos, state: BlockState) -> bool { (**self).grow_tree(pos, state) }
    #[inline(always)]
    fn portal_create_allowed(&mut self, pos: BlockPos, reason: &str) -> bool {
        (**self).portal_create_allowed(pos, reason)
    }
    #[inline(always)]
    fn hopper_pickup_allowed(&mut self, pos: BlockPos, stack: &ItemStack) -> bool {
        (**self).hopper_pickup_allowed(pos, stack)
    }
    #[inline(always)]
    fn block_loot_hook(&mut self, table: &str, drops: &mut Vec<mc_protocol::item::ItemStack>) {
        (**self).block_loot_hook(table, drops)
    }
    #[inline(always)]
    fn leaves_decay_hook(
        &mut self,
        pos: BlockPos,
        state: BlockState,
        extra_drops: &mut Vec<mc_protocol::item::ItemStack>,
    ) {
        (**self).leaves_decay_hook(pos, state, extra_drops)
    }
    #[inline(always)]
    fn block_piston_allowed(
        &mut self,
        piston: BlockPos,
        direction: u8,
        extending: bool,
        moved_from: &[BlockPos],
        moved_to: &[BlockPos],
        destroyed: &[BlockPos],
    ) -> bool {
        (**self).block_piston_allowed(piston, direction, extending, moved_from, moved_to, destroyed)
    }
    #[inline(always)]
    fn block_from_to_allowed(&mut self, from: BlockPos, to: BlockPos, fluid: &str) -> bool {
        (**self).block_from_to_allowed(from, to, fluid)
    }
    #[inline(always)]
    fn block_spread_allowed(&mut self, source: BlockPos, target: BlockPos, block: &str) -> bool {
        (**self).block_spread_allowed(source, target, block)
    }
    #[inline(always)]
    fn game_event_source(&self, eid: EntityId) -> Option<SourceFlags> { (**self).game_event_source(eid) }
    #[inline(always)]
    fn entity_eid_by_uuid(&self, uuid: uuid::Uuid) -> Option<EntityId> { (**self).entity_eid_by_uuid(uuid) }
    #[inline(always)]
    fn game_event(&mut self, event: GameEvent, position: Vec3, ctx: GameEventCtx) {
        (**self).game_event(event, position, ctx)
    }
    #[inline(always)]
    fn game_event_at(&mut self, event: GameEvent, pos: BlockPos, ctx: GameEventCtx) {
        (**self).game_event_at(event, pos, ctx)
    }
}

impl ShapeContext for &mut (dyn ShapeContext + '_) {
    #[inline(always)]
    fn behaviors(&self) -> &BlockBehaviors { (**self).behaviors() }
    #[inline(always)]
    fn get_block(&self, pos: BlockPos) -> BlockState { (**self).get_block(pos) }
    #[inline(always)]
    fn set_block(&mut self, pos: BlockPos, state: BlockState, flags: u32) -> Option<BlockState> {
        (**self).set_block(pos, state, flags)
    }
    #[inline(always)]
    fn destroy_block(&mut self, pos: BlockPos, drop: bool, breaker: Option<EntityId>) -> bool {
        (**self).destroy_block(pos, drop, breaker)
    }
    #[inline(always)]
    fn schedule_block_tick(&mut self, pos: BlockPos, block: Block, delay: i32, priority: i32) {
        (**self).schedule_block_tick(pos, block, delay, priority)
    }
    #[inline(always)]
    fn schedule_fluid_tick(&mut self, pos: BlockPos, fluid: FluidKind, delay: i32) {
        (**self).schedule_fluid_tick(pos, fluid, delay)
    }
    #[inline(always)]
    fn min_y(&self) -> i32 { (**self).min_y() }
    #[inline(always)]
    fn max_y(&self) -> i32 { (**self).max_y() }
    #[inline(always)]
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec { (**self).dimension_spec() }
    #[inline(always)]
    fn fluid_rules_at(&self, pos: BlockPos) -> Option<crate::fluid_regions::FluidRegionRules> {
        (**self).fluid_rules_at(pos)
    }
    #[inline(always)]
    fn game_rng(&mut self) -> mc_random::GameRng { (**self).game_rng() }
    #[inline(always)]
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource> { (**self).level_random() }
    #[inline(always)]
    fn gamerule_int(&self, rule: &str) -> i64 { (**self).gamerule_int(rule) }
    #[inline(always)]
    fn block_light_at(&self, pos: BlockPos) -> i32 { (**self).block_light_at(pos) }
    #[inline(always)]
    fn sky_light_at(&self, pos: BlockPos) -> i32 { (**self).sky_light_at(pos) }
    #[inline(always)]
    fn sky_darken(&self) -> i32 { (**self).sky_darken() }
    #[inline(always)]
    fn day_time(&self) -> i64 { (**self).day_time() }
    #[inline(always)]
    fn has_scheduled_block_tick(&self, pos: BlockPos, block: Block) -> bool {
        (**self).has_scheduled_block_tick(pos, block)
    }
    #[inline(always)]
    fn potent_sulfur_reset_countdown(&mut self, pos: BlockPos) {
        (**self).potent_sulfur_reset_countdown(pos)
    }
    #[inline(always)]
    fn comparator_output_signal(&self, pos: BlockPos) -> i32 { (**self).comparator_output_signal(pos) }
    #[inline(always)]
    fn has_analog_output(&self, state: BlockState) -> bool { (**self).has_analog_output(state) }
    #[inline(always)]
    fn analog_output_at(&self, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
        (**self).analog_output_at(pos, state, direction)
    }
    #[inline(always)]
    fn frame_analog_in_cell(&self, cell: BlockPos, facing: u8) -> Option<i32> {
        (**self).frame_analog_in_cell(cell, facing)
    }
    #[inline(always)]
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool { (**self).cat_sitting_on_chest(pos) }
    #[inline(always)]
    fn chest_open_count(&self, pos: BlockPos) -> i32 { (**self).chest_open_count(pos) }
    #[inline(always)]
    fn jukebox_playing(&self, pos: BlockPos) -> bool { (**self).jukebox_playing(pos) }
    #[inline(always)]
    fn moving_piston_at(&self, pos: BlockPos) -> Option<&crate::piston_moving::MovingPiston> {
        (**self).moving_piston_at(pos)
    }
}

/// Crate-internal `Sized` read-only view over `&dyn ShapeContext`, used inside `*_dyn` kernels
/// that only borrow `&dyn ShapeContext` and pass it to read-only `&impl ShapeContext` helpers.
/// Always borrowed immutably (`&ReadShape`), so its `&mut self` methods are statically unreachable.
pub(crate) struct ReadShape<'a>(&'a dyn ShapeContext);

impl<'a> ReadShape<'a> {
    #[inline(always)]
    pub(crate) fn new(ctx: &'a dyn ShapeContext) -> Self {
        Self(ctx)
    }
}

impl ShapeContext for ReadShape<'_> {
    #[inline(always)]
    fn behaviors(&self) -> &BlockBehaviors { self.0.behaviors() }
    #[inline(always)]
    fn get_block(&self, pos: BlockPos) -> BlockState { self.0.get_block(pos) }
    fn set_block(&mut self, _pos: BlockPos, _state: BlockState, _flags: u32) -> Option<BlockState> {
        unreachable!("ReadShape is read-only")
    }
    fn destroy_block(&mut self, _pos: BlockPos, _drop: bool, _breaker: Option<EntityId>) -> bool {
        unreachable!("ReadShape is read-only")
    }
    fn schedule_block_tick(&mut self, _pos: BlockPos, _block: Block, _delay: i32, _priority: i32) {
        unreachable!("ReadShape is read-only")
    }
    fn schedule_fluid_tick(&mut self, _pos: BlockPos, _fluid: FluidKind, _delay: i32) {
        unreachable!("ReadShape is read-only")
    }
    #[inline(always)]
    fn min_y(&self) -> i32 { self.0.min_y() }
    #[inline(always)]
    fn max_y(&self) -> i32 { self.0.max_y() }
    #[inline(always)]
    fn dimension_spec(&self) -> crate::dimension::DimensionSpec { self.0.dimension_spec() }
    #[inline(always)]
    fn fluid_rules_at(&self, pos: BlockPos) -> Option<crate::fluid_regions::FluidRegionRules> {
        self.0.fluid_rules_at(pos)
    }
    fn game_rng(&mut self) -> mc_random::GameRng {
        unreachable!("ReadShape is read-only")
    }
    fn level_random(&mut self) -> Option<&mut mc_random::LegacyRandomSource> {
        unreachable!("ReadShape is read-only")
    }
    #[inline(always)]
    fn gamerule_int(&self, rule: &str) -> i64 { self.0.gamerule_int(rule) }
    #[inline(always)]
    fn block_light_at(&self, pos: BlockPos) -> i32 { self.0.block_light_at(pos) }
    #[inline(always)]
    fn sky_light_at(&self, pos: BlockPos) -> i32 { self.0.sky_light_at(pos) }
    #[inline(always)]
    fn sky_darken(&self) -> i32 { self.0.sky_darken() }
    #[inline(always)]
    fn day_time(&self) -> i64 { self.0.day_time() }
    #[inline(always)]
    fn has_scheduled_block_tick(&self, pos: BlockPos, block: Block) -> bool {
        self.0.has_scheduled_block_tick(pos, block)
    }
    fn potent_sulfur_reset_countdown(&mut self, _pos: BlockPos) {
        unreachable!("ReadShape is read-only")
    }
    #[inline(always)]
    fn comparator_output_signal(&self, pos: BlockPos) -> i32 { self.0.comparator_output_signal(pos) }
    #[inline(always)]
    fn has_analog_output(&self, state: BlockState) -> bool { self.0.has_analog_output(state) }
    #[inline(always)]
    fn analog_output_at(&self, pos: BlockPos, state: BlockState, direction: u8) -> i32 {
        self.0.analog_output_at(pos, state, direction)
    }
    #[inline(always)]
    fn frame_analog_in_cell(&self, cell: BlockPos, facing: u8) -> Option<i32> {
        self.0.frame_analog_in_cell(cell, facing)
    }
    #[inline(always)]
    fn cat_sitting_on_chest(&self, pos: BlockPos) -> bool { self.0.cat_sitting_on_chest(pos) }
    #[inline(always)]
    fn chest_open_count(&self, pos: BlockPos) -> i32 { self.0.chest_open_count(pos) }
    #[inline(always)]
    fn jukebox_playing(&self, pos: BlockPos) -> bool { self.0.jukebox_playing(pos) }
    #[inline(always)]
    fn moving_piston_at(&self, pos: BlockPos) -> Option<&crate::piston_moving::MovingPiston> {
        self.0.moving_piston_at(pos)
    }
}

/// The RNG one loot draw uses, picked per table by [`with_loot_stream`].
pub enum LootStreamRng<'a> {
    /// `Level.getRandom()`.
    Level(&'a mut mc_random::LegacyRandomSource),
    /// The table's named `random_sequence` (`ServerLevel.getRandomSequence`).
    Sequence(&'a mut mc_random::XoroshiroRandomSource),
    /// A host with no level stream (worldgen): the game stream.
    Game(&'a mut mc_random::GameRng),
}

impl mc_loot::LootRng for LootStreamRng<'_> {
    fn next_f32(&mut self) -> f32 {
        match self {
            Self::Level(r) => r.next_float(),
            Self::Sequence(r) => r.next_float(),
            Self::Game(r) => mc_loot::LootRng::next_f32(*r),
        }
    }
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        match self {
            Self::Level(r) => r.next_int_bound(bound),
            Self::Sequence(r) => r.next_int_bound(bound),
            Self::Game(r) => mc_loot::LootRng::next_i32(*r, bound),
        }
    }
    fn next_bool(&mut self) -> bool {
        match self {
            Self::Level(r) => r.next_boolean(),
            Self::Sequence(r) => r.next_boolean(),
            Self::Game(r) => mc_loot::LootRng::next_bool(*r),
        }
    }
}

/// A loot stream the host takes out for one draw (`Server::take_loot_stream`) and writes back afterwards: the table's named
/// sequence, or the level random.
pub enum LootStream<'k> {
    /// `Level.getRandom()`, moved out of the level.
    Level(mc_random::LegacyRandomSource),
    /// The named `random_sequence` `key` (borrowed from the table, so a draw does not allocate), taken from the store.
    Sequence(&'k str, mc_random::XoroshiroRandomSource),
}

impl LootStream<'_> {
    /// The draw adapter over this stream.
    pub fn rng(&mut self) -> LootStreamRng<'_> {
        match self {
            Self::Level(r) => LootStreamRng::Level(r),
            Self::Sequence(_, r) => LootStreamRng::Sequence(r),
        }
    }
}

/// Runs `draw` with the stream a loot table draws from (`LootContext.Builder.create`, `LootContext`): the
/// table's named `random_sequence` when it declares one and the host keeps named sequences, else `Level.random`. The
/// named sequence is taken out for the draw and written back advanced.
pub fn with_loot_stream<A: LevelAccess + ?Sized, T>(
    access: &mut A,
    sequence: Option<&str>,
    draw: impl FnOnce(&mut LootStreamRng<'_>) -> T,
) -> T {
    if let Some(key) = sequence {
        if let Some(mut rng) = access.take_random_sequence(key) {
            let out = draw(&mut LootStreamRng::Sequence(&mut rng));
            access.put_random_sequence(key, rng);
            return out;
        }
    }
    match ShapeContext::level_random(access) {
        Some(random) => draw(&mut LootStreamRng::Level(random)),
        None => {
            let mut game = LevelAccess::game_rng(access);
            draw(&mut LootStreamRng::Game(&mut game))
        }
    }
}
