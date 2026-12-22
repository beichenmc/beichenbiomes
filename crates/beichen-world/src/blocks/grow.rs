//! Soil: grass/mycelium/podzol/dirt/path/farmland (`DirtPathBlock`,
//! `FarmlandBlock`, `SnowyBlock`, `SpreadingSnowyBlock`).

use super::dir;
use super::{at, prop, schedule_tick, set, sturdy};
use crate::access::LevelAccess;
use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// `snowy` flag from the block above (`SnowyBlock.isSnowySetting` — tag
/// `minecraft:snow`).
fn snowy_setting(above: BlockState) -> bool {
    above.block().is_in_tag("minecraft:snow")
}

/// Grass/dirt/path placement identity + snowy flag; path/farmland fall back
/// to dirt when they can't survive.
pub fn soil_place(server: &impl LevelAccess, me: BlockState, pos: BlockPos) -> BlockState {
    let name = me.block().name();
    let mut s = me;
    if me.property("snowy").is_some() {
        let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
        s = set(s, "snowy", if snowy_setting(above) { "true" } else { "false" });
    }
    if name == "minecraft:farmland" || name == "minecraft:dirt_path" {
        if !soil_survives(server, s, pos) {
            return Block::from_name("minecraft:dirt").map(|b| b.default_state()).unwrap_or(me);
        }
    }
    s
}

/// Soil shape: `snowy` follows the block above; path/farmland schedule a
/// delay-1 turn-to-dirt tick when covered.
pub fn soil_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    let name = state.block().name();
    let mut s = state;
    if dir_to_neighbor == dir::UP {
        if state.property("snowy").is_some() {
            let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
            s = set(s, "snowy", if snowy_setting(above) { "true" } else { "false" });
        }
        if (name == "minecraft:farmland" || name == "minecraft:dirt_path")
            && !soil_survives(server, s, pos)
        {
            schedule_tick(server, pos, state.block(), 1);
        }
    }
    s
}

/// `canSurvive` of the candidate `state` at `pos` (`FarmlandBlock.canSurvive`, `DirtPathBlock.canSurvive`). The block name
/// comes from `state`: a placement asks about a cell that still holds the old block.
pub fn soil_survives(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let name = state.block().name();
    let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
    if name == "minecraft:dirt_path" {
        return !above.physics().solid || above.block().is_in_tag("minecraft:fence_gates");
    }
    if name == "minecraft:farmland" {
        return !above.physics().solid || above.block().is_in_tag("minecraft:maintains_farmland");
    }
    true
}

/// Path/farmland scheduled tick → `FarmlandBlock.turnToDirt`
/// (`FarmlandBlock`: `tick` only checks `canSurvive`).
pub fn soil_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let name = state.block().name();
    if (name == "minecraft:farmland" || name == "minecraft:dirt_path")
        && !soil_survives(server, state, pos)
    {
        turn_to_dirt(server, pos);
    }
}

/// `FarmlandBlock.randomTick` (`FarmlandBlock`):
///
/// ```java
/// int moisture = state.getValue(MOISTURE);
/// if (!isNearWater(level, pos) && !level.isRainingAt(pos.above())) {
///    if (moisture > 0) setBlock(pos, state.setValue(MOISTURE, moisture - 1), 2);
///    else if (!shouldMaintainFarmland(level, pos)) turnToDirt(...);
/// } else if (moisture < 7) {
///    setBlock(pos, state.setValue(MOISTURE, 7), 2);
/// }
/// ```
///
/// Runs from `BlockState.randomTick` (`tick_random`'s `Soil` arm), the same
/// 1-in-`randomTickSpeed`-per-section cadence as vanilla; the
/// `is_near_water` scan is vanilla's own 9x2x9 box and only runs for
/// farmland, never for the other `Soil` members.
pub fn soil_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let game_time = server.world_ticks().game_time();
    if state.block().name() != "minecraft:farmland" {
        let rate = server.grass_spread_rate();
        if rate <= 0 || (rate > 1 && game_time % rate as i64 != 0) {
            return;
        }
        // Only `FarmlandBlock` has a moisture state; the other soil blocks
        // take the grass spread/decay pass.
        return grass_random_tick(server, pos, state);
    }
    let moisture = state
        .property("moisture")
        .and_then(|m| if m.len() == 1 { m.as_bytes()[0].checked_sub(b'0') } else { None })
        .map(|d| d as i32)
        .unwrap_or(0);
    let wet = is_near_water(server, pos) || raining_at_above(server, pos);
    let rate = if wet {
        server.wet_farmland_rate()
    } else {
        server.dry_farmland_rate()
    };
    if rate <= 0 || (rate > 1 && game_time % rate as i64 != 0) {
        return;
    }
    // Moisture changes update the client but do not produce a vibration.
    // Only the transition to dirt below emits BLOCK_CHANGE.
    if !wet {
        if moisture > 0 {
            if let Some(new_state) = state.with_property("moisture", MOISTURE_NAMES[moisture as usize - 1]) {
                server.set_block(pos, new_state, 2);
            }
        } else if !should_maintain_farmland(server, pos) {
            turn_to_dirt(server, pos);
        }
    } else if moisture < 7 {
        if let Some(new_state) = state.with_property("moisture", "7") {
            server.set_block(pos, new_state, 2);
        }
    }
}

/// `FarmlandBlock.turnToDirt`: lift entities standing in the top
/// 1/16 slab and replace the block with full-height dirt (`flags = 3`).
fn turn_to_dirt(server: &mut impl LevelAccess, pos: BlockPos) {
    server.push_entities_up_from_soil(pos);
    let dirt = Block::from_name("minecraft:dirt").map(|b| b.default_state()).unwrap_or(BlockState::AIR);
    server.set_block(pos, dirt, 3);
    // `FarmBlock.turnToDirt`'s `setBlock(pos, dirt, 3)` posts `BLOCK_CHANGE`
    // through `Level.setBlock` (flag 512 not set), Context.of(newState).
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(dirt)),
    );
}

/// `FarmlandBlock.MOISTURE` property values (`0..=7`, `IntegerProperty` over
/// single-digit strings): a static table, because `format!`/`to_string` here
/// would allocate on every farmland random tick.
const MOISTURE_NAMES: [&str; 7] = ["0", "1", "2", "3", "4", "5", "6"];

/// `FarmlandBlock.isNearWater` (`FarmlandBlock`): any water fluid
/// in the `(-4,0,-4)..=(4,1,4)` box around the farmland.
fn is_near_water(server: &impl LevelAccess, pos: BlockPos) -> bool {
    for dy in 0..=1 {
        for dz in -4..=4 {
            for dx in -4..=4 {
                let p = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                let ph = at(server, p).physics();
                if ph.has_fluid && ph.fluid_type == crate::fluid::FluidKind::WATER.id() {
                    return true;
                }
            }
        }
    }
    false
}

/// `level.isRainingAt(pos.above())` — the shared
/// [`crate::weather::is_raining_at`] (`Level`), so the farmland
/// gate and the fire/riptide gate can never disagree.
fn raining_at_above(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let sea = server.dimension_spec().sea_level;
    let raining = server.world().weather.raining;
    if !raining {
        return false;
    }
    crate::weather::is_raining_at(server, raining, above, sea)
}

/// `FarmlandBlock.shouldMaintainFarmland` (`FarmlandBlock`): the
/// block above is in `#maintains_farmland`.
fn should_maintain_farmland(server: &impl LevelAccess, pos: BlockPos) -> bool {
    at(server, BlockPos::new(pos.x, pos.y + 1, pos.z))
        .block()
        .is_in_tag("minecraft:maintains_farmland")
}

/// `SpreadingSnowyBlock.canStayAlive` (`SpreadingSnowyBlock`) for a grass-like `state` at `pos`: a snow
/// layer of one above keeps it; a full fluid above kills it; otherwise the light dampening into the cell from above
/// must stay below 15 (`LightEngine.getLightDampeningInto`, `LightEngine`).
fn spreading_can_stay_alive(server: &impl LevelAccess, state: BlockState, pos: BlockPos) -> bool {
    let above_pos = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let above = at(server, above_pos);
    if above.block().name() == "minecraft:snow" && prop(above, "layers") == Some("1") {
        return true;
    }
    if crate::fluid::is_full_fluid_at(server, above_pos) {
        return false;
    }
    mc_world::light::shape::light_dampening_into(state, above, mc_world::light::shape::Dir::Up, above.physics().light_dampening as i32) < 15
}

/// `SpreadingSnowyBlock.canPropagate` (`SpreadingSnowyBlock`): `canStayAlive` for the target, and no water
/// above it.
fn spreading_can_propagate(server: &impl LevelAccess, state: BlockState, pos: BlockPos) -> bool {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    spreading_can_stay_alive(server, state, pos) && !crate::fluid::is_water_fluid_at(server, above)
}

fn cached_dirt_state() -> Option<BlockState> {
    static DIRT: std::sync::OnceLock<Option<BlockState>> = std::sync::OnceLock::new();
    *DIRT.get_or_init(|| Block::from_name("minecraft:dirt").map(|b| b.default_state()))
}

/// `SpreadingSnowyBlock.randomTick` (`SpreadingSnowyBlock`) for grass, mycelium and podzol (the base block
/// is dirt): a failed `canStayAlive` turns the block into dirt with `setBlockAndUpdate`; with at least 9 raw brightness
/// above, four random cells in `±1, -3..+1, ±1` that are dirt and can propagate become the same block, with `snowy`
/// set from the block above them (`isSnowySetting`, `SnowyBlock`).
pub fn grass_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let name = state.block().name();
    if !matches!(name, "minecraft:grass_block" | "minecraft:mycelium" | "minecraft:podzol") {
        return;
    }
    let Some(dirt) = cached_dirt_state() else { return };
    if !spreading_can_stay_alive(server, state, pos) {
        server.set_block(pos, dirt, 3);
        return;
    }
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if crate::blocks::misc::max_local_raw_brightness(&*server, above) < 9 {
        return;
    }
    let target_default = state.block().default_state();
    for _ in 0..4 {
        let rng = &mut server.world_ticks_mut().random;
        let dx = rng.next_int_bound(3) - 1;
        let dy = rng.next_int_bound(5) - 3;
        let dz = rng.next_int_bound(3) - 1;
        let test = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        if at(server, test).block() == dirt.block() && spreading_can_propagate(server, target_default, test) {
            let snowy = snowy_setting(at(server, BlockPos::new(test.x, test.y + 1, test.z)));
            let next = set(target_default, "snowy", if snowy { "true" } else { "false" });
            server.set_block(test, next, 3);
        }
    }
}

/// Rail survival: `BaseRailBlock.canSurvive` (`BaseRailBlock`) is `Block.canSupportRigidBlock`
/// (`Block`), `isFaceSturdy(UP, SupportType.RIGID)`: the RIGID frame test, of which a FULL face is a case.
pub fn rail_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    super::sturdy_rigid(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP)
}

/// Below-sturdy survival: carpets and the remaining kinds sit on a full-up face.
/// Vanilla per-block soil checks (`BushBlock.mayPlaceOn`) are approximated.
pub fn below_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP)
}

/// The `VegetationBlock` plants of the below-sturdy kind: flowers, grass, ferns and the double plants
/// (`FlowerBlock`, `TallGrassBlock`, `DoublePlantBlock` all extend `VegetationBlock`, `VegetationBlock`).
/// Plants whose survival is `VegetationBlock.mayPlaceOn` = `#supports_vegetation` (`VegetationBlock`) without
/// an override: flowers (`FlowerBlock`), `BushBlock` (bush), `FireflyBushBlock`, `EyeblossomBlock`, the double plants and
/// grass. Dead bush, dry grass, mushrooms and the rest override survival and are routed separately.
pub fn is_vegetation_plant(name: &str) -> bool {
    matches!(
        name,
        "minecraft:poppy"
            | "minecraft:dandelion"
            | "minecraft:oxeye_daisy"
            | "minecraft:cornflower"
            | "minecraft:lily_of_the_valley"
            | "minecraft:azure_bluet"
            | "minecraft:tulip"
            | "minecraft:allium"
            | "minecraft:orchid"
            | "minecraft:torchflower"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
            | "minecraft:pitcher_plant"
            | "minecraft:bush"
            | "minecraft:red_shrub"
            | "minecraft:pink_petals"
            | "minecraft:wildflowers"
            | "minecraft:firefly_bush"
            | "minecraft:open_eyeblossom"
            | "minecraft:closed_eyeblossom"
            | "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:grass"
            | "minecraft:fern"
    )
}

/// `VegetationBlock.canSurvive` (`VegetationBlock`): `mayPlaceOn(below)` = `state.is(SUPPORTS_VEGETATION)`
/// (`VegetationBlock`). A lower or single half needs the tag under it.
pub fn vegetation_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("minecraft:supports_vegetation", below.block().0)
}

/// The survival rule of a below-sturdy block. The upper half of a double plant survives only over its own plant's lower
/// half (`DoublePlantBlock.canSurvive`, `DoublePlantBlock`), so a sturdy block under it does not count. A
/// lower or single half is [`seagrass_survives`] (seagrass) or [`vegetation_survives`] (other vegetation plants);
/// anything else is the full-face rule ([`below_survives`]).
pub fn below_sturdy_survives(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let name = state.block().name();
    if prop(state, "half") == Some("upper") {
        let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
        return below.block().name() == name && prop(below, "half") == Some("lower");
    }
    if is_seagrass(name) {
        return seagrass_survives(server, pos);
    }
    // `SeaPickleBlock.mayPlaceOn` (`SeaPickleBlock`): a non-empty UP collision face, or an UP-sturdy support.
    if name == "minecraft:sea_pickle" {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        return super::collision_face(server, below, dir::UP) || sturdy(server, below, dir::UP);
    }
    // `DryVegetationBlock.mayPlaceOn` (DryVegetationBlock, `SUPPORTS_DRY_VEGETATION`): the dead bush and the
    // short and tall dry grass (`TallDryGrassBlock` extends it) are not full-face plants.
    if matches!(name, "minecraft:dead_bush" | "minecraft:short_dry_grass" | "minecraft:tall_dry_grass") {
        let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
        return mc_data::tags::block_contains("minecraft:supports_dry_vegetation", below.block().0);
    }
    // `NetherRootsBlock.mayPlaceOn` (NetherRootsBlock, the per-type support tag) and
    // `NetherSproutsBlock.mayPlaceOn` (NetherSproutsBlock, `#supports_nether_sprouts`).
    let nether_support = match name {
        "minecraft:warped_roots" => Some("minecraft:supports_warped_roots"),
        "minecraft:crimson_roots" => Some("minecraft:supports_crimson_roots"),
        "minecraft:nether_sprouts" => Some("minecraft:supports_nether_sprouts"),
        // `NetherFungusBlock.mayPlaceOn` (NetherFungusBlock): `state.is(supportBlocks)`, the per-type tag.
        "minecraft:warped_fungus" => Some("minecraft:supports_warped_fungus"),
        "minecraft:crimson_fungus" => Some("minecraft:supports_crimson_fungus"),
        _ => None,
    };
    if let Some(tag) = nether_support {
        let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
        return mc_data::tags::block_contains(tag, below.block().0);
    }
    if is_vegetation_plant(name) { vegetation_survives(server, pos) } else { below_survives(server, pos) }
}

/// The seagrass family: `SeagrassBlock` and `TallSeagrassBlock` (a `DoublePlantBlock`), both `VegetationBlock`s.
pub fn is_seagrass(name: &str) -> bool {
    matches!(name, "minecraft:seagrass" | "minecraft:tall_seagrass")
}

/// `SeagrassBlock.canSurvive` (`SeagrassBlock`): `mayPlaceOn` (a full-face
/// sturdy top that is not in `#minecraft:cannot_support_seagrass`) and
/// water at the plant's own cell — the tall seagrass rule below already
/// carried the fluid half; the single plant dropped it.
pub fn seagrass_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP)
        && !mc_data::tags::block_contains("minecraft:cannot_support_seagrass", below.block().0)
        && super::is_water_fluid(server, pos)
}
