//! Block-mutation helpers shared by the host's `Level.setBlock` /
//! `Level.destroyBlock` pipeline (which is an `impl Server` in
//! `beichen_server::world::update`) and the block code here:
//! `Block.UpdateFlags`, `dropResources`, `FluidState.createLegacyBlock`.
//!
//! The live host writes the section, heightmaps and lighting queues before
//! running the old block entity's removal hook. Removal, neighbour and
//! placement callbacks, and new block-entity creation follow in that order
//! (`LevelChunk`). Client and
//! neighbour updates and the shape cascade are the host's `Level.setBlock` tail.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::access::LevelAccess;

/// Entity network id — the host's eid space (players + `EntityStore`).
pub type EntityId = i32;

/// `Block.UpdateFlags` (Block).
pub mod flags {
    /// `UPDATE_NEIGHBORS` — neighbor shape/redstone updates.
    pub const UPDATE_NEIGHBORS: u32 = 1;
    /// `UPDATE_CLIENTS` — send block change to clients.
    pub const UPDATE_CLIENTS: u32 = 2;
    /// `UPDATE_INVISIBLE` — client-side only; forces sendBlockUpdated on the client.
    pub const UPDATE_INVISIBLE: u32 = 4;
    /// `UPDATE_IMMEDIATE` — neighbor updates run inline (no deferral).
    pub const UPDATE_IMMEDIATE: u32 = 8;
    /// `UPDATE_KNOWN_SHAPE` — skip `updateNeighbourShapes` (the shape pass).
    pub const UPDATE_KNOWN_SHAPE: u32 = 16;
    /// `UPDATE_SUPPRESS_DROPS` — skip loot drops on destroy/replace.
    pub const UPDATE_SUPPRESS_DROPS: u32 = 32;
    /// `UPDATE_MOVE_BY_PISTON` — the change is a piston move.
    pub const UPDATE_MOVE_BY_PISTON: u32 = 64;
    /// `UPDATE_SKIP_SHAPE_UPDATE_ON_WIRE` (Block).
    pub const UPDATE_SKIP_SHAPE_UPDATE_ON_WIRE: u32 = 128;
    /// `UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS` (Block) — commands pass this.
    pub const UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS: u32 = 256;
    /// `UPDATE_SKIP_ON_PLACE` (Block).
    pub const UPDATE_SKIP_ON_PLACE: u32 = 512;
    /// `UPDATE_ALL` = NEIGHBORS | CLIENTS.
    pub const UPDATE_ALL: u32 = UPDATE_NEIGHBORS | UPDATE_CLIENTS;
    /// `UPDATE_ALL_IMMEDIATE` (Block).
    pub const UPDATE_ALL_IMMEDIATE: u32 = UPDATE_ALL | UPDATE_IMMEDIATE;
    /// `UPDATE_SKIP_ALL_SIDEEFFECTS` (Block).
    pub const UPDATE_SKIP_ALL_SIDEEFFECTS: u32 =
        UPDATE_KNOWN_SHAPE | UPDATE_SUPPRESS_DROPS | UPDATE_SKIP_SHAPE_UPDATE_ON_WIRE
            | UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS | UPDATE_SKIP_ON_PLACE;
    /// Vanilla's shape/neighbour-update recursion cap (`updateLimit`, 512).
    pub const UPDATE_LIMIT: u32 = 512;
}

/// `Block.dropResources` (Block — `dropResources(state, level, pos,
/// blockEntity)` core): evaluate the block's loot table with `tool = null`
/// (the command/explosion path — no `hasCorrectToolForDrops` gate) and
/// `popResource` each stack. No `levelEvent` — `Level.destroyBlock` and
/// `LiquidBlock.shouldSpreadLiquid` (fluid displacement drops) share this.
///
/// `this_entity` is the destroying entity (`Block.getDrops`'s `entity` argument, the loot `this_entity` parameter).
/// `None` is `Block.dropResources(state, level, pos)`, which passes a null entity: neighbour updates, shape pops,
/// fluid displacement, pistons. A player break or an entity-caused break passes `Some`.
pub fn drop_block_resources(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    this_entity: Option<&mc_loot::EntityInfo<'_>>,
) {
    drop_block_resources_with_tool(server, pos, state, None, this_entity);
}

/// `Block.dropResources(state, level, pos, blockEntity, entity, tool)`
/// (`Block`): the loot table sees `tool` (`destroyedWith`, the
/// player's main hand — silk touch, fortune, shears, `match_tool`). `None`
/// is the `ItemStack.EMPTY` command/explosion/fluid path.
pub fn drop_block_resources_with_tool(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    tool: Option<&mc_protocol::item::ItemStack>,
    this_entity: Option<&mc_loot::EntityInfo<'_>>,
) {
    for stack in block_drop_list(server, pos, state, tool, this_entity) {
        server.spawn_item_entity_at(pos, stack);
    }
}

/// Evaluate and capture a drop list for callers that still have the block
/// entity in the world (e.g. `Level.destroyBlock`, `Level`).
pub fn block_drop_list(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    tool: Option<&mc_protocol::item::ItemStack>,
    this_entity: Option<&mc_loot::EntityInfo<'_>>,
) -> Vec<mc_protocol::item::ItemStack> {
    let Some(snapshot) = BlockDropSnapshot::capture(server.world(), pos, state) else { return Vec::new() };
    snapshot.drops(server, tool, this_entity)
}

/// The part of the old block entity that `Block.getDrops` can read after a
/// player has removed it (`ServerPlayerGameMode`).
pub struct BlockDropSnapshot {
    state: BlockState,
    components: Vec<(String, mc_protocol::item::DataComponent)>,
    sherds: Vec<mc_protocol::item::ItemStack>,
}

impl BlockDropSnapshot {
    pub fn capture(world: &crate::World, pos: BlockPos, state: BlockState) -> Option<Self> {
        if state.is_air() {
            return None;
        }
        // `MovingPistonBlock`: its carried state supplies the
        // table, but the moving-piston entity never supplies item components.
        if crate::blocks::piston::is_moving(state) {
            return Some(Self {
                state: world.moving_piston(pos)?.moved,
                components: Vec::new(),
                sherds: Vec::new(),
            });
        }
        let (components, sherds) = if state.physics().has_block_entity {
            (block_entity_components(world, pos, state), sherd_stacks(world, pos, state))
        } else {
            (Vec::new(), Vec::new())
        };
        Some(Self { state, components, sherds })
    }

    /// `Block`: loot is rolled
    /// after the player removal hooks, using the captured old entity.
    pub fn drops(
        self,
        server: &mut impl LevelAccess,
        tool: Option<&mc_protocol::item::ItemStack>,
        this_entity: Option<&mc_loot::EntityInfo<'_>>,
    ) -> Vec<mc_protocol::item::ItemStack> {
        let Self { state, components, sherds } = self;
        // Resolve against the server's datapack-overlaid loot table registry
        // (falling back to vanilla only for minimal test mocks).
        let (has_table, sequence) = if let Some(tables) = server.loot_tables() {
            (tables.for_block(state).is_some(), tables.block_random_sequence(state))
        } else {
            let Ok(tables) = mc_loot::LootTables::vanilla() else {
                return Vec::new();
            };
            (tables.for_block(state).is_some(), tables.block_random_sequence(state))
        };
        if !has_table {
            return Vec::new();
        }
        let getter = |name: &str| -> Option<mc_protocol::item::DataComponent> {
            components.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
        };
        let dynamic = |name: &str, out: &mut Vec<mc_protocol::item::ItemStack>| {
            if name == "minecraft:sherds" {
                out.extend(sherds.iter().cloned());
            }
        };
        let components_cb = (!components.is_empty()).then_some(&getter as &dyn Fn(&str) -> _);
        let dynamic_cb = (!sherds.is_empty()).then_some(&dynamic as &dyn Fn(&str, &mut Vec<_>));
        let weather = server.loot_weather();
        let day_time = server.loot_day_time();
        let mut drops = if let Some(key) = sequence.as_deref() {
            if let Some(mut rng) = server.take_random_sequence(key) {
                let mut stream = crate::access::LootStreamRng::Sequence(&mut rng);
                let out = roll_block_drops_from_access(
                    server,
                    state,
                    tool,
                    this_entity,
                    components_cb,
                    dynamic_cb,
                    weather,
                    day_time,
                    &mut stream,
                );
                server.put_random_sequence(key, rng);
                out
            } else {
                roll_block_drops_level_rng(
                    server,
                    state,
                    tool,
                    this_entity,
                    components_cb,
                    dynamic_cb,
                    weather,
                    day_time,
                )
            }
        } else {
            roll_block_drops_level_rng(
                server,
                state,
                tool,
                this_entity,
                components_cb,
                dynamic_cb,
                weather,
                day_time,
            )
        };
        // `LootModifierListener.onBlockDropItem` synthetic bridge.
        let path = mc_loot::block_path(state);
        server.block_loot_hook(&format!("minecraft:blocks/{path}"), &mut drops);
        drops
    }
}

#[allow(clippy::too_many_arguments)]
fn roll_block_drops_from_access<R: mc_loot::LootRng>(
    server: &impl LevelAccess,
    state: BlockState,
    tool: Option<&mc_protocol::item::ItemStack>,
    this_entity: Option<&mc_loot::EntityInfo<'_>>,
    components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>>,
    dynamic: Option<&dyn Fn(&str, &mut Vec<mc_protocol::item::ItemStack>)>,
    weather: Option<(bool, bool)>,
    day_time: Option<i64>,
    rng: &mut R,
) -> Vec<mc_protocol::item::ItemStack> {
    let tables = match server.loot_tables() {
        Some(t) => t,
        None => match mc_loot::LootTables::vanilla() {
            Ok(t) => t,
            Err(_) => return Vec::new(),
        },
    };
    tables.block_drops_full(
        state,
        tool,
        None,
        this_entity,
        components,
        dynamic,
        server.loot_enchantments(),
        server.loot_item_modifiers(),
        server.loot_predicates(),
        weather.map(|(r, _)| r),
        weather.map(|(_, t)| t),
        day_time,
        rng,
        true,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn roll_block_drops_level_rng(
    server: &mut impl LevelAccess,
    state: BlockState,
    tool: Option<&mc_protocol::item::ItemStack>,
    this_entity: Option<&mc_loot::EntityInfo<'_>>,
    components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>>,
    dynamic: Option<&dyn Fn(&str, &mut Vec<mc_protocol::item::ItemStack>)>,
    weather: Option<(bool, bool)>,
    day_time: Option<i64>,
) -> Vec<mc_protocol::item::ItemStack> {
    // Borrow `level.world_ticks.random` without conflicting with immutable `server`
    // queries by taking a clone of `game_rng` when needed, or taking the level
    // random out temporarily if present.
    let mut rng_taken = server.world_ticks_mut().random.clone();
    let mut stream = crate::access::LootStreamRng::Level(&mut rng_taken);
    let out = roll_block_drops_from_access(
        server,
        state,
        tool,
        this_entity,
        components,
        dynamic,
        weather,
        day_time,
        &mut stream,
    );
    server.world_ticks_mut().random = rng_taken;
    out
}

/// The block-entity source of loot `copy_components`
/// (`CopyComponentsFunction`).
/// The loot table selects the components and conditions (notably Silk Touch
/// for `bees`); the source only provides the values.
pub fn block_entity_components(
    world: &crate::World,
    pos: BlockPos,
    state: BlockState,
) -> Vec<(String, mc_protocol::item::DataComponent)> {
    use crate::item_components::component_from_nbt;
    use mc_protocol::item::{BeeOccupant, DataComponent};

    if crate::decorated_pot::is_decorated_pot(state.block().name()) {
        // `copy_components` with `source: block_entity` takes `pot_decorations`
        // (`decorated_pot.json`); an absent block entity copies nothing.
        let Some(pot) = world.decorated_pot(pos) else { return Vec::new() };
        let sides = pot.decorations().templates();
        return vec![(
            "minecraft:pot_decorations".to_string(),
            mc_protocol::item::DataComponent::PotDecorations(sides),
        )];
    }
    if crate::banner::is_banner(state.block().name()) {
        // `copy_components` with `source: block_entity` reads `BlockEntity.collectComponents`
        // (`white_banner.json`: `banner_patterns`, `custom_name`); an absent block entity copies nothing.
        let Some(be) = world.block_entity(pos) else { return Vec::new() };
        return crate::banner::named_components(be);
    }
    let Some(kind) = state.block().block_entity_type() else { return Vec::new() };
    if kind == "minecraft:beehive" {
        // `BeehiveBlockEntity`:
        // BeeData.toOccupant includes the live occupation timer, not the last save.
        let Some(hive) = world.beehive(pos) else { return Vec::new() };
        if hive.stored.is_empty() {
            return Vec::new();
        }
        let bees = hive.stored.iter().filter_map(|bee| {
            let mut entity_tag = bee.occupant.entity_nbt.clone();
            let entity_type = mc_data::registry::protocol_id("minecraft:entity_type", entity_tag.get_str("id")?)?;
            entity_tag.remove("id");
            Some(BeeOccupant {
                entity_type,
                entity_tag,
                ticks_in_hive: bee.ticks_in_hive,
                min_ticks_in_hive: bee.occupant.min_ticks_in_hive,
            })
        }).collect();
        return vec![("minecraft:bees".into(), DataComponent::Bees(bees))];
    }

    let Some(be) = world.block_entity(pos) else { return Vec::new() };
    let mut out = Vec::new();
    // BaseContainerBlockEntity; the beacon and enchanting
    // table use the same CustomName field, skulls use custom_name, and copper
    // golem statues store the name directly in the component map.
    if let Some(custom_name) = be.get("CustomName")
        .or_else(|| be.get("custom_name"))
        .or_else(|| be.get_compound("components")?.get("minecraft:custom_name"))
        .and_then(|tag| component_from_nbt("custom_name", tag))
    {
        out.push(("minecraft:custom_name".into(), custom_name));
    }
    match kind {
        "minecraft:shulker_box" => {
            if let Some(container) = be.get_list("Items").and_then(container_component) {
                out.push(("minecraft:container".into(), container));
            }
            if let Some(lock @ mc_nbt::Tag::Compound(_)) = be.get("lock") {
                out.push(("minecraft:lock".into(), DataComponent::Lock(lock.clone())));
            }
            // `RandomizableContainerBlockEntity`: a still
            // pending table and seed accompany the box, not its rolled loot.
            if let Some(loot_table) = be.get_str("LootTable").and_then(|s| s.parse().ok()) {
                let seed = be.get_long("LootTableSeed").unwrap_or_else(|| i64::from(be.get_int("LootTableSeed").unwrap_or(0)));
                out.push(("minecraft:container_loot".into(), DataComponent::ContainerLoot { loot_table, seed }));
            }
        }
        "minecraft:skull" => {
            // `SkullBlockEntity`: only player_head.json asks for
            // the profile and note-block sound; all skull tables can copy the name.
            for (key, component) in [("profile", "minecraft:profile"), ("note_block_sound", "minecraft:note_block_sound")] {
                if let Some(value) = be.get(key).and_then(|tag| component_from_nbt(key, tag)) {
                    out.push((component.into(), value));
                }
            }
        }
        _ => {}
    }
    out
}

/// `ItemContainerContents.fromItems(items)` — a dense `Option` list up to the
/// last non-empty slot (`ItemContainerContents`: `maxSlotIndex`
/// then `emptyContents(maxSlotIndex + 1)`).
fn container_component(items: &mc_nbt::List) -> Option<mc_protocol::item::DataComponent> {
    use mc_protocol::item::{DataComponent, ItemStackTemplate};

    let mut slots = Vec::new();
    for (slot, stack) in items.iter().filter_map(crate::items_nbt::stack_from_be) {
        if slot >= crate::shulker::CONTAINER_SIZE {
            continue;
        }
        if slot >= slots.len() {
            slots.resize_with(slot + 1, || None);
        }
        slots[slot] = Some(ItemStackTemplate {
            item: i32::from(stack.item.0),
            count: stack.count,
            patch: stack.patch,
        });
    }
    (!slots.is_empty()).then_some(DataComponent::ContainerContents(slots))
}

/// `FluidState.createLegacyBlock` → `getLegacyBlock` (FlowingFluid):
/// the block left behind when a block is destroyed. Empty → `air`; a fluid
/// (waterlogged or implicit) → `water`/`lava` with `level` set to the legacy
/// level (`8 - amount`, or `8` when falling).
pub fn legacy_block_for(state: BlockState) -> BlockState {
    // `SeagrassBlock.getFluidState` (`SeagrassBlock`) is `Fluids.WATER.getSource(false)`: the cell a seagrass
    // leaves (destroyed or replaced) becomes a water source. `TallSeagrassBlock` (a `DoublePlantBlock`) reports the same.
    if crate::blocks::grow::is_seagrass(state.block().name()) {
        return mc_data::block::state_from_name_and_props("minecraft:water", &[("level", "0")]).unwrap_or(BlockState::AIR);
    }
    let phys = state.physics();
    if !phys.has_fluid {
        return BlockState::AIR;
    }
    let Some(fluid_name) = mc_data::registry::entry_name("minecraft:fluid", phys.fluid_type as i32)
    else {
        return BlockState::AIR;
    };
    let block_name = match fluid_name {
        "minecraft:water" | "minecraft:flowing_water" => "minecraft:water",
        "minecraft:lava" | "minecraft:flowing_lava" => "minecraft:lava",
        _ => return BlockState::AIR,
    };
    // `getLegacyLevel`: source → 0, flowing → 8-amount, falling → 8.
    let level = if phys.fluid_falling {
        8
    } else {
        8 - phys.fluid_amount.min(8)
    };
    mc_data::block::state_from_name_and_props(block_name, &[("level", &level.to_string())])
        .unwrap_or(BlockState::AIR)
}

/// The sherds a broken decorated pot drops (`DecoratedPotBlock.getDrops`, the
/// `minecraft:sherds` dynamic drop, `DecoratedPotBlock`): each present side in
/// left, back, front, right order, and only while the pot's block entity exists.
pub fn sherd_stacks(world: &crate::World, pos: BlockPos, state: BlockState) -> Vec<mc_protocol::item::ItemStack> {
    if !crate::decorated_pot::is_decorated_pot(state.block().name()) {
        return Vec::new();
    }
    let Some(pot) = world.decorated_pot(pos) else { return Vec::new() };
    pot.decorations().dropped_sherds()
}
