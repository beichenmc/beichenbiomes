//! `FireBlock` port (normal + soul fire shared tick) + the vanilla
//! flammability table, owned by slice W2.
//!
//! Vanilla anchors:
//! - `FireBlock` — placement state,
//!   `canSurvive`, `tick` (re-schedule 30+rand(10), rain extinguish,
//!   age, burnout checks, 3×3×5 ignition volume), `getStateWithAge`,
//!   `checkBurnOut`, `bootStrap` flammability table.
//! - `BaseFireBlock` — `getState`
//!   (soul fire on soul base), `SHAPE`.
//! - `ServerLevel` —
//!   `canSpreadFireAround`: gamerule `fire_spread_radius_around_player`
//!   (-1 = always) else any non-spectator player within radius (Euclidean,
//!   block-corner origin, `<` comparison).
//!
//! Weather is unimplemented (always clear, `isRaining*` false) and the
//! overworld dimension attributes are fixed (`FAST_LAVA` false). `infiniburn` is the dimension's own tag
//! (`DimensionSpec::infiniburn_tag`: netherrack and magma, plus bedrock in the End). `INCREASED_FIRE_BURNOUT` is
//! read per fire position from the biome and dimension layers (`crate::environment`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_data::tags;

use crate::access::{LevelAccess, PlayerProbe};
use crate::update::flags;

// ---------------------------------------------------------------------------
// Flammability table (`FireBlock.bootStrap`) — (igniteOdds, burnOdds).
// Generated from the vanilla source; the full list is long but each entry
// is gameplay-observable (fire spread speed), so no truncation.
// ---------------------------------------------------------------------------

/// `(block name, ignite, burn)` — vanilla `FireBlock.bootStrap()`.
const FLAMMABLE: &[(&str, i32, i32)] = &[
    ("minecraft:oak_planks", 5, 20),
    ("minecraft:spruce_planks", 5, 20),
    ("minecraft:birch_planks", 5, 20),
    ("minecraft:jungle_planks", 5, 20),
    ("minecraft:acacia_planks", 5, 20),
    ("minecraft:cherry_planks", 5, 20),
    ("minecraft:dark_oak_planks", 5, 20),
    ("minecraft:pale_oak_planks", 5, 20),
    ("minecraft:poplar_planks", 5, 20),
    ("minecraft:mangrove_planks", 5, 20),
    ("minecraft:bamboo_planks", 5, 20),
    ("minecraft:bamboo_mosaic", 5, 20),
    ("minecraft:oak_slab", 5, 20),
    ("minecraft:spruce_slab", 5, 20),
    ("minecraft:birch_slab", 5, 20),
    ("minecraft:jungle_slab", 5, 20),
    ("minecraft:acacia_slab", 5, 20),
    ("minecraft:cherry_slab", 5, 20),
    ("minecraft:dark_oak_slab", 5, 20),
    ("minecraft:pale_oak_slab", 5, 20),
    ("minecraft:poplar_slab", 5, 20),
    ("minecraft:mangrove_slab", 5, 20),
    ("minecraft:bamboo_slab", 5, 20),
    ("minecraft:bamboo_mosaic_slab", 5, 20),
    ("minecraft:oak_fence_gate", 5, 20),
    ("minecraft:spruce_fence_gate", 5, 20),
    ("minecraft:birch_fence_gate", 5, 20),
    ("minecraft:jungle_fence_gate", 5, 20),
    ("minecraft:acacia_fence_gate", 5, 20),
    ("minecraft:cherry_fence_gate", 5, 20),
    ("minecraft:dark_oak_fence_gate", 5, 20),
    ("minecraft:pale_oak_fence_gate", 5, 20),
    ("minecraft:poplar_fence_gate", 5, 20),
    ("minecraft:mangrove_fence_gate", 5, 20),
    ("minecraft:bamboo_fence_gate", 5, 20),
    ("minecraft:oak_fence", 5, 20),
    ("minecraft:spruce_fence", 5, 20),
    ("minecraft:birch_fence", 5, 20),
    ("minecraft:jungle_fence", 5, 20),
    ("minecraft:acacia_fence", 5, 20),
    ("minecraft:cherry_fence", 5, 20),
    ("minecraft:dark_oak_fence", 5, 20),
    ("minecraft:pale_oak_fence", 5, 20),
    ("minecraft:poplar_fence", 5, 20),
    ("minecraft:mangrove_fence", 5, 20),
    ("minecraft:bamboo_fence", 5, 20),
    ("minecraft:oak_stairs", 5, 20),
    ("minecraft:birch_stairs", 5, 20),
    ("minecraft:spruce_stairs", 5, 20),
    ("minecraft:jungle_stairs", 5, 20),
    ("minecraft:acacia_stairs", 5, 20),
    ("minecraft:cherry_stairs", 5, 20),
    ("minecraft:dark_oak_stairs", 5, 20),
    ("minecraft:pale_oak_stairs", 5, 20),
    ("minecraft:poplar_stairs", 5, 20),
    ("minecraft:mangrove_stairs", 5, 20),
    ("minecraft:bamboo_stairs", 5, 20),
    ("minecraft:bamboo_mosaic_stairs", 5, 20),
    ("minecraft:oak_log", 5, 5),
    ("minecraft:spruce_log", 5, 5),
    ("minecraft:birch_log", 5, 5),
    ("minecraft:jungle_log", 5, 5),
    ("minecraft:acacia_log", 5, 5),
    ("minecraft:cherry_log", 5, 5),
    ("minecraft:pale_oak_log", 5, 5),
    ("minecraft:poplar_log", 5, 5),
    ("minecraft:dark_oak_log", 5, 5),
    ("minecraft:mangrove_log", 5, 5),
    ("minecraft:bamboo_block", 5, 5),
    ("minecraft:stripped_oak_log", 5, 5),
    ("minecraft:stripped_spruce_log", 5, 5),
    ("minecraft:stripped_birch_log", 5, 5),
    ("minecraft:stripped_jungle_log", 5, 5),
    ("minecraft:stripped_acacia_log", 5, 5),
    ("minecraft:stripped_cherry_log", 5, 5),
    ("minecraft:stripped_dark_oak_log", 5, 5),
    ("minecraft:stripped_pale_oak_log", 5, 5),
    ("minecraft:stripped_poplar_log", 5, 5),
    ("minecraft:stripped_mangrove_log", 5, 5),
    ("minecraft:stripped_bamboo_block", 5, 5),
    ("minecraft:stripped_oak_wood", 5, 5),
    ("minecraft:stripped_spruce_wood", 5, 5),
    ("minecraft:stripped_birch_wood", 5, 5),
    ("minecraft:stripped_jungle_wood", 5, 5),
    ("minecraft:stripped_acacia_wood", 5, 5),
    ("minecraft:stripped_cherry_wood", 5, 5),
    ("minecraft:stripped_dark_oak_wood", 5, 5),
    ("minecraft:stripped_pale_oak_wood", 5, 5),
    ("minecraft:stripped_poplar_wood", 5, 5),
    ("minecraft:stripped_mangrove_wood", 5, 5),
    ("minecraft:oak_wood", 5, 5),
    ("minecraft:spruce_wood", 5, 5),
    ("minecraft:birch_wood", 5, 5),
    ("minecraft:jungle_wood", 5, 5),
    ("minecraft:acacia_wood", 5, 5),
    ("minecraft:cherry_wood", 5, 5),
    ("minecraft:pale_oak_wood", 5, 5),
    ("minecraft:poplar_wood", 5, 5),
    ("minecraft:dark_oak_wood", 5, 5),
    ("minecraft:mangrove_wood", 5, 5),
    ("minecraft:mangrove_roots", 5, 20),
    ("minecraft:oak_leaves", 30, 60),
    ("minecraft:spruce_leaves", 30, 60),
    ("minecraft:birch_leaves", 30, 60),
    ("minecraft:jungle_leaves", 30, 60),
    ("minecraft:acacia_leaves", 30, 60),
    ("minecraft:cherry_leaves", 30, 60),
    ("minecraft:dark_oak_leaves", 30, 60),
    ("minecraft:pale_oak_leaves", 30, 60),
    ("minecraft:red_poplar_leaves", 30, 60),
    ("minecraft:orange_poplar_leaves", 30, 60),
    ("minecraft:yellow_poplar_leaves", 30, 60),
    ("minecraft:mangrove_leaves", 30, 60),
    ("minecraft:bookshelf", 30, 20),
    ("minecraft:tnt", 15, 100),
    ("minecraft:short_grass", 60, 100),
    ("minecraft:fern", 60, 100),
    ("minecraft:dead_bush", 60, 100),
    ("minecraft:short_dry_grass", 60, 100),
    ("minecraft:tall_dry_grass", 60, 100),
    ("minecraft:sunflower", 60, 100),
    ("minecraft:lilac", 60, 100),
    ("minecraft:rose_bush", 60, 100),
    ("minecraft:peony", 60, 100),
    ("minecraft:tall_grass", 60, 100),
    ("minecraft:large_fern", 60, 100),
    ("minecraft:dandelion", 60, 100),
    ("minecraft:golden_dandelion", 60, 100),
    ("minecraft:poppy", 60, 100),
    ("minecraft:open_eyeblossom", 60, 100),
    ("minecraft:closed_eyeblossom", 60, 100),
    ("minecraft:blue_orchid", 60, 100),
    ("minecraft:allium", 60, 100),
    ("minecraft:azure_bluet", 60, 100),
    ("minecraft:red_tulip", 60, 100),
    ("minecraft:orange_tulip", 60, 100),
    ("minecraft:white_tulip", 60, 100),
    ("minecraft:pink_tulip", 60, 100),
    ("minecraft:oxeye_daisy", 60, 100),
    ("minecraft:cornflower", 60, 100),
    ("minecraft:lily_of_the_valley", 60, 100),
    ("minecraft:torchflower", 60, 100),
    ("minecraft:pitcher_plant", 60, 100),
    ("minecraft:wither_rose", 60, 100),
    ("minecraft:pink_petals", 60, 100),
    ("minecraft:wildflowers", 60, 100),
    ("minecraft:leaf_litter", 60, 100),
    ("minecraft:cactus_flower", 60, 100),
    ("minecraft:white_wool", 30, 60),
    ("minecraft:orange_wool", 30, 60),
    ("minecraft:magenta_wool", 30, 60),
    ("minecraft:light_blue_wool", 30, 60),
    ("minecraft:yellow_wool", 30, 60),
    ("minecraft:lime_wool", 30, 60),
    ("minecraft:pink_wool", 30, 60),
    ("minecraft:gray_wool", 30, 60),
    ("minecraft:light_gray_wool", 30, 60),
    ("minecraft:cyan_wool", 30, 60),
    ("minecraft:purple_wool", 30, 60),
    ("minecraft:blue_wool", 30, 60),
    ("minecraft:brown_wool", 30, 60),
    ("minecraft:green_wool", 30, 60),
    ("minecraft:red_wool", 30, 60),
    ("minecraft:black_wool", 30, 60),
    // `Blocks.WOOL_STAIRS.forEach` / `Blocks.WOOL_SLAB.forEach` (FireBlock) and `STRAW_BED` (FireBlock bootstrap).
    ("minecraft:white_wool_stairs", 30, 60),
    ("minecraft:orange_wool_stairs", 30, 60),
    ("minecraft:magenta_wool_stairs", 30, 60),
    ("minecraft:light_blue_wool_stairs", 30, 60),
    ("minecraft:yellow_wool_stairs", 30, 60),
    ("minecraft:lime_wool_stairs", 30, 60),
    ("minecraft:pink_wool_stairs", 30, 60),
    ("minecraft:gray_wool_stairs", 30, 60),
    ("minecraft:light_gray_wool_stairs", 30, 60),
    ("minecraft:cyan_wool_stairs", 30, 60),
    ("minecraft:purple_wool_stairs", 30, 60),
    ("minecraft:blue_wool_stairs", 30, 60),
    ("minecraft:brown_wool_stairs", 30, 60),
    ("minecraft:green_wool_stairs", 30, 60),
    ("minecraft:red_wool_stairs", 30, 60),
    ("minecraft:black_wool_stairs", 30, 60),
    ("minecraft:white_wool_slab", 30, 60),
    ("minecraft:orange_wool_slab", 30, 60),
    ("minecraft:magenta_wool_slab", 30, 60),
    ("minecraft:light_blue_wool_slab", 30, 60),
    ("minecraft:yellow_wool_slab", 30, 60),
    ("minecraft:lime_wool_slab", 30, 60),
    ("minecraft:pink_wool_slab", 30, 60),
    ("minecraft:gray_wool_slab", 30, 60),
    ("minecraft:light_gray_wool_slab", 30, 60),
    ("minecraft:cyan_wool_slab", 30, 60),
    ("minecraft:purple_wool_slab", 30, 60),
    ("minecraft:blue_wool_slab", 30, 60),
    ("minecraft:brown_wool_slab", 30, 60),
    ("minecraft:green_wool_slab", 30, 60),
    ("minecraft:red_wool_slab", 30, 60),
    ("minecraft:black_wool_slab", 30, 60),
    ("minecraft:straw_bed", 30, 60),
    ("minecraft:vine", 15, 100),
    ("minecraft:coal_block", 5, 5),
    ("minecraft:hay_block", 60, 20),
    ("minecraft:target", 15, 20),
    ("minecraft:white_carpet", 60, 20),
    ("minecraft:orange_carpet", 60, 20),
    ("minecraft:magenta_carpet", 60, 20),
    ("minecraft:light_blue_carpet", 60, 20),
    ("minecraft:yellow_carpet", 60, 20),
    ("minecraft:lime_carpet", 60, 20),
    ("minecraft:pink_carpet", 60, 20),
    ("minecraft:gray_carpet", 60, 20),
    ("minecraft:light_gray_carpet", 60, 20),
    ("minecraft:cyan_carpet", 60, 20),
    ("minecraft:purple_carpet", 60, 20),
    ("minecraft:blue_carpet", 60, 20),
    ("minecraft:brown_carpet", 60, 20),
    ("minecraft:green_carpet", 60, 20),
    ("minecraft:red_carpet", 60, 20),
    ("minecraft:black_carpet", 60, 20),
    ("minecraft:pale_moss_block", 5, 100),
    ("minecraft:pale_moss_carpet", 5, 100),
    ("minecraft:pale_hanging_moss", 5, 100),
    ("minecraft:dried_kelp_block", 30, 60),
    ("minecraft:bamboo", 60, 60),
    ("minecraft:scaffolding", 60, 60),
    ("minecraft:lectern", 30, 20),
    ("minecraft:composter", 5, 20),
    ("minecraft:sweet_berry_bush", 60, 100),
    ("minecraft:beehive", 5, 20),
    ("minecraft:bee_nest", 30, 20),
    ("minecraft:azalea_leaves", 30, 60),
    ("minecraft:flowering_azalea_leaves", 30, 60),
    ("minecraft:cave_vines", 15, 60),
    ("minecraft:cave_vines_plant", 15, 60),
    ("minecraft:spore_blossom", 60, 100),
    ("minecraft:azalea", 30, 60),
    ("minecraft:flowering_azalea", 30, 60),
    ("minecraft:big_dripleaf", 60, 100),
    ("minecraft:big_dripleaf_stem", 60, 100),
    ("minecraft:small_dripleaf", 60, 100),
    ("minecraft:hanging_roots", 30, 60),
    ("minecraft:glow_lichen", 15, 100),
    ("minecraft:firefly_bush", 60, 100),
    ("minecraft:bush", 60, 100),
    ("minecraft:red_shrub", 60, 100),
    ("minecraft:acacia_shelf", 30, 20),
    ("minecraft:bamboo_shelf", 30, 20),
    ("minecraft:birch_shelf", 30, 20),
    ("minecraft:cherry_shelf", 30, 20),
    ("minecraft:dark_oak_shelf", 30, 20),
    ("minecraft:jungle_shelf", 30, 20),
    ("minecraft:mangrove_shelf", 30, 20),
    ("minecraft:oak_shelf", 30, 20),
    ("minecraft:pale_oak_shelf", 30, 20),
    ("minecraft:poplar_shelf", 30, 20),
    ("minecraft:spruce_shelf", 30, 20),
];

/// Static O(1) flammability LUT indexed by `BlockState.0`, pre-zeroed for
/// `waterlogged=true` states (`FireBlock.getBurnOdds`/`getIgniteOdds`).
fn flammability_lut() -> &'static [(u8, u8)] {
    static LUT: std::sync::OnceLock<Box<[(u8, u8)]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut by_name: rustc_hash::FxHashMap<&'static str, (u8, u8)> =
            rustc_hash::FxHashMap::with_capacity_and_hasher(FLAMMABLE.len(), Default::default());
        for &(name, ignite, burn) in FLAMMABLE {
            by_name.entry(name).or_insert((ignite as u8, burn as u8));
        }
        let n = mc_data::block::state_count();
        let mut lut = vec![(0u8, 0u8); n];
        for id in 0..n {
            let st = BlockState(id as u16);
            if let Some(&pair) = by_name.get(st.block().name())
                && st.property("waterlogged") != Some("true")
            {
                lut[id] = pair;
            }
        }
        lut.into_boxed_slice()
    })
}

/// `(ignite, burn)` for a block state — 0 when waterlogged (vanilla
/// `getBurnOdds`/`getIgniteOdds` check `WATERLOGGED` first).
#[inline]
pub fn flammability(state: BlockState) -> (i32, i32) {
    flammability_lut()
        .get(state.0 as usize)
        .map_or((0, 0), |&(ig, br)| (ig as i32, br as i32))
}

#[inline]
fn ignite_odds(state: BlockState) -> i32 {
    flammability(state).0
}

#[inline]
fn burn_odds(state: BlockState) -> i32 {
    flammability(state).1
}

/// Fire faces and survival depend on ignite odds, not whether a neighbor is itself burning.
#[inline]
fn can_burn(state: BlockState) -> bool {
    ignite_odds(state) > 0
}

// `Direction.values()` ordinals (down=0 up=1 north=2 south=3 west=4 east=5).
const DOWN: u8 = 0;
const UP: u8 = 1;

#[inline]
fn step(pos: BlockPos, face: u8) -> BlockPos {
    match face {
        0 => BlockPos::new(pos.x, pos.y - 1, pos.z),
        1 => BlockPos::new(pos.x, pos.y + 1, pos.z),
        2 => BlockPos::new(pos.x, pos.y, pos.z - 1),
        3 => BlockPos::new(pos.x, pos.y, pos.z + 1),
        4 => BlockPos::new(pos.x - 1, pos.y, pos.z),
        _ => BlockPos::new(pos.x + 1, pos.y, pos.z),
    }
}

fn age_of(state: BlockState) -> i32 {
    state
        .property("age")
        .and_then(|a| a.parse::<i32>().ok())
        .unwrap_or(0)
}

fn with_age(state: BlockState, age: i32) -> BlockState {
    state
        .with_property("age", &age.clamp(0, 15).to_string())
        .unwrap_or(state)
}

/// `difficulty` gamerule/config → `Difficulty.getId` (0 peaceful .. 3 hard).
/// Fire spread odds use it (`(ignite + 40 + difficulty*7) / (age+30)`).
pub(crate) fn difficulty_id(server: &impl LevelAccess) -> i32 {
    match server.difficulty() {
        "peaceful" => 0,
        "normal" => 2,
        "hard" => 3,
        _ => 1, // easy (default) and unknown
    }
}

/// `ServerLevel.canSpreadFireAround` — gamerule
/// `fire_spread_radius_around_player` (-1 = always true), else any
/// non-spectator player within radius (Euclidean distance from the block
/// corner, strict `<`; ChunkMap).
pub fn can_spread_fire_around(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let radius = server.gamerule_int(crate::gamerules::rules::FIRE_SPREAD_RADIUS_AROUND_PLAYER);
    if radius < 0 {
        return true;
    }
    let r = radius as f64;
    server.any_player(&mut |p: &PlayerProbe| {
        if p.spectator {
            return false;
        }
        let dx = p.pos.x - pos.x as f64;
        let dy = p.pos.y - pos.y as f64;
        let dz = p.pos.z - pos.z as f64;
        (dx * dx + dy * dy + dz * dz).sqrt() < r
    })
}

/// Fire spread and placement suppress faces over sturdy or burnable support.
pub fn state_for_position(server: &impl crate::access::ShapeContext, pos: BlockPos) -> BlockState {
    let below = step(pos, DOWN);
    let support = server.get_block(below);
    if tags::block_contains("soul_fire_base_blocks", support.block().0) {
        return mc_data::block::Block::from_name("minecraft:soul_fire")
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR);
    }
    let Some(fire) = mc_data::block::Block::from_name("minecraft:fire") else {
        return BlockState::AIR;
    };
    let mut state = fire.default_state();
    if !crate::blocks::sturdy(server, below, UP) && !can_burn(support) {
        const FACES: [(u8, &str); 5] = [(2, "north"), (3, "south"), (4, "west"), (5, "east"), (UP, "up")];
        for (face, prop) in FACES {
            if can_burn(server.get_block(step(pos, face))) {
                state = state.with_property(prop, "true").unwrap_or(state);
            }
        }
    }
    state
}

/// `FireBlock.canSurvive` (`FireBlock`): sturdy-up below OR a burnable neighbour. Soul fire survives on
/// its soul base alone (`SoulFireBlock.canSurvive`, `SoulFireBlock`).
pub fn can_survive(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let below = step(pos, DOWN);
    if state.block().name() == "minecraft:soul_fire" {
        return tags::block_contains("soul_fire_base_blocks", server.get_block(below).block().0);
    }
    if crate::blocks::sturdy(server, below, UP) {
        return true;
    }
    is_valid_fire_location(server, pos)
}

/// `FireBlock.isValidFireLocation` — any of the 6 neighbors burnable.
fn is_valid_fire_location(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    const ALL: [u8; 6] = [DOWN, UP, 2, 3, 4, 5];
    ALL.iter()
        .any(|&f| can_burn(server.get_block(step(pos, f))))
}

/// `getStateWithAge` — re-resolve soul-vs-normal then set age.
fn state_with_age(server: &impl crate::access::ShapeContext, pos: BlockPos, age: i32) -> BlockState {
    let st = state_for_position(server, pos);
    if st.block().name() == "minecraft:fire" {
        with_age(st, age)
    } else {
        st
    }
}

fn fire_tick_delay(rng: &mut mc_random::LegacyRandomSource) -> i32 {
    30 + rng.next_int_bound(10)
}

// ---------------------------------------------------------------------------
// Hooks called from `behavior::` dispatch (W3)
// ---------------------------------------------------------------------------

/// `FireBlock.onPlace` — schedule the first fire tick.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if state.block().name() != "minecraft:fire" {
        return;
    }
    let mut rng = server.world_ticks().random;
    let delay = fire_tick_delay(&mut rng);
    server.world_ticks_mut().random = rng;
    if let Some(fire) = mc_data::block::Block::from_name("minecraft:fire") {
        server.schedule_block_tick(pos, fire, delay, 0);
    }
}

/// `FireBlock.updateShape` — die when unsupported, else refresh faces/age.
pub fn update_shape(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if state.block().name() != "minecraft:fire" {
        return state;
    }
    if can_survive(server, state, pos) {
        state_with_age(server, pos, age_of(state))
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `FireBlock.tick` (normal fire) + soul-fire variant
// ---------------------------------------------------------------------------

/// `FireBlock.tick` — full vanilla body (weather branches compiled out:
/// `isRaining`/`isRainingAt` are always false until weather lands; the
/// `!level.isRaining()` ignition guard is therefore always taken, the rain
/// extinguish roll never fires).
/// `Level.isRaining()` for this level — the flat mirror the server keeps in
/// sync with `WeatherData` each tick.
fn raining(server: &dyn LevelAccess) -> bool {
    server.world().weather.raining
}

/// `Level.isRainingAt` at `pos`: `weather::is_raining_at` with this level's raining flag and sea level.
fn raining_at(server: &dyn LevelAccess, pos: BlockPos) -> bool {
    crate::weather::is_raining_at(server, raining(server), pos, server.dimension_spec().sea_level)
}

/// `FireBlock.isNearRain` (`FireBlock`): `isRainingAt` at the position and its four horizontal neighbours.
fn is_near_rain(server: &dyn LevelAccess, pos: BlockPos) -> bool {
    raining_at(server, pos)
        || raining_at(server, BlockPos::new(pos.x - 1, pos.y, pos.z))
        || raining_at(server, BlockPos::new(pos.x + 1, pos.y, pos.z))
        || raining_at(server, BlockPos::new(pos.x, pos.y, pos.z - 1))
        || raining_at(server, BlockPos::new(pos.x, pos.y, pos.z + 1))
}

#[inline(always)]
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    tick_dyn(server, pos, state)
}

/// Non-generic core of [`tick`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn tick_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let server = &mut server;
    // `level.scheduleTick(pos, this, getFireTickDelay(level.getRandom()))` (FireBlock).
    let mut rng = server.world_ticks().random;
    let delay = fire_tick_delay(&mut rng);
    server.world_ticks_mut().random = rng;
    let Some(fire_block) = mc_data::block::Block::from_name("minecraft:fire") else {
        return;
    };
    server.schedule_block_tick(pos, fire_block, delay, 0);

    if !can_spread_fire_around(server, pos) {
        return;
    }

    // `if (!state.canSurvive(level, pos)) level.removeBlock(pos, false);` (FireBlock) has no return: the
    // tick goes on with the old state. The age roll and the `setBlock(.., 260)` below can put the fire back on the
    // cell it just left, and the `!isValidFireLocation` branch then removes it again.
    if !can_survive(server, state, pos) {
        server.set_block(pos, BlockState::AIR, flags::UPDATE_ALL);
    }

    let below = step(pos, DOWN);
    // `belowState.is(level.dimensionType().infiniburn())` (FireBlock): the dimension's own tag.
    let infini_burn = tags::block_contains(server.dimension_spec().infiniburn_tag, server.get_block(below).block().0);
    let age = age_of(state);

    // `!infiniBurn && level.isRaining() && isNearRain(level, pos) && random.nextFloat() < 0.2F + age * 0.03F`
    // (FireBlock) extinguishes. The roll is consumed only when the three guards hold.
    if !infini_burn && raining(*server) && is_near_rain(*server, pos) {
        let mut rng = server.world_ticks().random;
        let roll = rng.next_float();
        server.world_ticks_mut().random = rng;
        if roll < 0.2 + age as f32 * 0.03 {
            server.set_block(pos, BlockState::AIR, flags::UPDATE_ALL);
            return;
        }
    }

    // Age advance: `min(15, age + nextInt(3) / 2)` (FireBlock), written with flags 260 when it changes.
    let mut rng = server.world_ticks().random;
    let age_bump = rng.next_int_bound(3) / 2;
    server.world_ticks_mut().random = rng;
    let new_age = (age + age_bump).min(15);
    let mut state = state;
    if age != new_age {
        state = with_age(state, new_age);
        server.set_block(
            pos,
            state,
            flags::UPDATE_INVISIBLE | flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS,
        );
    }

    if !infini_burn {
        if !is_valid_fire_location(server, pos) {
            // `!level.getBlockState(below).isFaceSturdy(...) || age > 3` (FireBlock).
            if !crate::blocks::sturdy(server, below, UP) || age > 3 {
                server.set_block(pos, BlockState::AIR, flags::UPDATE_ALL);
            }
            return;
        }
        // `age == 15 && random.nextInt(4) == 0 && !canBurn(below)` (FireBlock).
        if age == 15 {
            let mut rng = server.world_ticks().random;
            let roll = rng.next_int_bound(4);
            server.world_ticks_mut().random = rng;
            if roll == 0 && !can_burn(server.get_block(below)) {
                server.set_block(pos, BlockState::AIR, flags::UPDATE_ALL);
                return;
            }
        }
    }

    // Burnout of the six neighbours (FireBlock), in vanilla's order.
    let increased = increased_burnout_at(server, pos);
    let chances = burnout_chances(increased);
    check_burn_out(server, pos, step(pos, 5), chances[0], age); // east
    check_burn_out(server, pos, step(pos, 4), chances[1], age); // west
    check_burn_out(server, pos, step(pos, 0), chances[2], age); // below
    check_burn_out(server, pos, step(pos, 1), chances[3], age); // above
    check_burn_out(server, pos, step(pos, 2), chances[4], age); // north
    check_burn_out(server, pos, step(pos, 3), chances[5], age); // south

    // Ignition volume (FireBlock): dx, dz in -1..=1, dy in -1..=4 (origin skipped), rate 100 (+100 per
    // level above y+1), odds `(ignite + 40 + difficulty*7) / (age+30)`, halved where burnout is increased. The
    // `yy = -1` row lets placed fire ignite the flammable support under or beside it.
    let difficulty = difficulty_id(server);
    let raining_now = raining(*server);
    for dx in -1..=1 {
        for dz in -1..=1 {
            for dy in -1..=4 {
                if dx == 0 && dy == 0 && dz == 0 {
                    continue;
                }
                let mut rate = 100;
                if dy > 1 {
                    rate += (dy - 1) * 100;
                }
                let tp = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                let odds_here = ignite_odds_at(server, tp);
                if odds_here <= 0 {
                    continue;
                }
                let mut odds = (odds_here + 40 + difficulty * 7) / (age + 30);
                if increased {
                    odds /= 2;
                }
                if odds <= 0 {
                    continue;
                }
                let mut rng = server.world_ticks().random;
                let roll = rng.next_int_bound(rate);
                server.world_ticks_mut().random = rng;
                // `roll <= odds && (!level.isRaining() || !isNearRain(level, testPos))` (FireBlock).
                if roll <= odds && (!raining_now || !is_near_rain(*server, tp)) {
                    let mut rng = server.world_ticks().random;
                    let bump = rng.next_int_bound(5) / 4;
                    server.world_ticks_mut().random = rng;
                    let spread_age = (age + bump).min(15);
                    if server.block_spread_allowed(pos, tp, "minecraft:fire") {
                        server.set_block(tp, state_with_age(server, tp, spread_age), flags::UPDATE_ALL);
                    }
                }
            }
        }
    }
}

/// `SoulFireBlock` has no `tick` override — but soul fire placed in the
/// world still needs re-scheduling to behave (vanilla `BlockBehaviour.tick`
/// is empty, so soul fire NEVER ticks in vanilla and burns forever where
/// `canSurvive` holds). Match that: soul fire only re-validates support via
/// shape updates (`update_shape` port below); no scheduled ticks.
pub fn tick_soul(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let _ = (server, pos, state);
    // Intentional no-op — vanilla soul fire never schedules a tick
    // (`SoulFireBlock` overrides `updateShape`/`canSurvive` only).
}

/// `SoulFireBlock.updateShape` — survive only on soul base.
pub fn update_shape_soul(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if tags::block_contains(
        "soul_fire_base_blocks",
        server.get_block(step(pos, DOWN)).block().0,
    ) {
        mc_data::block::Block::from_name("minecraft:soul_fire")
            .map(|b| b.default_state())
            .unwrap_or(BlockState::AIR)
    } else {
        let _ = state;
        BlockState::AIR
    }
}

/// `getIgniteOdds(level, pos)` — 0 unless empty; max over 6 neighbors.
fn ignite_odds_at(server: &impl LevelAccess, pos: BlockPos) -> i32 {
    if !server.get_block(pos).is_air() {
        return 0;
    }
    const ALL: [u8; 6] = [DOWN, UP, 2, 3, 4, 5];
    let mut odds = 0;
    for f in ALL {
        odds = odds.max(ignite_odds(server.get_block(step(pos, f))));
    }
    odds
}

/// `INCREASED_FIRE_BURNOUT` at the fire's position (`FireBlock`): the biome's override
/// or else the dimension's value. The jungle and the swamp set it (`biome_attributes.json`).
pub fn increased_burnout_at(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let biome = server.world().biome_at(pos).and_then(mc_world::biome_name).unwrap_or("minecraft:plains");
    let dimension = server.dimension_name();
    crate::environment::positional_bool(&dimension, biome, "increased_fire_burnout", false)
}

/// The burnout chances of the six neighbours in `tick`'s order: east, west, below, above, north,
/// south (`FireBlock`). Each is 50 lower where the attribute is set.
pub fn burnout_chances(increased: bool) -> [i32; 6] {
    let extra = if increased { -50 } else { 0 };
    [300 + extra, 300 + extra, 250 + extra, 250 + extra, 300 + extra, 300 + extra]
}

/// `FireBlock.checkBurnOut` (`FireBlock`): `nextInt(chance) < burnOdds` → the neighbour ignites in place
/// (a young fire, outside the rain) or is removed. A TNT block is primed after either (`TntBlock.prime`,
/// `FireBlock`).
fn check_burn_out(server: &mut impl LevelAccess, source: BlockPos, pos: BlockPos, chance: i32, age: i32) {
    let old = server.get_block(pos);
    let odds = burn_odds(old);
    let mut rng = server.world_ticks().random;
    let roll = rng.next_int_bound(chance);
    server.world_ticks_mut().random = rng;
    if roll >= odds {
        return;
    }
    if !server.block_spread_allowed(source, pos, "minecraft:fire") {
        return;
    }
    // `random.nextInt(age + 10) < 5 && !level.isRainingAt(pos)`: the draw is always taken, the rain check only reads.
    let mut rng = server.world_ticks().random;
    let young = rng.next_int_bound(age + 10);
    if young < 5 && !raining_at(server, pos) {
        // `Math.min(age + random.nextInt(5) / 4, 15)` (FireBlock).
        let bump = rng.next_int_bound(5) / 4;
        server.world_ticks_mut().random = rng;
        let new_age = (age + bump).min(15);
        server.set_block(pos, state_with_age(server, pos, new_age), flags::UPDATE_ALL);
    } else {
        server.world_ticks_mut().random = rng;
        server.set_block(pos, BlockState::AIR, flags::UPDATE_ALL);
    }
    if old.block().name() == "minecraft:tnt" {
        crate::blocks::misc::prime_tnt(server, pos, None);
    }
}
