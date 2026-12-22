//! Block classification + shared read helpers for per-block behavior.
//!
//! Vanilla anchors: the concrete `Block` subclasses under
//! `vanilla-reference`. Blocks are identified
//! by property shape first (robust to reskins), then by name/tag lists.

pub mod dir;
pub mod redstone;
pub mod redstone_wire;
pub mod redstone_wire_power;
pub mod dried_ghast;
pub mod copper_golem_statue;
pub mod bell;
pub mod shelf_mushroom;
pub mod hanging_moss;
pub mod dripstone;
pub mod attach;
pub mod connect;
mod comparator;
pub mod observer;
pub mod torch;
pub mod lamp;
pub mod diode;
pub mod falling;
pub mod grow;
pub mod leaves;
pub mod misc;
pub mod piston;
pub mod piston_resolver;
pub mod analog;
pub mod tripwire;
pub mod place;
pub mod rails;
pub mod frogspawn;
pub mod sniffer_egg;
pub mod step_on;
pub mod turtle_egg;

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

/// Companion behaviors keyed off the minimum hook POV (which class would
/// provide the override in vanilla).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Nothing overrides the default identity hooks.
    Plain,
    /// Liquid blocks — handled by `world::fluid::*`
    /// (`LiquidBlock` overrides `onPlace`/`updateShape`; `tick` runs the
    /// bubble-column branch).
    Liquid,
    /// Fire — handled by `world::fire::*` (`FireBlock.updateShape` age
    /// bookkeeping, `tick` spread; `BaseFireBlock.canSurvive`).
    Fire,
    /// `nether_portal` — `NetherPortalBlock.updateShape` (die when the
    /// frame is broken) plus the entity-inside portal tick (D3, server side).
    NetherPortal,
    /// Gravity blocks: sand/red sand/gravel/anvil/concrete powder
    /// (`FallingBlock`: schedule delay-2 on place/shape-change, fall into a
    /// `FallingBlockEntity` on tick).
    Falling,
    /// `ConcretePowderBlock` (`ConcretePowderBlock`): a
    /// `FallingBlock` that also hardens into concrete whenever a liquid
    /// touches it (`shouldSolidify` = `canSolidify(replaced)` or
    /// `touchesLiquid`), checked on placement, on `neighborChanged` and on
    /// landing.
    ConcretePowder,
    /// `BrushableBlock` (`BrushableBlock`): suspicious sand/gravel.
    /// Schedules delay-2 on place and shape change like `FallingBlock`, has no
    /// `neighborChanged`, and its tick runs `checkReset` on the block entity
    /// before the fall (`BrushableBlock`, `brushable.rs`).
    Brushable,
    /// `SpeleothemBlock` (`SpeleothemBlock`) — pointed dripstone and
    /// sulfur spike: `vertical_direction`/`thickness`/`waterlogged` placement
    /// and shape recompute, the support-loss schedule, the scheduled
    /// pop/vein fall and the growth `randomTick` (`dripstone.rs`).
    Speleothem,
    /// `RotatedPillarBlock`-style `axis` placement (logs, stems, chains).
    Axis,
    /// `AbstractFurnaceBlock`/`ChestBlock` pattern: horizontal facing
    /// opposite the placer (furnaces, smokers, blast furnaces, chests,
    /// ender chests, lecterns, shulker boxes, buried treasure...).
    FacingOpposite,
    /// `DispenserBlock`/`ObserverBlock`/`BarrelBlock` pattern: facing =
    /// nearest looking dir opposite (dispensers, droppers, observers,
    /// barrels, pistons, hoppers...).
    FacingNearestOpposite,
    /// Horizontal `facing` = player direction (beds, stairs, doors,
    /// trapdoors' `getHorizontalDirection` variants, anvils are +90°).
    FacingPlayer,
    /// `StairBlock`: `facing/half/shape` + corner shapes via neighbors.
    Stair,
    /// `SlabBlock`: `bottom/top/double` + same-item merge.
    Slab,
    /// `FenceBlock`: 4 boolean arms via `connectsTo`.
    Fence,
    /// `WallBlock`: low/tall/none sides + posts via above-shape tests.
    Wall,
    /// `IronBarsBlock`-shaped glass panes/grates.
    Bars,
    /// `FenceGateBlock`: `in_wall` from adjacent walls.
    FenceGate,
    /// `DoorBlock`: two halves, hinge, redstone toggle.
    Door,
    /// `TrapDoorBlock`.
    Trapdoor,
    /// `FaceAttachedHorizontalDirectionalBlock`: buttons, levers,
    /// grindstones (`face` + `facing`).
    FaceAttached,
    /// Torches (`BaseTorchBlock.canSupportCenter` below) + wall torches
    /// (`WallTorchBlock`: nearest-looking horizontal face with support).
    Torch,
    /// `LadderBlock`: horizontal loop + plain `isFaceSturdy` attach.
    Ladder,
    /// `SnowLayerBlock`: layers 1..8 stacking.
    Snow,
    /// `LeavesBlock`: distance/persistent/decay + scheduled retick.
    Leaf,
    /// `TntBlock`: redstone/flint priming → PrimedTnt spawn request.
    Tnt,
    /// `DirtPathBlock`/`FarmBlock`/`SpreadingSnowyBlock` family: grass,
    /// mycelium, podzol, dirt, paths, farmland (above-block support +
    /// moisture/tick-to-dirt).
    Soil,
    /// `RailBlock`/`BaseRailBlock` (shape from neighbors + rigid support).
    Rail,
    /// `CobwebBlock`-adjacent plain + cobweb family.
    Cobweb,
    /// Generic "needs sturdy block below" plants/props (flowers, mushrooms,
    /// saplings, sugar cane, cactus, candles, carpets, rails-lite...).
    BelowSturdy,
    /// `RedstoneWireBlock` (`block/RedstoneWireBlock`): connection shape and power.
    RedstoneWire,
    /// Lantern/bell style: hangs from above (`hanging`) or sits below.
    HangOrSit,
    /// `HangingRootsBlock`/`SporeBlossomBlock`: a ceiling attachment with no
    /// state property — `canSurvive` is `Block.canSupportCenter(above, DOWN)`
    /// (`HangingRootsBlock`, `SporeBlossomBlock`, the
    /// latter also refusing water) and `updateShape(Direction.UP)` pops to air.
    CeilingAttached,
    /// `ScaffoldingBlock`: distance/bottom tick logic (falls at distance 7).
    Scaffold,
    /// Rods (`RodBlock`-family): `facing` = clicked face, flip when placing
    /// onto an opposing rod.
    Rod,
    /// Amethyst-cluster style: `facing` = clicked face + sturdy support on
    /// the attached side.
    Cluster,
    /// 16-step `rotation` placement (signs, banners, skulls).
    Rot16,
}

pub use Kind::*;
use crate::access::LevelAccess;

/// Behavior names that place with horizontal facing = player direction
/// rather than its opposite (`getHorizontalDirection()` without
/// `.getOpposite()`): bells, campfires, beds, stairs, doors, anvils (+90°).
const FACING_PLAYER_NAMES: &[&str] = &[
    "minecraft:campfire",
    "minecraft:soul_campfire",
    "minecraft:bell",
    "minecraft:decorated_pot",
    "minecraft:small_dripleaf",
    "minecraft:big_dripleaf",
    "minecraft:big_dripleaf_stem",
    "minecraft:crafter",
    "minecraft:trial_spawner",
    "minecraft:creaking_heart",
];

/// Horizontal-clockwise facing (anvil family).
const FACING_CW_NAMES: &[&str] = &[
    "minecraft:anvil",
    "minecraft:chipped_anvil",
    "minecraft:damaged_anvil",
];

/// `getNearestLookingDirection().getOpposite()` — dispenser/dropper/
/// observer/piston/barrel/hopper/command blocks, tripwire hooks, cocoa.
const FACING_NEAREST_NAMES: &[&str] = &[
    "minecraft:dispenser",
    "minecraft:dropper",
    "minecraft:observer",
    "minecraft:piston",
    "minecraft:sticky_piston",
    "minecraft:barrel",
    "minecraft:hopper",
    "minecraft:command_block",
    "minecraft:chain_command_block",
    "minecraft:repeating_command_block",
    "minecraft:crafter",
    "minecraft:tripwire_hook",
    "minecraft:cocoa",
    "minecraft:piston_head",
];

/// Gravity block names (`FallingBlock` subclasses + pointed dripstone).
const FALLING_NAMES: &[&str] = &[
    "minecraft:sand",
    "minecraft:red_sand",
    "minecraft:gravel",
    "minecraft:white_concrete_powder",
    "minecraft:orange_concrete_powder",
    "minecraft:magenta_concrete_powder",
    "minecraft:light_blue_concrete_powder",
    "minecraft:yellow_concrete_powder",
    "minecraft:lime_concrete_powder",
    "minecraft:pink_concrete_powder",
    "minecraft:gray_concrete_powder",
    "minecraft:light_gray_concrete_powder",
    "minecraft:cyan_concrete_powder",
    "minecraft:purple_concrete_powder",
    "minecraft:blue_concrete_powder",
    "minecraft:brown_concrete_powder",
    "minecraft:green_concrete_powder",
    "minecraft:red_concrete_powder",
    "minecraft:black_concrete_powder",
    "minecraft:anvil",
    "minecraft:chipped_anvil",
    "minecraft:damaged_anvil",
    "minecraft:dragon_egg",
];

/// Blocks where `facing` = clicked face.
const ROD_FACING_NAMES: &[&str] = &[
    "minecraft:end_rod",
    "minecraft:lightning_rod",
    "minecraft:chorus_flower",
];

const CLUSTER_NAMES: &[&str] = &[
    "minecraft:small_amethyst_bud",
    "minecraft:medium_amethyst_bud",
    "minecraft:large_amethyst_bud",
    "minecraft:amethyst_cluster",
    // `IceCrystalBlock` (26.4): the same facing/support cluster shape
    // as the amethyst buds (its non-solid physics row is data-driven).
    "minecraft:ice_crystal",
];

/// Lantern/bell hang-or-sit names.
const HANG_SIT_NAMES: &[&str] = &["minecraft:lantern", "minecraft:soul_lantern", "minecraft:bell"];
/// Sturdy-below plant/prop families (BushBlock-ish `mayPlaceOn || sturdy`).
/// Soil rules (sand for cactus, etc.) are approximated: any full-top face
/// support keeps them alive, mirroring survival-mode play in flat arenas.
const BELOW_STURDY_NAMES: &[&str] = &[
    "minecraft:poppy",
    "minecraft:dandelion",
    "minecraft:oxeye_daisy",
    "minecraft:cornflower",
    "minecraft:lily_of_the_valley",
    "minecraft:azure_bluet",
    "minecraft:tulip",
    "minecraft:allium",
    "minecraft:orchid",
    "minecraft:sunflower",
    "minecraft:lilac",
    "minecraft:rose_bush",
    "minecraft:peony",
    "minecraft:torchflower",
    "minecraft:pitcher_plant",
    "minecraft:tall_grass",
    "minecraft:large_fern",
    "minecraft:grass",
    "minecraft:fern",
    "minecraft:dead_bush",
    "minecraft:seagrass",
    "minecraft:tall_seagrass",
    "minecraft:kelp",
    "minecraft:kelp_plant",
    "minecraft:bamboo_sapling",
    "minecraft:sugar_cane",
    "minecraft:cactus",
    "minecraft:brown_mushroom",
    "minecraft:red_mushroom",
    "minecraft:crimson_fungus",
    "minecraft:warped_fungus",
    "minecraft:crimson_roots",
    "minecraft:warped_roots",
    "minecraft:nether_sprouts",
    "minecraft:sweet_berry_bush",
    "minecraft:glow_berries",
    "minecraft:cave_vines",
    "minecraft:cave_vines_plant",
    "minecraft:twisting_vines",
    "minecraft:twisting_vines_plant",
    "minecraft:weeping_vines",
    "minecraft:weeping_vines_plant",
    "minecraft:sea_pickle",
    "minecraft:moss_carpet",
    "minecraft:pale_moss_carpet",
    "minecraft:snow",
    "minecraft:candle",
    "minecraft:white_candle",
    "minecraft:orange_candle",
    "minecraft:magenta_candle",
    "minecraft:light_blue_candle",
    "minecraft:yellow_candle",
    "minecraft:lime_candle",
    "minecraft:pink_candle",
    "minecraft:gray_candle",
    "minecraft:light_gray_candle",
    "minecraft:cyan_candle",
    "minecraft:purple_candle",
    "minecraft:blue_candle",
    "minecraft:brown_candle",
    "minecraft:green_candle",
    "minecraft:red_candle",
    "minecraft:black_candle",
    "minecraft:cake",
    "minecraft:comparator",
    "minecraft:repeater",
    // Torches are NOT `BelowSturdy`: every one of them is a `BaseTorchBlock`
    // (`TorchBlock`, `RedstoneTorchBlock` and their `*_wall_torch` twins), whose
    // `canSurvive` is `Block.canSupportCenter` = `SupportType.CENTER`
    // (`BaseTorchBlock`, `RedstoneWallTorchBlock`). They
    // route to `Kind::Torch` through the `_torch` suffix below
    // (`attach::torch_shape`), which reads that CENTER rule.
    // (rails moved to Kind::Rail — `RailState` owns their survival)
    // (pressure plates and carpets classify by tag: `misc::is_pressure_plate`,
    // `misc::is_carpet`)
    "minecraft:vine",
    "minecraft:lily_pad",
    "minecraft:frogspawn",
    // (sculk sensor, sculk shrieker and daylight detector are not here: none of their vanilla classes overrides
    // `canSurvive` or `updateShape`, so they never pop for lack of a sturdy support, SculkSensorBlock,
    // SculkShriekerBlock, DaylightDetectorBlock.)
    // (turtle eggs are not here: `TurtleEggBlock` extends `Block` with no `canSurvive` or `updateShape`
    // override (`BlockBehaviour`), so an egg never pops for lack of support.)
    "minecraft:oak_sapling",
    "minecraft:spruce_sapling",
    "minecraft:birch_sapling",
    "minecraft:jungle_sapling",
    "minecraft:acacia_sapling",
    "minecraft:dark_oak_sapling",
    "minecraft:mangrove_propagule",
    "minecraft:cherry_sapling",
    "minecraft:pale_oak_sapling",
    "minecraft:poplar_sapling",
    "minecraft:azalea",
    "minecraft:flowering_azalea",
    "minecraft:short_grass",
    "minecraft:short_dry_grass",
    "minecraft:dead_bush",
    "minecraft:tall_dry_grass",
    "minecraft:bush",
    "minecraft:red_shrub",
    "minecraft:cactus_flower",
    "minecraft:leaf_litter",
    "minecraft:pink_petals",
    "minecraft:wildflowers",
    "minecraft:firefly_bush",
    "minecraft:open_eyeblossom",
    "minecraft:closed_eyeblossom",
    "minecraft:sugar_cane_plant",
    "minecraft:nether_wart",
    "minecraft:beetroots",
    "minecraft:carrots",
    "minecraft:potatoes",
    "minecraft:wheat",
    "minecraft:bamboo",
    "minecraft:melon_stem",
    "minecraft:pumpkin_stem",
    "minecraft:attached_melon_stem",
    "minecraft:attached_pumpkin_stem",
    "minecraft:torchflower_crop",
    "minecraft:pitcher_crop",
    "minecraft:big_dripleaf",
    "minecraft:small_dripleaf",
];

/// `TallGrassBlock` (`TallGrassBlock`): `short_grass` and `fern`. Their `mayPlaceOn` is the
/// `VegetationBlock` default, `supports_vegetation` (`VegetationBlock`), not the sturdy-face rule of
/// the `BelowSturdy` kind (sand is sturdy but not a vegetation soil).
fn tall_grass_name(name: &str) -> bool {
    matches!(name, "minecraft:short_grass" | "minecraft:fern")
}

/// `DoublePlantBlock` subclasses on the `VegetationBlock` placement (`DoublePlantBlock`, `TallGrassBlock`
/// not included): tall grass, large fern, sunflower, lilac, rose bush, peony (`Blocks`: `DoublePlantBlock::new`).
fn double_plant_name(name: &str) -> bool {
    matches!(
        name,
        "minecraft:tall_grass"
            | "minecraft:large_fern"
            | "minecraft:sunflower"
            | "minecraft:lilac"
            | "minecraft:rose_bush"
            | "minecraft:peony"
    )
}

/// Classify a block by registry name + property shape + tags.
/// Private to this module: runtime code never classifies ad-hoc — it reads
/// [`BlockBehaviors::kind`], the table the server built from its profile's
/// feature set at boot.
fn classify(block: Block) -> Kind {
    let name = block.name();
    let keys: &[&str] = block.record().property_keys;
    let has = |k: &str| keys.contains(&k);

    if name == "minecraft:water" || name == "minecraft:lava" {
        return Liquid;
    }
    if name == "minecraft:fire" || name == "minecraft:soul_fire" {
        return Fire;
    }
    if name == "minecraft:nether_portal" {
        return NetherPortal;
    }
    if name == "minecraft:tnt" {
        return Tnt;
    }
    if name == "minecraft:scaffolding" {
        return Scaffold;
    }
    if name == "minecraft:snow" {
        return Snow;
    }
    // `BrushableBlock` (`BrushableBlock`): suspicious sand/gravel.
    if crate::brushable::is_brushable(name) {
        return Brushable;
    }
    // `ConcretePowderBlock extends FallingBlock`
    // (`ConcretePowderBlock`), so this must come BEFORE the generic
    // falling arm: both behaviours apply, and the hardening check runs first.
    if name.ends_with("_concrete_powder") {
        return ConcretePowder;
    }
    if FALLING_NAMES.contains(&name) {
        return Falling;
    }
    // `SpeleothemBlock` (`SpeleothemBlock`) — the `#speleothems` tag
    // (`BlockTags.SPELEOTHEMS`, `SpeleothemBlock`).
    if block.is_in_tag("minecraft:speleothems") {
        return Speleothem;
    }
    // `RedstoneWireBlock` (`block/RedstoneWireBlock`): its own kind, not `BelowSturdy`.
    if name == redstone_wire::NAME {
        return RedstoneWire;
    }
    if BELOW_STURDY_NAMES.contains(&name) || misc::is_carpet(block) || misc::is_pressure_plate(block) {
        return BelowSturdy;
    }
    // `LanternBlock` subclasses: `WeatheringLanternBlock extends LanternBlock` (`WeatheringLanternBlock`), so the
    // copper lanterns hang or stand and pop with the same `updateShape`/`canSurvive` as the plain lanterns.
    if HANG_SIT_NAMES.contains(&name) || misc::copper_lantern_stage(name).is_some() {
        return HangOrSit;
    }
    // `HangingRootsBlock`/`SporeBlossomBlock` survive on a face-sturdy DOWN
    // neighbour above (`HangingRootsBlock`,
    // `SporeBlossomBlock`) and pop to air when that changes
    // (`updateShape`'s `Direction.UP` arm). They carry no `hanging`
    // property, so they get their own kind instead of `HangOrSit`.
    if matches!(name, "minecraft:hanging_roots" | "minecraft:spore_blossom") {
        return CeilingAttached;
    }
    if ROD_FACING_NAMES.contains(&name) || name.ends_with("_lightning_rod") {
        return Rod;
    }
    if CLUSTER_NAMES.contains(&name) {
        return Cluster;
    }
    if name == "minecraft:calibrated_sculk_sensor" {
        // `CalibratedSculkSensorBlock.getStateForPlacement` (`CalibratedSculkSensorBlock`): FACING is
        // `context.getHorizontalDirection()` (the player's yaw), never vertical.
        return FacingPlayer;
    }
    if FACING_NEAREST_NAMES.contains(&name) {
        return FacingNearestOpposite;
    }
    // The plain torch is `minecraft:torch` (no underscore before the word), so the
    // suffix test alone misses it and it fell through to `Plain`: its support pop never ran.
    if name == "minecraft:torch" || name.ends_with("_wall_torch") || name.ends_with("_torch") {
        return Torch;
    }
    if block.is_in_tag("minecraft:stairs") {
        return Stair;
    }
    if block.is_in_tag("minecraft:slabs") {
        return Slab;
    }
    if block.is_in_tag("minecraft:walls") {
        return Wall;
    }
    if block.is_in_tag("minecraft:fence_gates") {
        return FenceGate;
    }
    if block.is_in_tag("minecraft:fences") {
        return Fence;
    }
    if block.is_in_tag("minecraft:doors") {
        return Door;
    }
    if block.is_in_tag("minecraft:trapdoors") {
        return Trapdoor;
    }
    if block.is_in_tag("minecraft:buttons") {
        return FaceAttached;
    }
    if block.is_in_tag("minecraft:leaves") {
        return Leaf;
    }
    if name == "minecraft:lever" {
        return FaceAttached;
    }
    if name == "minecraft:ladder" {
        return Ladder;
    }
    if name == "minecraft:grindstone" {
        return FaceAttached;
    }
    if keys == ["east", "north", "south", "waterlogged", "west"] {
        return Bars;
    }
    if (name.ends_with("_rail") || name == "minecraft:rail") && has("shape") {
        return Rail;
    }
    if has("rotation") {
        return Rot16;
    }
    if matches!(
        name,
        "minecraft:grass_block"
            | "minecraft:mycelium"
            | "minecraft:podzol"
            | "minecraft:dirt"
            | "minecraft:coarse_dirt"
            | "minecraft:rooted_dirt"
            | "minecraft:dirt_path"
            | "minecraft:farmland"
            | "minecraft:mud"
            | "minecraft:muddy_mangrove_roots"
    ) {
        return Soil;
    }
    if block.is_in_tag("minecraft:dirt") && has("snowy") {
        return Soil;
    }
    if name == "minecraft:cobweb" {
        return Cobweb;
    }
    if has("axis") {
        return Axis;
    }
    if has("face") && has("facing") {
        return FaceAttached;
    }
    if FACING_PLAYER_NAMES.contains(&name) || name.ends_with("_bed") {
        return FacingPlayer;
    }
    if has("facing") {
        let vals: Vec<&str> = block
            .record()
            .property_values
            .iter()
            .zip(block.record().property_keys.iter())
            .filter(|(_, k)| **k == "facing")
            .flat_map(|(v, _)| v.iter().copied())
            .collect();
        let horizontal_only = !vals.is_empty() && vals.iter().all(|v| !matches!(*v, "up" | "down"));
        if horizontal_only || has("horizontal_facing") {
            return FacingOpposite;
        }
        return FacingNearestOpposite;
    }
    // Wall heads and wall hanging signs have no survival or shape rule of their own (`WallSkullBlock`,
    // `WallHangingSignBlock.updateShape` only pops when `canSurvive` fails, which it never does).
    if name.contains("wall_") && has("facing") && !name.ends_with("_wall_head") && !name.ends_with("_wall_skull") && !name.ends_with("_wall_hanging_sign") {
        return Cluster;
    }
    Plain
}

/// The `update_shape` handler of one block id, resolved once at boot into
/// [`BlockBehaviors::shape_route`]. The name-keyed variants are the handlers the
/// per-call name prelude used to reach, in that prelude's order: the first match
/// wins, and every handler returns, so the order is the route. A block none of
/// them match takes its profile-filtered [`Kind`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShapeRoute {
    NoteBlock,
    Jukebox,
    DriedGhast,
    CopperGolemStatue,
    Bell,
    HangingMoss,
    Shelf,
    Potent,
    Chest,
    AttachedStem,
    BambooSapling,
    /// `VegetationBlock.updateShape` over the `SaplingBlock` class
    /// (`VegetationBlock`): air once `!canSurvive`, any direction.
    Sapling,
    Azalea,
    Crop,
    SugarCane,
    SweetBerry,
    Flower,
    Mushroom,
    WitherRose,
    Stem,
    NetherWart,
    Propagule,
    Pitcher,
    CactusFlower,
    DeadCoral,
    LiveCoralPlant,
    CoralWallFan,
    StandingBannerSign,
    ChorusPlant,
    CoralBlock,
    Cocoa,
    Bamboo,
    Cactus,
    Cake,
    BubbleColumn,
    BigDripleaf,
    BigDripleafStem,
    Candle,
    CandleCake,
    ChorusFlower,
    CaveVines,
    CaveVinesPlant,
    Kelp,
    KelpPlant,
    NetherVinesHead,
    NetherVinesBody,
    Carpet,
    Multiface,
    /// `VineBlock` (`VineBlock`): faces recomputed from their supports on each
    /// neighbour update; takes precedence over the `BelowSturdy` kind (`BELOW_STURDY_NAMES`).
    Vine,
    PressurePlate,
    HugeMushroom,
    /// `CreakingHeartBlock` (`CreakingHeartBlock`): every
    /// neighbour change schedules the delay-1 `tick`.
    CreakingHeart,
    /// `MangroveRootsBlock`/`HeavyCoreBlock` (`SimpleWaterloggedBlock`): the only
    /// `updateShape` behaviour is rescheduling the water tick when waterlogged.
    WaterloggedRetick,
    /// `FireBlock` soul variant: `soul_fire` when the fire kind is enabled.
    SoulFire,
    /// `WallBannerBlock`/`WallSignBlock`: air when the wall behind leaves.
    WallAttached,
    /// `CeilingHangingSignBlock.updateShape` (`CeilingHangingSignBlock`): air once the UP
    /// neighbour's CENTER support is gone (`canSurvive`, `CeilingHangingSignBlock`).
    CeilingHangingSign,
    /// `ShelfMushroomBlock.updateShape` (`ShelfMushroomBlock`): air
    /// once the FACING support is gone.
    ShelfMushroom,
    /// `LeafLitterBlock` / `PinkPetalsBlock` / `WildflowersBlock`: pops on any
    /// neighbour change once `below_survives` fails (direct jump, zero string scans).
    LeafLitter,
    /// No name-keyed handler: the block's profile-filtered [`Kind`] decides.
    ByKind(Kind),
}

/// The level event `Block.spawnDestroyParticles` sends for a block `Level.destroyBlock` removes: `levelEvent(2001, pos,
/// getId(state))` (`Block`), which `StrawBedBlock` overrides with 2014 (`StrawBedBlock`). The
/// breaker path (`playerWillDestroy`, `Block`) always sends 2001 and does not use this.
pub fn destroy_particle_event(block: Block) -> i32 {
    if block.name() == "minecraft:straw_bed" {
        2014
    } else {
        2001
    }
}

/// The name-keyed route of `block`, or `None` when no name-keyed handler applies.
/// The predicates and their order are those of the per-call prelude this table
/// replaced; the first match wins.
fn shape_route_by_name(block: Block) -> Option<ShapeRoute> {
    let name = block.name();
    let route = if crate::shelf::is_shelf(name) {
        ShapeRoute::Shelf
    } else if name == "minecraft:dried_ghast" {
        ShapeRoute::DriedGhast
    } else if name == "minecraft:bell" {
        ShapeRoute::Bell
    } else if copper_golem_statue::is_statue(name) {
        ShapeRoute::CopperGolemStatue
    } else if name == hanging_moss::PALE_HANGING_MOSS {
        ShapeRoute::HangingMoss
    } else if name == shelf_mushroom::SHELF_MUSHROOM {
        ShapeRoute::ShelfMushroom
    } else if matches!(name, "minecraft:leaf_litter" | "minecraft:pink_petals" | "minecraft:wildflowers") {
        ShapeRoute::LeafLitter
    } else if name == "minecraft:note_block" {
        ShapeRoute::NoteBlock
    } else if name == "minecraft:jukebox" {
        ShapeRoute::Jukebox
    } else if name == "minecraft:potent_sulfur" {
        ShapeRoute::Potent
    } else if name == "minecraft:creaking_heart" {
        ShapeRoute::CreakingHeart
    } else if name == "minecraft:mangrove_roots" || name == "minecraft:heavy_core" {
        ShapeRoute::WaterloggedRetick
    } else if misc::is_chest_family(name) {
        ShapeRoute::Chest
    } else if name.ends_with("_wall_banner") || name.ends_with("_wall_sign") {
        ShapeRoute::WallAttached
    } else if name.ends_with("_hanging_sign") && !name.contains("wall") {
        ShapeRoute::CeilingHangingSign
    } else if misc::attached_stem(name).is_some() {
        ShapeRoute::AttachedStem
    } else if name == "minecraft:bamboo_sapling" {
        ShapeRoute::BambooSapling
    } else if misc::is_sapling(name) {
        ShapeRoute::Sapling
    } else if matches!(name, "minecraft:azalea" | "minecraft:flowering_azalea") {
        ShapeRoute::Azalea
    } else if misc::crop(name).is_some() {
        ShapeRoute::Crop
    } else if name == "minecraft:sugar_cane" {
        ShapeRoute::SugarCane
    } else if name == "minecraft:sweet_berry_bush" {
        ShapeRoute::SweetBerry
    } else if misc::is_flower(name) {
        ShapeRoute::Flower
    } else if misc::is_mushroom(name) {
        ShapeRoute::Mushroom
    } else if name == "minecraft:wither_rose" {
        ShapeRoute::WitherRose
    } else if misc::stem(name).is_some() {
        ShapeRoute::Stem
    } else if name == "minecraft:nether_wart" {
        ShapeRoute::NetherWart
    } else if name == "minecraft:mangrove_propagule" {
        ShapeRoute::Propagule
    } else if name == "minecraft:pitcher_crop" {
        ShapeRoute::Pitcher
    } else if name == "minecraft:cactus_flower" {
        ShapeRoute::CactusFlower
    } else if misc::is_dead_coral(name) {
        ShapeRoute::DeadCoral
    } else if misc::is_live_coral_plant_type(name) {
        ShapeRoute::LiveCoralPlant
    } else if misc::is_coral_wall_fan(name) {
        ShapeRoute::CoralWallFan
    } else if misc::is_standing_banner_or_sign(name) {
        ShapeRoute::StandingBannerSign
    } else if name == "minecraft:chorus_plant" {
        ShapeRoute::ChorusPlant
    } else if misc::is_coral_block(name) {
        ShapeRoute::CoralBlock
    } else if name == "minecraft:cocoa" {
        ShapeRoute::Cocoa
    } else if name == "minecraft:bamboo" {
        ShapeRoute::Bamboo
    } else if name == "minecraft:cactus" {
        ShapeRoute::Cactus
    } else if name == "minecraft:cake" {
        ShapeRoute::Cake
    } else if name == "minecraft:bubble_column" {
        ShapeRoute::BubbleColumn
    } else if name == "minecraft:big_dripleaf" {
        ShapeRoute::BigDripleaf
    } else if name == "minecraft:big_dripleaf_stem" {
        ShapeRoute::BigDripleafStem
    } else if misc::is_candle_block(block) {
        ShapeRoute::Candle
    } else if misc::is_candle_cake(block) {
        ShapeRoute::CandleCake
    } else if name == "minecraft:chorus_flower" {
        ShapeRoute::ChorusFlower
    } else if name == "minecraft:cave_vines" {
        ShapeRoute::CaveVines
    } else if name == "minecraft:cave_vines_plant" {
        ShapeRoute::CaveVinesPlant
    } else if name == "minecraft:kelp" {
        ShapeRoute::Kelp
    } else if name == "minecraft:kelp_plant" {
        ShapeRoute::KelpPlant
    } else if let Some((head, _, _)) = misc::nether_vines(name) {
        if name == head {
            ShapeRoute::NetherVinesHead
        } else {
            ShapeRoute::NetherVinesBody
        }
    } else if misc::is_carpet(block) || name == "minecraft:pale_moss_carpet" {
        ShapeRoute::Carpet
    } else if name == "minecraft:vine" {
        ShapeRoute::Vine
    } else if crate::multiface::is_multiface(name) {
        ShapeRoute::Multiface
    } else if misc::is_pressure_plate(block) {
        ShapeRoute::PressurePlate
    } else if misc::is_huge_mushroom(block) {
        ShapeRoute::HugeMushroom
    } else {
        return None;
    };
    Some(route)
}

/// The route of `block` given its profile-filtered `kind`: its name route when one
/// applies, else the kind (`SoulFire` for `soul_fire` when the fire kind is enabled).
fn shape_route_for(block: Block, kind: Kind) -> ShapeRoute {
    shape_route_by_name(block).unwrap_or_else(|| {
        if kind == Kind::Fire && block.name() == "minecraft:soul_fire" {
            ShapeRoute::SoulFire
        } else {
            ShapeRoute::ByKind(kind)
        }
    })
}

// ---------------------------------------------------------------------------
// `BlockBehaviors` — the profile-filtered Kind table
// ---------------------------------------------------------------------------

/// Which simulation gates apply when [`BlockBehaviors::build`] filters the
/// `classify` table. Fields mirror `beichen-server`'s `FeatureSet` (this
/// crate can't depend on it — direction is world ← server).
#[derive(Clone, Copy, Debug)]
pub struct BehaviorGates {
    /// `Feature::Fluids` — `Liquid` → `Plain` and `schedule_fluid_tick`
    /// no-ops when off.
    pub fluids: bool,
    /// `Feature::Fire` — `Fire` → `Plain` (fire blocks keep no behavior).
    pub fire: bool,
    /// `Feature::FallingBlocks` — `Falling` → `Plain` (gravity off).
    pub falling: bool,
    /// `Feature::ScheduledTicks` — `schedule_block_tick`/`schedule_fluid_tick`
    /// no-op when off (the drain system isn't registered either).
    pub scheduled_ticks: bool,
}

impl BehaviorGates {
    /// All gates on — the vanilla table.
    pub const ALL: BehaviorGates = BehaviorGates {
        fluids: true,
        fire: true,
        falling: true,
        scheduled_ticks: true,
    };
}

/// Precomputed `neighborChanged` dispatch route per `Block` id, built once by
/// [`BlockBehaviors::build`]. Keeps `on_neighbor_changed` at one byte-LUT load
/// instead of ~25 sequential string/tag comparisons on every 6-face neighbor pulse.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum NeighborRoute {
    None,
    RedstoneWire,
    Hopper,
    Jukebox,
    Diode,
    Shelf,
    BigDripleaf,
    FrostedIce,
    RedstoneTorch,
    CommandBlock,
    Bell,
    RedstoneLamp,
    PistonHead,
    PistonBase,
    Sponge,
    Skull,
    NoteBlock,
    Dispenser,
    Crafter,
    CopperBulb,
    Liquid,
    Tnt,
    Door,
    Trapdoor,
    FenceGate,
    Rail,
}

fn neighbor_route_for(block: Block, kind: Kind) -> NeighborRoute {
    let name = block.name();
    let default = block.default_state();
    if name == redstone_wire::NAME {
        return NeighborRoute::RedstoneWire;
    }
    if name == "minecraft:hopper" {
        return NeighborRoute::Hopper;
    }
    if name == "minecraft:jukebox" {
        return NeighborRoute::Jukebox;
    }
    if diode::is_diode(default) {
        return NeighborRoute::Diode;
    }
    if crate::shelf::is_shelf(name) {
        return NeighborRoute::Shelf;
    }
    if name == "minecraft:big_dripleaf" {
        return NeighborRoute::BigDripleaf;
    }
    if name == "minecraft:frosted_ice" {
        return NeighborRoute::FrostedIce;
    }
    if misc::is_candle_block(block) {
        return NeighborRoute::None;
    }
    if torch::is_torch(default) {
        return NeighborRoute::RedstoneTorch;
    }
    if crate::command_block::is_command_block_name(name) {
        return NeighborRoute::CommandBlock;
    }
    if name == "minecraft:bell" {
        return NeighborRoute::Bell;
    }
    if lamp::is_lamp(default) {
        return NeighborRoute::RedstoneLamp;
    }
    if matches!(
        name,
        "minecraft:chorus_flower"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
            | "minecraft:kelp"
            | "minecraft:kelp_plant"
    ) {
        return NeighborRoute::None;
    }
    if piston::is_piston_head(default) {
        return NeighborRoute::PistonHead;
    }
    if piston::is_piston_base(default) {
        return NeighborRoute::PistonBase;
    }
    if name == "minecraft:sponge" {
        return NeighborRoute::Sponge;
    }
    if name.starts_with("minecraft:")
        && (name.ends_with("_head") || name.ends_with("_skull"))
        && block.record().property_keys.contains(&"powered")
    {
        return NeighborRoute::Skull;
    }
    if name == "minecraft:note_block" {
        return NeighborRoute::NoteBlock;
    }
    if matches!(name, "minecraft:dispenser" | "minecraft:dropper") {
        return NeighborRoute::Dispenser;
    }
    if name == "minecraft:crafter" {
        return NeighborRoute::Crafter;
    }
    if name.ends_with("copper_bulb") {
        return NeighborRoute::CopperBulb;
    }
    match kind {
        Kind::Liquid => NeighborRoute::Liquid,
        Kind::Tnt => NeighborRoute::Tnt,
        Kind::Door => NeighborRoute::Door,
        Kind::Trapdoor => NeighborRoute::Trapdoor,
        Kind::FenceGate => NeighborRoute::FenceGate,
        Kind::Rail => NeighborRoute::Rail,
        _ => NeighborRoute::None,
    }
}

/// Per-`Block` [`Kind`] table computed once at boot by running [`classify`]
/// over the whole registry and collapsing the kinds whose feature is off to
/// [`Kind::Plain`]. Replaces every ad-hoc `classify` call on the runtime
/// path — one `kind()` table lookup per call, zero flag checks per tick.
pub struct BlockBehaviors {
    kinds: Box<[Kind]>,
    /// `update_shape` route per block id, built once by [`BlockBehaviors::build`].
    routes: Box<[ShapeRoute]>,
    /// `neighbor_changed` route per block id, built once by [`BlockBehaviors::build`].
    neighbor_routes: Box<[NeighborRoute]>,
    /// Per-`BlockState` bitmask of active `dir_to_neighbor` directions (bit `d` set
    /// iff `update_shape` may change state or schedule a tick on direction `d`).
    /// `0` means provably a no-op for every direction.
    shape_dir_mask: Box<[u8]>,
    /// `BehaviorGates.fluids` — gates `schedule_fluid_tick` (fluid ticks
    /// schedule by `FluidKind`, not by block kind, so the kinds table
    /// alone can't cover it).
    fluids: bool,
    /// `BehaviorGates.scheduled_ticks` — gates both `schedule_*` defaults.
    scheduled_ticks: bool,
}

impl BlockBehaviors {
    /// Build the table under `gates`: `classify` every registry block once,
    /// then `Liquid`→`Plain` without fluids, `Fire`→`Plain` without fire,
    /// `Falling`→`Plain` without falling blocks.
    pub fn build(gates: BehaviorGates) -> Self {
        let mut kinds = vec![Kind::Plain; Block::count()].into_boxed_slice();
        for id in 0..Block::count() {
            let raw = classify(Block(id as u16));
            kinds[id] = match raw {
                Kind::Liquid if !gates.fluids => Kind::Plain,
                Kind::Fire if !gates.fire => Kind::Plain,
                Kind::Falling | Kind::Brushable | Kind::Speleothem if !gates.falling => Kind::Plain,
                _ => raw,
            };
        }
        // One `update_shape` route per block id: the name-keyed handler when one
        // applies, else the gated kind (see [`shape_route_for`]).
        let routes: Box<[ShapeRoute]> =
            (0..Block::count()).map(|id| shape_route_for(Block(id as u16), kinds[id])).collect();
        let neighbor_routes: Box<[NeighborRoute]> =
            (0..Block::count()).map(|id| neighbor_route_for(Block(id as u16), kinds[id])).collect();
        let shape_dir_mask: Box<[u8]> = (0..BlockState::count())
            .map(|sid| {
                let state = BlockState(sid as u16);
                let block = state.block();
                let name = block.name();
                if block.record().reschedules_water_on_shape && prop(state, "waterlogged") == Some("true") {
                    return 0x3F;
                }
                if name == "minecraft:seagrass"
                    || diode::is_diode(state)
                    || observer::is_observer(state)
                    || name == "minecraft:frogspawn"
                    || piston::is_piston_head(state)
                    || matches!(name, "minecraft:campfire" | "minecraft:soul_campfire")
                    || place::is_bed(block)
                    || tripwire::is_hook(state)
                    || tripwire::is_string(state)
                {
                    return 0x3F;
                }
                match routes[block.0 as usize] {
                    ShapeRoute::ByKind(
                        Kind::Plain
                            | Kind::Cobweb
                            | Kind::Axis
                            | Kind::FacingOpposite
                            | Kind::FacingNearestOpposite
                            | Kind::FacingPlayer
                            | Kind::Rail
                            | Kind::Rot16
                            | Kind::Tnt
                            | Kind::Slab
                            | Kind::Trapdoor,
                    ) => 0,
                    ShapeRoute::ByKind(Kind::Soil | Kind::CeilingAttached)
                    | ShapeRoute::CeilingHangingSign => 1 << dir::UP,
                    ShapeRoute::NoteBlock => (1 << dir::UP) | (1 << dir::DOWN),
                    ShapeRoute::Cake | ShapeRoute::CandleCake | ShapeRoute::PressurePlate => {
                        1 << dir::DOWN
                    }
                    ShapeRoute::ByKind(Kind::Stair) => {
                        (1 << dir::NORTH) | (1 << dir::SOUTH) | (1 << dir::WEST) | (1 << dir::EAST)
                    }
                    _ => 0x3F,
                }
            })
            .collect();
        Self {
            kinds,
            routes,
            neighbor_routes,
            shape_dir_mask,
            fluids: gates.fluids,
            scheduled_ticks: gates.scheduled_ticks,
        }
    }

    /// The unfiltered (every-gate-on) table — for tools that need the raw
    /// `classify` result (e.g. `cargo xtask coverage`).
    pub fn vanilla() -> Self {
        Self::build(BehaviorGates::ALL)
    }

    /// The profile-filtered [`Kind`] of `block` — the single runtime entry
    /// point replacing ad-hoc `classify` calls.
    #[inline]
    pub fn kind(&self, block: Block) -> Kind {
        self.kinds.get(block.0 as usize).copied().unwrap_or(Kind::Plain)
    }

    /// The `update_shape` route of `block` (the handler table, see [`ShapeRoute`]).
    #[inline]
    pub fn shape_route(&self, block: Block) -> ShapeRoute {
        self.routes.get(block.0 as usize).copied().unwrap_or(ShapeRoute::ByKind(Kind::Plain))
    }

    /// The `neighbor_changed` route of `block` (`NeighborRoute::None` for air and plain blocks).
    #[inline]
    pub fn neighbor_route(&self, block: Block) -> NeighborRoute {
        self.neighbor_routes.get(block.0 as usize).copied().unwrap_or(NeighborRoute::None)
    }

    /// Whether `update_shape` is provably a no-op for `state` across all directions.
    #[inline]
    pub fn is_shape_noop(&self, state: BlockState) -> bool {
        self.shape_dir_mask.get(state.0 as usize).copied().unwrap_or(0x3F) == 0
    }

    /// Whether `update_shape` is provably a no-op for `state` along `dir_to_neighbor`.
    #[inline]
    pub fn is_shape_noop_dir(&self, state: BlockState, dir_to_neighbor: u8) -> bool {
        let mask = self.shape_dir_mask.get(state.0 as usize).copied().unwrap_or(0x3F);
        (mask & (1u8 << dir_to_neighbor)) == 0
    }

    /// Whether the profile runs fluid simulation (gates fluid scheduling).
    #[inline]
    pub fn fluids(&self) -> bool {
        self.fluids
    }

    /// Whether the profile drains scheduled block/fluid ticks.
    #[inline]
    pub fn scheduled_ticks(&self) -> bool {
        self.scheduled_ticks
    }
}

/// Current property value (`None` if absent).
#[inline]
pub fn prop(state: BlockState, key: &str) -> Option<&'static str> {
    state.property(key)
}

/// `with_property`, falling back to the input state when the value is
/// invalid (can't happen for values read from blocks.json).
#[inline]
pub fn set(state: BlockState, key: &str, value: &str) -> BlockState {
    state.with_property(key, value).unwrap_or(state)
}

/// One block tag as a bitset over block ids: [`Self::contains`] is a bit test. `Block::is_in_tag` hashes the registry
/// and tag names on every call; a hot check keeps one of these in a `LazyLock` and pays the hashing once. Built from the
/// same sorted tag table as `mc_data::tags::block_contains`.
pub struct BlockTagSet(Box<[u64]>);

impl BlockTagSet {
    /// `tag` is the full name, e.g. `"minecraft:candles"`. Panics if the tag is not in the data (a generated-data bug).
    pub fn new(tag: &str) -> Self {
        let mut bits = vec![0u64; Block::count().div_ceil(64)].into_boxed_slice();
        for &id in mc_data::tags::sorted("minecraft:block", tag).unwrap_or_else(|| panic!("missing block tag {tag}")) {
            bits[usize::from(id) / 64] |= 1u64 << (id % 64);
        }
        Self(bits)
    }

    #[inline]
    pub fn contains(&self, block: Block) -> bool {
        self.0[usize::from(block.0) / 64] & (1u64 << (block.0 % 64)) != 0
    }
}

/// `world.block_state(pos)` alias used by behavior modules.
#[inline]
pub fn at(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos) -> BlockState {
    server.get_block(pos)
}

/// Set a block with full vanilla notify flags (11 = NEIGHBORS|CLIENTS|IMMEDIATE).
#[inline]
pub fn place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    server.set_block(pos, state, 11);
}

/// Set without neighbor updates (flag 2 only) — for multi-half placements
/// where the final write carries the notify (door upper halves, beds).
#[inline]
pub fn place_quiet(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    server.set_block(pos, state, 2);
}

/// True when the fluid at `pos` is water (source-or-flowing, for
/// waterlogging). Vanilla `Fluids.WATER` covers both; mc-data
/// distinguishes via `fluid_source`, but waterlogging accepts either.
pub fn is_water_fluid(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let st = at(server, pos);
    let phys = st.physics();
    if !phys.has_fluid {
        return false;
    }
    matches!(
        mc_data::registry::entry_name("minecraft:fluid", phys.fluid_type as i32),
        Some("minecraft:water" | "minecraft:flowing_water")
    )
}

/// True when the fluid at `pos` is source water: `FluidState.is(Fluids.WATER)`, the test `getStateForPlacement` waterlogs by.
pub fn is_water_source(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let phys = at(server, pos).physics();
    phys.has_fluid
        && phys.fluid_source
        && mc_data::registry::entry_name("minecraft:fluid", phys.fluid_type as i32) == Some("minecraft:water")
}

/// True when the fluid at `pos` is lava (source-or-flowing) —
/// `FluidState.is(FluidTags.LAVA)` (`CactusBlock.canSurvive`).
pub fn is_lava_fluid(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let st = at(server, pos);
    let phys = st.physics();
    if !phys.has_fluid {
        return false;
    }
    matches!(
        mc_data::registry::entry_name("minecraft:fluid", phys.fluid_type as i32),
        Some("minecraft:lava" | "minecraft:flowing_lava")
    )
}

/// The block-support shape of `pos` as vanilla reads it
/// (`BlockBehaviour.getBlockSupportShape` → `getCollisionShape`,
/// `BlockBehaviour`): every block but the moving piston takes
/// the static table; the moving piston's shape comes from its block entity
/// (`MovingPistonBlock` → `PistonMovingBlockEntity`),
/// so a retracting source base keeps the extended base's slab and an
/// extending one carries its arm — both sturdy where the static shape is
/// empty. With no block entity vanilla reads `Shapes.empty()`.
pub(crate) fn support_shape<'a>(
    server: &'a (impl crate::access::ShapeContext + ?Sized),
    pos: BlockPos,
    st: BlockState,
) -> std::borrow::Cow<'a, [mc_data::math::Aabb]> {
    if piston::is_moving(st) {
        return std::borrow::Cow::Owned(
            server
                .moving_piston_at(pos)
                .map(|m| m.collision_shape())
                .unwrap_or_default(),
        );
    }
    // Offset blocks (bamboo / pointed dripstone) support at their per-column
    // shifted shape; the Cow is borrowed for every non-offset state.
    match st.collision_shape_at(pos.x, pos.z) {
        std::borrow::Cow::Borrowed(s) => std::borrow::Cow::Borrowed(s),
        std::borrow::Cow::Owned(v) => std::borrow::Cow::Owned(v),
    }
}

/// `state.isFaceSturdy(level, pos, dir)` FULL support — `Block.isFaceFull`
/// (`SupportType`): the support shape's face covers the whole
/// square. Static states take the table bit; a moving piston projects its
/// block-entity shape.
#[inline]
pub fn sturdy(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos, dir: u8) -> bool {
    let st = at(server, pos);
    if piston::is_moving(st) {
        return face_full(&face_rects(&support_shape(server, pos, st), dir));
    }
    st.is_face_sturdy(dir)
}

/// `Block.isFaceFull` (`Block`): the projected face rects cover the
/// whole unit square. `rect_covered`'s grid test over the full target.
fn face_full(rs: &[[f64; 4]]) -> bool {
    rect_covered(rs, [0.0, 0.0, 1.0, 1.0])
}

/// `Block.isShapeFullBlock` (`Block` +
/// `SHAPE_FULL_BLOCK_CACHE`'s `joinIsNotEmpty(NOT_SAME)`): the union of
/// `boxes` is exactly the unit cube — every point covered and nothing
/// outside. Read off the block-entity shape by `misc::vine_attaches` for the
/// moving piston (its static shape is empty; the entity's boxes can cover
/// the cube only while none overhangs it).
pub(crate) fn shape_full_block(boxes: &[mc_data::math::Aabb]) -> bool {
    const EPS: f64 = 1e-9;
    let mut ys: Vec<f64> = vec![0.0, 1.0];
    for b in boxes {
        // `NOT_SAME` also fails when a box reaches past the cube.
        if b.min_x < -EPS
            || b.min_y < -EPS
            || b.min_z < -EPS
            || b.max_x > 1.0 + EPS
            || b.max_y > 1.0 + EPS
            || b.max_z > 1.0 + EPS
        {
            return false;
        }
        ys.push(b.min_y.clamp(0.0, 1.0));
        ys.push(b.max_y.clamp(0.0, 1.0));
    }
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    // A y-strip is covered exactly when the spanning boxes' xz footprints
    // cover the unit square (`rect_covered` over a slab).
    for w in ys.windows(2) {
        if w[1] - w[0] < EPS {
            continue;
        }
        let mid = (w[0] + w[1]) / 2.0;
        let rs: Vec<[f64; 4]> = boxes
            .iter()
            .filter(|b| b.min_y < mid && b.max_y > mid)
            .map(|b| [b.min_x, b.min_z, b.max_x, b.max_z])
            .collect();
        if !rect_covered(&rs, [0.0, 0.0, 1.0, 1.0]) {
            return false;
        }
    }
    true
}

/// `state.isFaceSturdy(level, pos, dir)` CENTER support (`SupportType`):
/// the support shape's face covers the 2×2 px centre column.
pub fn sturdy_center(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos, dir: u8) -> bool {
    let st = at(server, pos);
    if piston::is_moving(st) {
        return face_covers_center(&support_shape(server, pos, st), dir);
    }
    st.is_face_center_sturdy(dir)
}

/// `Block.canSupportCenter` (`Block`) for a plain torch on
/// `below`: `BaseTorchBlock.canSurvive` (BaseTorchBlock) is `canSupportCenter(below, Direction.UP)`, which
/// reduces to `SupportType.CENTER` support on the supporting block's UP face. The `UNSTABLE_BOTTOM_CENTER` rule in
/// `Block.canSupportCenter` (Block) applies only to `Direction.DOWN`, so a fence gate with its centre
/// covered supports a torch. `SupportType.CENTER` (`SupportType`) only requires the face plane to cover the
/// 2×2 px centre column, so a fence post — `sturdy` 0, `sturdy_center` UP set — supports a torch
/// (`Block.column(2.0, 0.0, 10.0)`), which is exactly the stronghold library case (`StrongholdPieces.Library`, torches
/// on fence tops). The FULL bit would pop every one of them.
pub fn support_center_down(server: &(impl crate::access::ShapeContext + ?Sized), below: BlockPos) -> bool {
    sturdy_center(server, below, dir::UP)
}

/// `Block.canSupportCenter` (`Block`): the cell at `pos` has a CENTER-sturdy face toward `dir`, except that
/// `#unstable_bottom_center` never supports from below. Lanterns (`LanternBlock`) and bells
/// (`BellBlock`) use it for their hanging and ceiling supports.
pub fn can_support_center(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos, dir_to_face: u8) -> bool {
    let state = at(server, pos);
    !(dir_to_face == dir::DOWN && state.is_in_tag("minecraft:unstable_bottom_center"))
        && sturdy_center(server, pos, dir_to_face)
}

/// RIGID support — `SupportType.RIGID` (`SupportType`): the block's support shape covers the face minus the
/// 12×12 centre column (`Block.column(12.0, 0.0, 16.0)`). Exact per-state bits for every block whose support shape is
/// its static collision shape; a moving piston projects its block-entity shape (`support_shape`).
pub fn sturdy_rigid(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos, dir: u8) -> bool {
    let st = at(server, pos);
    if !piston::is_moving(st) {
        return st.is_face_rigid_sturdy(dir);
    }
    let rs = face_rects(&support_shape(server, pos, st), dir);
    RIGID_FRAME.iter().all(|t| rect_covered(&rs, *t))
}

/// `!state.getCollisionShape(level, pos).getFaceShape(dir).isEmpty()` (`VoxelShape.getFaceShape`, `VoxelShape`):
/// some collision box reaches face `dir`'s plane. Static states take the table bit; a moving piston projects its
/// block-entity collision shape (`MovingPistonBlock`).
#[inline]
pub fn collision_face(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos, dir: u8) -> bool {
    let st = at(server, pos);
    if piston::is_moving(st) {
        return !face_rects(&support_shape(server, pos, st), dir).is_empty();
    }
    st.has_collision_face(dir)
}

/// `Block.isFaceFull(state.getCollisionShape(level, pos), dir)` (`Block`): the collision shape covers the face's unit
/// square. Snow's `canSurvive` reads this (`SnowLayerBlock`), not the support shape, so a leaf block (empty support
/// shape, full collision box) holds a snow layer.
pub fn collision_face_full(server: &(impl crate::access::ShapeContext + ?Sized), pos: BlockPos, dir: u8) -> bool {
    let st = at(server, pos);
    if piston::is_moving(st) {
        return face_full(&face_rects(&support_shape(server, pos, st), dir));
    }
    face_full(&face_rects(st.collision_shape(), dir))
}

/// The four strips of a 16×16 face outside the 12×12 centre column, in
/// face-local 0..1 coordinates (`SupportType.RIGID`).
const RIGID_FRAME: [[f64; 4]; 4] = [
    [0.0, 0.0, 1.0, 2.0 / 16.0],
    [0.0, 14.0 / 16.0, 1.0, 1.0],
    [0.0, 2.0 / 16.0, 2.0 / 16.0, 14.0 / 16.0],
    [14.0 / 16.0, 2.0 / 16.0, 1.0, 14.0 / 16.0],
];

/// Project the AABBs that reach face `dir`'s plane onto that face
/// (`VoxelShape.getFaceShape`). A box that stops short of the plane, such as a
/// comparator's 2/16-high base, does not occlude the face.
fn face_rects(boxes: &[mc_data::math::Aabb], dir: u8) -> Vec<[f64; 4]> {
    const EPS: f64 = 1e-9;
    boxes
        .iter()
        .filter(|b| match dir {
            dir::UP => b.max_y >= 1.0 - EPS,
            dir::DOWN => b.min_y <= EPS,
            dir::SOUTH => b.max_z >= 1.0 - EPS,
            dir::NORTH => b.min_z <= EPS,
            dir::EAST => b.max_x >= 1.0 - EPS,
            _ => b.min_x <= EPS,
        })
        .map(|b| match dir {
            dir::DOWN | dir::UP => [b.min_x, b.min_z, b.max_x, b.max_z],
            dir::NORTH | dir::SOUTH => [b.min_x, b.min_y, b.max_x, b.max_y],
            _ => [b.min_z, b.min_y, b.max_z, b.max_y],
        })
        .collect()
}

/// Whether the projected AABBs cover the central 2×2 px square of face `dir`.
/// Coordinates are 0..1 block-local.
fn face_covers_center(boxes: &[mc_data::math::Aabb], dir: u8) -> bool {
    rect_covered(&face_rects(boxes, dir), [7.0 / 16.0, 7.0 / 16.0, 9.0 / 16.0, 9.0 / 16.0])
}

/// True when the union of `rs` covers every point of target rect.
pub fn rect_covered(rs: &[[f64; 4]], t: [f64; 4]) -> bool {
    let mut xs = vec![t[0], t[2]];
    let mut ys = vec![t[1], t[3]];
    for r in rs {
        if r[2] > t[0] && r[0] < t[2] {
            xs.push(r[0].clamp(t[0], t[2]));
            xs.push(r[2].clamp(t[0], t[2]));
        }
        if r[3] > t[1] && r[1] < t[3] {
            ys.push(r[1].clamp(t[1], t[3]));
            ys.push(r[3].clamp(t[1], t[3]));
        }
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    for w in xs.windows(2) {
        for h in ys.windows(2) {
            if w[1] - w[0] < 1e-9 || h[1] - h[0] < 1e-9 {
                continue;
            }
            let (cx, cy) = ((w[0] + w[1]) / 2.0, (h[0] + h[1]) / 2.0);
            if !rs.iter().any(|r| cx >= r[0] && cx <= r[2] && cy >= r[1] && cy <= r[3]) {
                return false;
            }
        }
    }
    true
}

/// Schedule a vanilla `Level.scheduleTick(pos, block, delay)` through the
/// sibling-owned LevelTicks (`world::ticks` by p3a-world-2).
#[inline]
pub fn schedule_tick(server: &mut impl crate::access::ShapeContext, pos: BlockPos, block: Block, delay: i32) {
    server.schedule_block_tick(pos, block, delay, 0);
}

/// Reschedules the water tick of a waterlogged block:
/// `ticks.scheduleTick(pos, Fluids.WATER, Fluids.WATER.getTickDelay(level))`,
/// the first step of the `updateShape` of `MangrovePropaguleBlock`
/// (`MangrovePropaguleBlock`), `LeavesBlock` (`LeavesBlock`)
/// and `MangroveRootsBlock`/`HeavyCoreBlock` (`SimpleWaterloggedBlock`).
pub fn waterlogged_retick(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) {
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
}

// ---------------------------------------------------------------------------
// Dispatch layer: `behavior.rs` entry points.
//
// Vanilla anchor: `BlockBehaviour`'s per-class overrides. Each `Kind` maps
// to the class that would own the override in vanilla; `Plain`/`Cobweb`
// keep the identity hooks. Liquid + fire forward to the sibling-owned
// modules (`world::fluid`, `world::fire`); everything else is computed here.
// ---------------------------------------------------------------------------

/// Placement context — the fields of vanilla `BlockPlaceContext`
/// (`BlockPlaceContext` + `UseOnContext`) that `getStateForPlacement`
/// reads. `gameplay::blocks::handle_use_item_on` builds one per placement
/// attempt; see `behavior::place_from_context`.
///
/// Coordinate notes: `pos` is the cell being written = vanilla
/// `getClickedPos()` *after* replace-clicked resolution (i.e. the clicked
/// cell when it `canBeReplaced`, else the adjacent cell on `clicked_face`);
/// `clicked_pos` is the raw hit cell (`UseOnContext.getClickedPos`,
/// pre-resolution); `cursor` is the hit location *relative to the clicked
/// cell* in 0..1 (`BlockHitResult` cursor minus `clicked_pos`, matching
/// vanilla `getClickLocation() = location - clickedPos`).
#[derive(Clone, Copy, Debug)]
pub struct PlaceContext {
    /// Cell that will hold the new block (`BlockPlaceContext.getClickedPos`).
    pub pos: BlockPos,
    /// Raw hit cell (`UseOnContext.getClickedPos`, pre-resolution).
    pub clicked_pos: BlockPos,
    /// Whether `pos == clicked_pos` (vanilla `replaceClicked`).
    pub replacing_clicked: bool,
    /// `UseOnContext.getClickedFace` — also selects axis/facing for
    /// `Axis`/`Rod`/`Cluster`/`Slab`/`Stair` placement.
    pub clicked_face: u8,
    /// Hit location relative to `clicked_pos`, components in 0..1
    /// (vanilla `BlockPlaceContext.getClickLocation()`).
    pub cursor: (f64, f64, f64),
    /// Player look at use time (`getHorizontalDirection` /
    /// `getNearestLookingDirection` inputs).
    pub yaw: f32,
    /// Player pitch at use time (degrees).
    pub x_rot: f32,
    /// Item being placed (vanilla `getItemInHand`) — used for slab
    /// same-type merging (`canBeReplaced` + `SlabBlock` double rule).
    pub item: mc_data::item::Item,
    /// Block written (`BlockItem.getBlock`, or the wall companion for
    /// `StandingAndWallBlockItem`).
    pub block: Block,
    /// `UseOnContext.isSecondaryUseActive` (`UseOnContext`) —
    /// the sneak/secondary-use flag (`SpeleothemBlock.getStateForPlacement`'s
    /// `mergeOpposingTips = !isSecondaryUseActive()`).
    pub secondary_use: bool,
}

/// Resolve `BlockPlaceContext` clicked/replace semantics into `(pos,
/// replacing_clicked)`: the clicked cell when it `canBeReplaced`, else the
/// adjacent cell on `clicked_face` (BlockPlaceContext).
pub fn resolve_place_pos(
    server: &impl LevelAccess,
    clicked_pos: BlockPos,
    clicked_face: u8,
    item: mc_data::item::Item,
    secondary_use: bool,
) -> (BlockPos, bool) {
    place::resolve_place_pos(server, clicked_pos, clicked_face, item, 0.5, secondary_use)
}

/// Apply waterlogging from the fluid at `pos`: vanilla `getStateForPlacement` reads `getFluidState(pos).is(Fluids.WATER)`,
/// which holds for the water source only (`FluidState.is` compares the fluid type, and flowing water is `FLOWING_WATER`).
fn waterlog(server: &impl LevelAccess, mut state: BlockState, pos: BlockPos) -> BlockState {
    if state.property("waterlogged").is_some() {
        state = set(state, "waterlogged", if is_water_source(server, pos) { "true" } else { "false" });
    }
    state
}

/// `CampfireBlock.isSmokeSource` (`CampfireBlock`): a hay block under a
/// campfire makes its smoke rise as a signal (`SIGNAL_FIRE`). Shared by the
/// placement arm and `updateShape` so the two never disagree.
fn is_smoke_source(state: BlockState) -> bool {
    state.block().name() == "minecraft:hay_block"
}

/// `BlockItem.getPlacementState` + per-class `getStateForPlacement`:
/// compute the state to write for `ctx`, or `None` when the use fizzles
/// (vanilla returns null → no placement, e.g. face-attached with no
/// support, doors without headroom). `&mut` because
/// `KelpBlock.getStateForPlacement` draws the head's `AGE` from the level's
/// RNG (`GrowingPlantHeadBlock`).
#[inline(always)]
pub fn state_for_placement(server: &mut impl LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    state_for_placement_dyn(server, ctx)
}

/// Non-generic core of [`state_for_placement`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn state_for_placement_dyn(mut server: &mut dyn LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    let server = &mut server;
    let block = ctx.block;
    let me = block.default_state();
    let kind = server.behaviors().kind(block);
    let bname = block.name();
    // `RepeaterBlock.getStateForPlacement` (`RepeaterBlock`).
    if diode::is_diode(me) {
        return Some(diode::state_for_placement(&*server, me, ctx.yaw, ctx.pos));
    }
    // `NoteBlock.getStateForPlacement` (`NoteBlock`): the instrument
    // from the cell above, else below (`setInstrument`).
    if bname == "minecraft:note_block" {
        return Some(crate::note_block::set_instrument(&*server, ctx.pos, me));
    }
    // `CoralBlock.getStateForPlacement` (`CoralBlock`): out of water the
    // placed coral arms its die tick here, before the write's neighbour
    // updates draw theirs; the `setPlacedBy` hook in `place.rs` used to
    // schedule it after the write, swapping the two delays.
    if misc::is_coral_block(bname) {
        misc::coral_block_placed(server, ctx.pos, me);
        return Some(me);
    }
    // `ShelfBlock.getStateForPlacement` (`ShelfBlock`): the facing opposite the placer, POWERED from the signal
    // at `context.getClickedPos()` (the placed cell), and the water from the fluid there.
    if crate::shelf::is_shelf(bname) {
        let powered = redstone::has_neighbor_signal(&*server, ctx.pos);
        let st = set(misc::facing_opposite_place(me, ctx.yaw), "powered", if powered { "true" } else { "false" });
        return Some(waterlog(server, st, ctx.pos));
    }
    // `SlabBlock.getStateForPlacement` (`SlabBlock`): a slab already in the placed cell doubles up and returns
    // directly, so the fluid tail below does not re-waterlog it.
    if matches!(kind, Slab) && at(&*server, ctx.pos).block() == block {
        return Some(set(set(at(&*server, ctx.pos), "type", "double"), "waterlogged", "false"));
    }
    // Wall signs/banners: `WallSignBlock.getStateForPlacement` loops nearest
    // looking dirs, not the furnace opposite-yaw path (`WallSignBlock`).
    if (bname.contains("wall_sign") || bname.ends_with("_wall_banner")) && me.property("facing").is_some()
    {
        return Some(waterlog(
            server,
            attach::wall_sign_place(server, me, ctx.pos, ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face)?,
            ctx.pos,
        ));
    }
    // `CeilingHangingSignBlock.getStateForPlacement` (`CeilingHangingSignBlock`), then its waterlogging.
    if bname.ends_with("_hanging_sign") && !bname.contains("wall") && me.property("attached").is_some() {
        return Some(waterlog(server, place::ceiling_hanging_sign_place(&*server, me, ctx), ctx.pos));
    }
    // `WallSkullBlock.getStateForPlacement` (`WallSkullBlock`): the head faces away from the first replaceable-free side.
    if bname.ends_with("_wall_head") || bname.ends_with("_wall_skull") {
        return place::wall_skull_place(server, me, ctx).map(|st| place::skull_powered(&*server, st, ctx.clicked_pos));
    }
    // `WallHangingSignBlock.getStateForPlacement` (`WallHangingSignBlock`), then its waterlogging.
    if bname.ends_with("_wall_hanging_sign") && me.property("facing").is_some() {
        let st = place::wall_hanging_sign_place(server, me, ctx)?;
        return Some(waterlog(server, st, ctx.pos));
    }
    // `HugeMushroomBlock.getStateForPlacement` (`HugeMushroomBlock`):
    // the six faces open toward non-matching neighbours.
    if misc::is_huge_mushroom(block) {
        return Some(misc::huge_mushroom_place(server, me, ctx.pos));
    }
    // `BigDripleafBlock.getStateForPlacement` (`BigDripleafBlock`)
    // — FACING inherits the dripleaf part below (leaf or stem), else
    // `getHorizontalDirection().getOpposite()`; WATERLOGGED comes from the
    // replaced fluid (`waterlog` below).
    if bname == "minecraft:big_dripleaf" {
        let below = at(server, BlockPos::new(ctx.pos.x, ctx.pos.y - 1, ctx.pos.z));
        let bn = below.block().name();
        let st = if bn == "minecraft:big_dripleaf" || bn == "minecraft:big_dripleaf_stem" {
            match prop(below, "facing") {
                Some(f) => set(me, "facing", f),
                None => me,
            }
        } else {
            misc::facing_opposite_place(me, ctx.yaw)
        };
        return Some(waterlog(server, st, ctx.pos));
    }
    // `CandleBlock.getStateForPlacement` (`CandleBlock`):
    // stacking the same candle item on its own state cycles CANDLES
    // 1→2→3→4 (`state.cycle(CANDLES)`; `canBeReplaced` stops at 4,
    // so the wrap is unreachable). A fresh candle falls to the generic
    // `BelowSturdy` arm + the `waterlog` tail.
    if misc::is_candle_block(block) {
        let cur = at(server, ctx.pos);
        if cur.block() == block {
            let n = prop(cur, "candles").and_then(|c| c.parse::<u32>().ok()).unwrap_or(1);
            return Some(set(cur, "candles", &(n % 4 + 1).to_string()));
        }
    }
    // `SegmentableBlock.getStateForPlacement` (`LeafLitterBlock`, `FlowerBedBlock`):
    // using the same item on an existing cell increments `segment_amount` / `flower_amount`
    // up to 4; a fresh placement faces opposite the placer's horizontal direction.
    if matches!(
        bname,
        "minecraft:leaf_litter" | "minecraft:pink_petals" | "minecraft:wildflowers"
    ) {
        let cur = at(server, ctx.pos);
        let prop_name = if bname == "minecraft:leaf_litter" {
            "segment_amount"
        } else {
            "flower_amount"
        };
        if cur.block() == block {
            let n = prop(cur, prop_name)
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(1);
            return Some(set(cur, prop_name, &n.saturating_add(1).min(4).to_string()));
        }
        return Some(set(
            me,
            "facing",
            dir::name(dir::opposite(dir::from_yaw(ctx.yaw as f64))),
        ));
    }
    // `CocoaBlock.getStateForPlacement` (`CocoaBlock`): the
    // first horizontal `getNearestLookingDirections()` entry whose FACING
    // cell is `#supports_cocoa`; none supports the pod → null (no
    // placement). FACING points AT the support (not the dispenser-style
    // opposite the `FacingNearestOpposite` kind would write).
    if bname == "minecraft:cocoa" {
        for d in dir::ordered_by_nearest(ctx.yaw, ctx.x_rot) {
            if !dir::is_horizontal(d) {
                continue;
            }
            let st = set(me, "facing", dir::name(d));
            if misc::cocoa_survives(server, ctx.pos, st) {
                return Some(st);
            }
        }
        return None;
    }
    // `KelpBlock.getStateForPlacement` (`KelpBlock`) — full water
    // at the place cell or no placement — over
    // `GrowingPlantBlock.getStateForPlacement`
    // (`GrowingPlantBlock`): kelp-family above writes
    // `kelp_plant`, else a head with `AGE = random.nextInt(25)`
    // (`GrowingPlantHeadBlock`).
    if bname == "minecraft:kelp" {
        return misc::kelp_place(server, ctx);
    }
    // `GrowingPlantBlock.getStateForPlacement`
    // (`GrowingPlantBlock`) for the nether vines: a family cell
    // along the growth direction writes the body default, else a head with
    // `AGE = random.nextInt(25)` (`GrowingPlantHeadBlock`).
    if misc::nether_vines(bname).is_some() {
        return misc::nether_vines_place(server, ctx);
    }
    // `GrowingPlantBlock.getStateForPlacement` (`GrowingPlantBlock`)
    // for the cave-vine family: `minecraft:glow_berries` is a
    // `createBlockItemWithCustomItemName(Blocks.CAVE_VINES)` BlockItem
    // (`Items`), so the click places a head under the clicked
    // ceiling (or the body when the cell below already hangs a vine).
    if misc::cave_vines(bname) {
        return misc::cave_vines_place(server, ctx);
    }
    // `MangrovePropaguleBlock.getStateForPlacement`
    // (`MangrovePropaguleBlock`): the placed propagule arrives
    // fully grown (`AGE = 4`).
    if bname == "minecraft:mangrove_propagule" {
        return Some(waterlog(server, misc::propagule_place(me), ctx.pos));
    }
    // `PotentSulfurBlock.getStateForPlacement` (`PotentSulfurBlock`):
    // `validBlockState(defaultBlockState, level, pos)` — the wet-state
    // machine picks `DRY`/`WET`/`DORMANT`/`CONTINUOUS` from the water
    // source above and the cell below.
    if bname == "minecraft:potent_sulfur" {
        return Some(crate::potent_sulfur::valid_block_state(server, me, ctx.pos));
    }
    // `BellBlock.getStateForPlacement` (`BellBlock`): the
    // attachment from the clicked face/walls, FACING = the placer's direction.
    if bname == "minecraft:bell" {
        return bell::placement_state(server, me, ctx.pos, ctx.clicked_face, ctx.yaw);
    }
    // `ChorusPlantBlock.getStateForPlacement` (`ChorusPlantBlock`):
    // the connections come from the neighbours at the placed cell.
    if bname == "minecraft:chorus_plant" {
        return Some(misc::chorus_plant_with_connections(&*server, ctx.pos, me));
    }
    // `MossyCarpetBlock.getStateForPlacement` (`MossyCarpetBlock`): a
    // base carpet drapes its sturdy-backed sides.
    if bname == "minecraft:pale_moss_carpet" {
        return Some(misc::mossy_carpet_place(server, me, ctx.pos));
    }
    // `ShelfMushroomBlock.getStateForPlacement` (`ShelfMushroomBlock`).
    if bname == shelf_mushroom::SHELF_MUSHROOM {
        return shelf_mushroom::placement_state(server, me, ctx.pos, ctx.yaw, ctx.x_rot);
    }
    // `TurtleEggBlock.getStateForPlacement` (`TurtleEggBlock`):
    // the same item on an existing clutch adds one egg (`Math.min(4, EGGS + 1)`).
    if bname == "minecraft:turtle_egg" {
        return Some(turtle_egg::state_for_placement(at(server, ctx.pos), me));
    }
    // `RedstoneLampBlock.getStateForPlacement` (`RedstoneLampBlock`).
    if bname == "minecraft:redstone_lamp" {
        return Some(lamp::placement_state(&*server, me, ctx.pos));
    }
    // `FrogspawnBlock.onPlace` arms the hatch tick from the write; the state
    // itself is the default (one shape, no properties).
    // `VineBlock.getStateForPlacement` (`VineBlock`), see `misc::vine_place`.
    if bname == "minecraft:vine" {
        let dirs = dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face);
        return misc::vine_place(server, ctx.pos, dirs);
    }
    // `MultifaceBlock.getStateForPlacement` (`MultifaceBlock`): the
    // nearest looking direction with a free, attached face; the cell's existing
    // multiface state is extended (`oldState.is(this)`), a water source cell
    // starts waterlogged.
    if crate::multiface::is_multiface(bname) {
        let old = at(server, ctx.pos);
        let dirs = dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face);
        return crate::multiface::placement_state(server, old, ctx.pos, block, dirs);
    }
    // `TripWireHookBlock.getStateForPlacement` (`TripWireHookBlock`): the first
    // horizontal nearest-looking direction whose attachment cell is sturdy toward the hook.
    if tripwire::is_hook(me) {
        for d in dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face) {
            if !dir::is_horizontal(d) {
                continue;
            }
            let st = set(me, "facing", dir::name(dir::opposite(d)));
            if tripwire::hook_survives(server, ctx.pos, st) {
                return Some(st);
            }
        }
        return None;
    }
    // `TripWireBlock.getStateForPlacement` (`TripWireBlock:getStateForPlacement`): the
    // connection flags from the four neighbours; the string has no waterlogged state.
    if tripwire::is_string(me) {
        return Some(tripwire::string_place(&*server, me, ctx.pos));
    }
    // `CrafterBlock.getStateForPlacement` (`CrafterBlock`): ORIENTATION from
    // the nearest looking direction (opposite) and the horizontal direction, TRIGGERED from
    // the neighbour signal at the clicked cell.
    if bname == "minecraft:crafter" {
        let front = dir::opposite(dir::ordered_by_nearest(ctx.yaw, ctx.x_rot)[0]);
        let horizontal = dir::from_yaw(ctx.yaw as f64);
        let top = match front {
            dir::DOWN => dir::opposite(horizontal),
            dir::UP => horizontal,
            _ => dir::UP,
        };
        let st = set(me, "orientation", &format!("{}_{}", dir::name(front), dir::name(top)));
        let triggered = redstone::has_neighbor_signal(&*server, ctx.clicked_pos);
        return Some(set(st, "triggered", if triggered { "true" } else { "false" }));
    }
    // `BaseCoralWallFanBlock.getStateForPlacement` (`BaseCoralWallFanBlock`):
    // the first nearest-looking horizontal direction whose opposite face
    // is supported wins (the wall-torch loop); the generic facing kinds
    // below pick from yaw alone and reject supported placements.
    if misc::is_coral_wall_fan(bname) {
        for d in dir::nearest_looking_dirs(ctx.yaw, ctx.x_rot, ctx.replacing_clicked, ctx.clicked_face) {
            if !dir::is_horizontal(d) {
                continue;
            }
            let st = set(me, "facing", dir::name(dir::opposite(d)));
            if misc::coral_wall_fan_survives(&*server, st, ctx.pos) {
                return Some(waterlog(server, st, ctx.pos));
            }
        }
        return None;
    }
    // `ShulkerBoxBlock.getStateForPlacement` (`ShulkerBoxBlock`): FACING is
    // the clicked face (the box opens toward the clicked side), not a
    // look direction — the oracle's shulker facings track the face.
    if crate::shulker::is_shulker_box(bname) {
        return Some(set(me, "facing", dir::name(ctx.clicked_face)));
    }
    // `CampfireBlock.getStateForPlacement` (`CampfireBlock`): FACING is the
    // placer's horizontal direction, SIGNAL_FIRE comes from the smoke source
    // below the placed cell, WATERLOGGED from the fluid at the placed cell,
    // and a waterlogged campfire is placed unlit.
    if matches!(bname, "minecraft:campfire" | "minecraft:soul_campfire") {
        let below = at(server, BlockPos::new(ctx.pos.x, ctx.pos.y - 1, ctx.pos.z));
        let st = misc::facing_player_place(me, ctx.yaw);
        let st = set(st, "signal_fire", if is_smoke_source(below) { "true" } else { "false" });
        let st = waterlog(server, st, ctx.pos);
        let lit = prop(st, "waterlogged") != Some("true");
        return Some(set(st, "lit", if lit { "true" } else { "false" }));
    }
    let st = match kind {
        Liquid | Fire | NetherPortal => return None,
        // `AnvilBlock.getStateForPlacement` (`AnvilBlock`): `getHorizontalDirection().getClockWise()`. Anvils are
        // falling blocks, so they reach this arm rather than a facing kind.
        Falling if FACING_CW_NAMES.contains(&bname) => misc::facing_cw_place(me, ctx.yaw),
        Falling | Brushable => me,
        // `ConcretePowderBlock.getStateForPlacement`
        // (`ConcretePowderBlock`): the powder hardens on placement
        // when liquid already touches the spot.
        ConcretePowder => misc::concrete_powder_place(server, ctx.pos, me),
        // `SpeleothemBlock.getStateForPlacement`
        // (`SpeleothemBlock`): tip direction + thickness, or no
        // placement when neither vertical direction is supported.
        Speleothem => dripstone::speleothem_place(server, me, ctx)?,
        Axis => misc::axis_place(me, ctx.clicked_face),
        FacingOpposite => {
            let st = misc::facing_opposite_place(me, ctx.yaw);
            if misc::is_chest_family(block.name()) {
                // `ChestBlock.getStateForPlacement` (`ChestBlock`), then
                // `CopperChestBlock.getStateForPlacement` (`CopperChestBlock`).
                let st = misc::chest_place(server, st, ctx.pos, ctx.clicked_face, ctx.secondary_use);
                misc::copper_chest_least_oxidized(server, st, ctx.pos)
            } else {
                st
            }
        }
        FacingNearestOpposite => {
            if block.name() == "minecraft:observer" {
                misc::facing_nearest_direct_place(me, ctx.yaw, ctx.x_rot)
            } else if block.name() == "minecraft:hopper" {
                misc::hopper_place(me, ctx.clicked_face)
            } else {
                misc::facing_nearest_place(me, ctx.yaw, ctx.x_rot)
            }
        }
        FacingPlayer => misc::facing_player_place(me, ctx.yaw),
        Stair => misc::stair_place(server, me, ctx.pos, ctx.yaw, ctx.clicked_face, ctx.cursor.1 + ctx.clicked_pos.y as f64),
        Slab => misc::slab_place(server, me, ctx.pos, ctx.clicked_face, ctx.cursor.1 + ctx.clicked_pos.y as f64),
        Fence | Bars => connect::fence_state(server, me, ctx.pos),
        Wall => connect::wall_state(server, me, ctx.pos),
        FenceGate => connect::gate_state(server, me, ctx.pos, ctx.yaw),
        Door => {
            // `DoorBlock`: needs replaceable headroom above.
            let above = BlockPos::new(ctx.pos.x, ctx.pos.y + 1, ctx.pos.z);
            if !at(server, above).is_air() && !at(server, above).physics().replaceable {
                return None;
            }
            attach::door_place(
                server,
                me,
                ctx.pos,
                ctx.yaw,
                ctx.cursor.0 + ctx.clicked_pos.x as f64,
                ctx.cursor.2 + ctx.clicked_pos.z as f64,
            )?
        }
        Trapdoor => {
            let st = attach::trapdoor_place(
                me,
                ctx.yaw,
                ctx.clicked_face,
                ctx.replacing_clicked,
                ctx.cursor.1 + ctx.clicked_pos.y as f64,
                ctx.pos.y,
            )?;
            // `TrapDoorBlock.getStateForPlacement` (`TrapDoorBlock`): `context.getClickedPos()` is the cell the
            // trapdoor goes into (`BlockPlaceContext`), so a signal at that cell opens and powers it.
            if redstone::has_neighbor_signal(&*server, ctx.pos) {
                set(set(st, "open", "true"), "powered", "true")
            } else {
                st
            }
        }
        FaceAttached => attach::face_place(
            server,
            me,
            ctx.pos,
            ctx.yaw,
            ctx.x_rot,
            ctx.replacing_clicked,
            ctx.clicked_face,
        )?,
        Torch => {
            // Only the wall variants have a facing. The item tries both
            // variants in look order, even when the clicked face has no support.
            if prop(me, "facing").is_some() {
                attach::wall_torch_place(
                    server,
                    me,
                    ctx.pos,
                    ctx.yaw,
                    ctx.x_rot,
                    ctx.replacing_clicked,
                    ctx.clicked_face,
                )?
            } else {
                me
            }
        }
        Ladder => attach::ladder_place(
            server,
            me,
            ctx.pos,
            ctx.yaw,
            ctx.x_rot,
            ctx.replacing_clicked,
            ctx.clicked_face,
        )?,
        Snow => {
            let clicked_state = at(server, ctx.clicked_pos);
            match attach::snow_place(clicked_state, ctx.replacing_clicked, ctx.clicked_face) {
                Some(stacked) => return Some(waterlog(server, stacked, ctx.pos)),
                None => set(me, "layers", "1"),
            }
        }
        Leaf => leaves::leaf_place(server, me, ctx.pos),
        Tnt => me,
        // `RotatedPillarBlock.getStateForPlacement`: muddy mangrove roots (`Blocks`) are a pillar; their soil
        // survival is the `Soil` route's, so only the placement differs.
        Soil if block.name() == "minecraft:muddy_mangrove_roots" => misc::axis_place(me, ctx.clicked_face),
        Soil => grow::soil_place(server, me, ctx.pos),
        // `BaseRailBlock.getStateForPlacement` (`BaseRailBlock`): the shape follows
        // the placer's horizontal direction; the `waterlog` tail below covers WATERLOGGED.
        Rail => {
            let horizontal = dir::from_yaw(ctx.yaw as f64);
            let shape = if matches!(horizontal, dir::EAST | dir::WEST) { "east_west" } else { "north_south" };
            set(me, "shape", shape)
        }
        Cobweb => me,
        BelowSturdy => {
            // `BambooStalkBlock.getStateForPlacement`
            // (`BambooStalkBlock`) — name-keyed over the
            // `BelowSturdy` default (`me`).
            if ctx.block.name() == "minecraft:bamboo" {
                misc::bamboo_stalk_place(server, me, ctx)?
            } else if ctx.block.name() == "minecraft:sea_pickle" {
                // `SeaPickleBlock.getStateForPlacement` (`SeaPickleBlock`):
                // stacking onto an existing clutch cycles PICKLES toward 4
                // in place (`can_be_replaced` admits the same-cell click).
                let cur = at(&*server, ctx.pos);
                if cur.block() == block {
                    let n: u32 = prop(cur, "pickles").and_then(|v| v.parse().ok()).unwrap_or(1);
                    set(cur, "pickles", &(n + 1).min(4).to_string())
                } else {
                    me
                }
            } else {
                me
            }
        }
        HangOrSit => misc::hang_sit_place(server, me, ctx.pos)?,
        // `HangingRootsBlock.getStateForPlacement`/`SporeBlossomBlock`'s
        // inherited `BlockBehaviour.getStateForPlacement` — both are plain
        // states; `HangingRootsBlock` adds only WATERLOGGED, which the
        // placement `waterlog` pass at the end of this function covers.
        CeilingAttached => me,
        Scaffold => misc::scaffold_place(server, me, ctx.pos),
        Rod => {
            if block.name().ends_with("_lightning_rod") {
                misc::rod_place(server, me, ctx.pos, ctx.clicked_face)
            } else {
                misc::cluster_place(me, ctx.clicked_face)
            }
        }
        Cluster => misc::cluster_place(me, ctx.clicked_face),
        RedstoneWire => redstone_wire::state_for_placement(&*server, ctx.pos, me),
        Rot16 => {
            // Standing signs/banners: `convertToSegment(yaw + 180)`
            // (`StandingSignBlock`, `BannerBlock`). Skulls
            // use yaw only (`SkullBlock`).
            if me.property("rotation").is_some()
                && (bname.ends_with("_sign") || bname.ends_with("_banner"))
                && !bname.contains("wall")
            {
                set(me, "rotation", place::rotation_segment(ctx.yaw + 180.0))
            } else {
                misc::rot16_place(me, ctx.yaw as f64, ctx.clicked_face)
            }
        }
        Plain => me,
    };
    let st = if bname.ends_with("_head") || bname.ends_with("_skull") {
        place::skull_powered(&*server, st, ctx.clicked_pos)
    } else {
        st
    };
    Some(waterlog(server, st, ctx.pos))
}

/// Generic `BlockState.canSurvive` dispatch (vanilla per-class
/// `canSurvive`): support pops for attached blocks, half-pair checks for
/// doors, soil/path rules, rails, fire delegation; stairs/slabs/leaves and
/// everything unlisted always survive.
#[inline(always)]
pub fn can_survive_state(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    can_survive_state_dyn(server, state, pos)
}

/// Non-generic core of [`can_survive_state`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn can_survive_state_dyn(server: &dyn crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let server = &crate::access::ReadShape::new(server);
    // `DiodeBlock.canSurvive` (`DiodeBlock`).
    if diode::is_diode(state) {
        return diode::can_survive(server, pos);
    }
    // `HangingMossBlock.canSurvive` (`HangingMossBlock`).
    if state.block().name() == hanging_moss::PALE_HANGING_MOSS {
        return hanging_moss::can_stay(server, pos);
    }
    // `BellBlock.canSurvive` (`BellBlock`).
    if state.block().name() == "minecraft:bell" {
        return bell::can_survive(server, state, pos);
    }
    // `ShelfMushroomBlock.canSurvive` (`ShelfMushroomBlock`).
    if state.block().name() == shelf_mushroom::SHELF_MUSHROOM {
        return shelf_mushroom::can_survive(server, state, pos);
    }
    // `MultifaceBlock.canSurvive` (`MultifaceBlock`): at least one
    // face set, every set face still attached.
    if crate::multiface::is_multiface(state.block().name()) {
        return crate::multiface::can_survive(server, state, pos);
    }
    // `AttachedStemBlock.mayPlaceOn` (`AttachedStemBlock`) over
    // `VegetationBlock.canSurvive` (`VegetationBlock`) — name-keyed,
    // the stems share the `FacingOpposite` placement kind.
    if let Some((_, _, support)) = misc::attached_stem(state.block().name()) {
        return misc::attached_stem_survives(server, pos, support);
    }
    // `StemBlock.mayPlaceOn` (`StemBlock`) over
    // `VegetationBlock.canSurvive` (`VegetationBlock`) — the
    // free stems share the `BelowSturdy` vegetation placement.
    if let Some((_, _, _, support, _)) = misc::stem(state.block().name()) {
        return misc::stem_survives(server, pos, support);
    }
    // `BambooSaplingBlock.canSurvive` (`BambooSaplingBlock`) —
    // name-keyed, the sapling is `Plain` by property shape.
    if state.block().name() == "minecraft:bamboo_sapling" {
        return misc::bamboo_sapling_survives(server, pos);
    }
    // `AzaleaBlock.mayPlaceOn` (`AzaleaBlock`) — name-keyed, the
    // azaleas classify `BelowSturdy` like the other vegetation.
    if matches!(state.block().name(), "minecraft:azalea" | "minecraft:flowering_azalea") {
        return misc::azalea_survives(server, pos);
    }
    // `VegetationBlock.canSurvive`/`mayPlaceOn` (`VegetationBlock,
    // 44-47`) for the `SaplingBlock` class — `supports_vegetation` below,
    // name-keyed (saplings classify `BelowSturdy`).
    if misc::is_sapling(state.block().name()) {
        return misc::sapling_survives(server, pos);
    }
    // `SweetBerryBushBlock.canSurvive` over the same
    // `VegetationBlock.mayPlaceOn` (`SweetBerryBushBlock` extends
    // `VegetationBlock`) — name-keyed, the bush classifies `BelowSturdy`.
    if state.block().name() == "minecraft:sweet_berry_bush" {
        return misc::sweet_berry_survives(server, pos);
    }
    // `FlowerBlock` extends `VegetationBlock` (`FlowerBlock`) —
    // `mayPlaceOn` = `supports_vegetation`, name-keyed over the
    // `BelowSturdy` approximation the raw list leaves behind.
    if misc::is_flower(state.block().name()) {
        return misc::flower_survives(server, pos);
    }
    // `WitherRoseBlock.mayPlaceOn` (`WitherRoseBlock`) — the
    // `supports_wither_rose` soil tag (broader than the flowers').
    if state.block().name() == "minecraft:wither_rose" {
        return misc::wither_rose_survives(server, pos);
    }
    // `MushroomBlock.canSurvive` (`MushroomBlock`) — name-keyed,
    // the mushrooms classify `BelowSturdy`.
    if misc::is_mushroom(state.block().name()) {
        return misc::mushroom_survives(server, pos);
    }
    // `CropBlock.canSurvive` (`CropBlock`) — name-keyed, the
    // crops classify `BelowSturdy` like the other vegetation.
    if misc::crop(state.block().name()).is_some() {
        return misc::crop_survives(server, pos);
    }
    // `NetherWartBlock.mayPlaceOn` (`NetherWartBlock`) over
    // `VegetationBlock.canSurvive` (`VegetationBlock`).
    if state.block().name() == "minecraft:nether_wart" {
        return misc::nether_wart_survives(server, pos);
    }
    // `MangrovePropaguleBlock.canSurvive` (`MangrovePropaguleBlock`)
    // — hanging over the leaves above, standing over `mayPlaceOn` below.
    if state.block().name() == "minecraft:mangrove_propagule" {
        return misc::propagule_survives(server, state, pos);
    }
    // `PitcherCropBlock.canSurvive` (`PitcherCropBlock`) over
    // `mayPlaceOn` + `DoublePlantBlock.canSurvive`
    // (`DoublePlantBlock`).
    if state.block().name() == "minecraft:pitcher_crop" {
        return misc::pitcher_survives(server, pos, state);
    }
    // Signs and banners. `StandingSignBlock.canSurvive` (`StandingSignBlock`) and `BannerBlock.canSurvive`
    // (`BannerBlock`): the block below is solid.
    if misc::is_standing_banner_or_sign(state.block().name()) {
        return at(server, BlockPos::new(pos.x, pos.y - 1, pos.z)).physics().solid;
    }
    // `WallSignBlock.canSurvive` (`WallSignBlock`) and `WallBannerBlock.canSurvive` (`WallBannerBlock`):
    // the block behind the face (opposite FACING) is solid.
    let name = state.block().name();
    if name.ends_with("_wall_sign") || name.ends_with("_wall_banner") {
        let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
        return at(server, connect::offset(pos, dir::opposite(facing))).physics().solid;
    }
    // `CeilingHangingSignBlock.canSurvive` (`CeilingHangingSignBlock`): the centre of the block above is sturdy
    // on its DOWN face. A wall hanging sign has no `canSurvive` override (`WallHangingSignBlock`), so it always stays.
    if name.ends_with("_hanging_sign") && !name.contains("wall") {
        return sturdy_center(server, BlockPos::new(pos.x, pos.y + 1, pos.z), dir::DOWN);
    }
    // `BaseCoralWallFanBlock.canSurvive` (`BaseCoralWallFanBlock`).
    if misc::is_coral_wall_fan(state.block().name()) {
        return misc::coral_wall_fan_survives(server, state, pos);
    }
    // `BaseCoralPlantTypeBlock.canSurvive` (`BaseCoralPlantTypeBlock`)
    // — name-keyed, the dead corals are `Plain` by property shape and the
    // live plants and fans share the same class base.
    if misc::is_dead_coral(state.block().name()) || misc::is_live_coral_plant_type(state.block().name()) {
        return misc::coral_survives(server, pos);
    }
    // `ChorusPlantBlock.canSurvive` (`ChorusPlantBlock`).
    if state.block().name() == "minecraft:chorus_plant" {
        return misc::chorus_plant_survives(server, pos);
    }
    // `CocoaBlock.canSurvive` (`CocoaBlock`): the FACING cell
    // must be `#supports_cocoa`.
    if state.block().name() == "minecraft:cocoa" {
        return misc::cocoa_survives(server, pos, state);
    }
    // `BambooStalkBlock.canSurvive` (`BambooStalkBlock`) —
    // same `supports_bamboo` rule as the sapling (`BambooSaplingBlock`).
    if state.block().name() == "minecraft:bamboo" {
        return misc::bamboo_sapling_survives(server, pos);
    }
    // `CactusBlock.canSurvive` (`CactusBlock`) — name-keyed; the
    // cactus classifies `BelowSturdy` but checks side clearance too.
    if state.block().name() == "minecraft:cactus" {
        return misc::cactus_survives(server, pos);
    }
    // `SugarCaneBlock.canSurvive` (`SugarCaneBlock`) —
    // name-keyed; the cane classifies `BelowSturdy`.
    if state.block().name() == "minecraft:sugar_cane" {
        return misc::sugar_cane_survives(server, pos);
    }
    // `CakeBlock.canSurvive` (`CakeBlock`) — name-keyed; the
    // cake classifies `Plain`.
    if state.block().name() == "minecraft:cake" {
        return misc::cake_survives(server, pos);
    }
    // `CactusFlowerBlock.mayPlaceOn` (`CactusFlowerBlock`) over
    // `VegetationBlock.canSurvive` (`VegetationBlock`) —
    // name-keyed; the flower classifies `BelowSturdy` but takes CENTER
    // support or the `#support_override_cactus_flower` soil tag.
    if state.block().name() == "minecraft:cactus_flower" {
        return misc::cactus_flower_survives(server, pos);
    }
    // `BubbleColumnBlock.canSurvive` (`BubbleColumnBlock`) —
    // name-keyed; the column classifies `Plain`.
    if state.block().name() == "minecraft:bubble_column" {
        return crate::fluid::bubble_column_survives(server, pos);
    }
    // `BigDripleafBlock.canSurvive` (`BigDripleafBlock`) —
    // name-keyed; the leaf classifies by its facing property.
    if state.block().name() == "minecraft:big_dripleaf" {
        return misc::big_dripleaf_survives(server, pos);
    }
    // `BigDripleafStemBlock.canSurvive` (`BigDripleafStemBlock`).
    if state.block().name() == "minecraft:big_dripleaf_stem" {
        return misc::big_dripleaf_stem_survives(server, pos);
    }
    // `CandleBlock.canSurvive` (`CandleBlock`):
    // `Block.canSupportCenter(level, pos.below(), Direction.UP)` — the
    // CENTER support, not the `BelowSturdy` FULL default. Placement-time
    // only: vanilla `CandleBlock.updateShape` never pops a floating candle.
    if misc::is_candle_block(state.block()) {
        return sturdy_center(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP);
    }
    // `CandleCakeBlock.canSurvive` (`CandleCakeBlock`):
    // `pos.below().isSolid()` — the same rule as `CakeBlock.canSurvive`.
    if misc::is_candle_cake(state.block()) {
        return misc::cake_survives(server, pos);
    }
    // `VineBlock.canSurvive` (`VineBlock`): some face still has a support.
    if state.block().name() == "minecraft:vine" {
        return misc::vine_survives(server, pos, state);
    }
    // `ChorusFlowerBlock.canSurvive` (`ChorusFlowerBlock`) —
    // name-keyed; the flower classifies `Rod` but has no facing property.
    if state.block().name() == "minecraft:chorus_flower" {
        return misc::chorus_flower_survives(server, pos);
    }
    // `SmallDripleafBlock.canSurvive` (`SmallDripleafBlock`): the block
    // below is in `#supports_small_dripleaf`.
    if state.block().name() == "minecraft:small_dripleaf" {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        return mc_data::tags::block_contains("minecraft:supports_small_dripleaf", at(server, below).block().0);
    }
    // `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`) with
    // the cave-vine DOWN growth axis — the ceiling attach replaces the
    // `BelowSturdy` below-support default the vines classify under.
    if matches!(state.block().name(), "minecraft:cave_vines" | "minecraft:cave_vines_plant") {
        return misc::cave_vines_survive(server, pos);
    }
    // `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`) with
    // the kelp UP growth axis and `canAttachTo` (`KelpBlock`,
    // `KelpPlantBlock`): below must be kelp-family or present a
    // sturdy UP face, and never `#cannot_support_kelp`.
    if matches!(state.block().name(), "minecraft:kelp" | "minecraft:kelp_plant") {
        return misc::kelp_survive(server, pos);
    }
    // `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`) for
    // the nether vines (`TwistingVines*` UP, `WeepingVines*` DOWN).
    if let Some((head, body, growth_dir)) = misc::nether_vines(state.block().name()) {
        return misc::nether_vines_survive(server, pos, head, body, growth_dir);
    }
    // `CarpetBlock.canSurvive` (`CarpetBlock`) — wool and moss
    // carpets classify `BelowSturdy`, but any non-air block below holds them.
    if misc::is_carpet(state.block()) {
        return misc::carpet_survives(server, pos);
    }
    // `MossyCarpetBlock.canSurvive` (`MossyCarpetBlock`).
    if state.block().name() == "minecraft:pale_moss_carpet" {
        return misc::mossy_carpet_survives(server, pos, state);
    }
    // `BasePressurePlateBlock.canSurvive` (`BasePressurePlateBlock`).
    if misc::is_pressure_plate(state.block()) {
        return misc::pressure_plate_survives(server, pos);
    }
    // `TripWireHookBlock.canSurvive` (`TripWireHookBlock`).
    if tripwire::is_hook(state) {
        return tripwire::hook_survives(server, pos, state);
    }
    match crate::access::ShapeContext::behaviors(server).kind(state.block()) {
        Liquid => true,
        Fire => crate::fire::can_survive(server, state, pos),
        Torch => match prop(state, "facing") {
            None => attach::torch_survives(server, pos),
            Some(f) => attach::wall_torch_survives(
                server,
                pos,
                dir::from_name(f).unwrap_or(dir::NORTH),
            ),
        },
        FaceAttached => attach::face_survives(server, pos, state),
        Ladder => attach::ladder_survives(
            server,
            pos,
            prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH),
        ),
        Snow => attach::snow_survives(server, pos),
        Door => {
            if prop(state, "half") == Some("upper") {
                let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
                let b = at(server, below);
                b.block().is_in_tag("minecraft:doors") && prop(b, "half") == Some("lower")
            } else {
                attach::door_survives(server, pos)
            }
        }
        Soil => {
            let name = state.block().name();
            if name == "minecraft:farmland" || name == "minecraft:dirt_path" {
                grow::soil_survives(server, state, pos)
            } else {
                true
            }
        }
        Rail => grow::rail_survives(server, pos),
        BelowSturdy => {
            let name = state.block().name();
            if name == "minecraft:frogspawn" {
                // `FrogspawnBlock.canSurvive` over `mayPlaceOn`.
                frogspawn::can_survive(server, pos)
            } else if name == "minecraft:lily_pad" {
                place::lily_survives(server, pos)
            } else if name == "minecraft:tall_seagrass" {
                misc::tall_seagrass_survives(server, state, pos)
            } else if double_plant_name(name) {
                misc::double_plant_survives(server, pos, state)
            } else if tall_grass_name(name) {
                misc::sapling_survives(server, pos)
            } else {
                grow::below_sturdy_survives(server, state, pos)
            }
        }
        CeilingAttached => {
            let name = state.block().name();
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            if name == "minecraft:spore_blossom" {
                // `SporeBlossomBlock.canSurvive`: CENTER support above and
                // `!level.isWaterAt(pos)`.
                sturdy(server, above, dir::DOWN) && !is_water_fluid(server, pos)
            } else {
                // `HangingRootsBlock.canSurvive`: `isFaceSturdy(above, DOWN)`.
                sturdy(server, above, dir::DOWN)
            }
        }
        HangOrSit => {
            if state.property("hanging").is_some() {
                // `LanternBlock.canSurvive` (`LanternBlock`): the centre column of the cell the lantern hangs from
                // (above) or stands on (below), not a full face.
                let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
                let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
                if prop(state, "hanging") == Some("true") {
                    can_support_center(server, above, dir::DOWN)
                } else {
                    can_support_center(server, below, dir::UP)
                }
            } else if state.property("attachment").is_some() {
                match prop(state, "attachment") {
                    Some("ceiling") => {
                        sturdy(server, BlockPos::new(pos.x, pos.y + 1, pos.z), dir::DOWN)
                    }
                    _ => sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP),
                }
            } else {
                true
            }
        }
        Cluster => misc::cluster_survives(server, pos, state),
        RedstoneWire => redstone_wire::can_survive(server, pos),
        // `RodBlock` (`RodBlock`) has no `canSurvive` override — end and
        // lightning rods never pop, support or not (the chorus flower's
        // name-keyed arm above handles its own rule).
        Rod => true,
        // `SpeleothemBlock.canSurvive` (`SpeleothemBlock`).
        Speleothem => dripstone::speleothem_survives(server, state, pos),
        _ => true,
    }
}

/// `onPlace` half of `on_state_replaced` (LevelChunk runs
/// `state.onPlace` unless flag 512 — the caller filters that bit).
/// Schedules falling/leaf/soil/scaffold reticks and TNT ignition checks;
/// liquids + fire forward to the sibling-owned modules.
#[inline(always)]
pub fn on_state_replaced(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState, new: BlockState) {
    on_state_replaced_dyn(server, pos, old, new);
}

/// Non-generic core of [`on_state_replaced`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn on_state_replaced_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, old: BlockState, new: BlockState) {
    let server = &mut server;
    // `TripWireBlock.onPlace` (`TripWireBlock:onPlace`): a new string updates its hooks.
    if old.block() != new.block() && tripwire::is_string(new) {
        tripwire::string_on_place(server, pos, new);
    }
    // `ComposterBlock.onPlace` (`ComposterBlock`) and
    // `CoralFanBlock.onPlace` (`CoralFanBlock`) run on every
    // write, the same block included (LevelChunk gates only
    // on flag 512), so they sit above the same-block early return.
    if new.block().name() == "minecraft:composter" && misc::composter_level(new) == 7 {
        schedule_tick(server, pos, new.block(), 20);
    }
    if misc::is_live_coral_plant_type(new.block().name()) || misc::is_live_coral_wall_fan(new.block().name()) {
        misc::coral_plant_on_place(server, pos, new);
    }
    // `FrostedIceBlock.onPlace` (`FrostedIceBlock`) — every write
    // arms the delay-`60..=120` melt tick (the block is never left idle).
    if new.block().name() == "minecraft:frosted_ice" {
        misc::frosted_ice_on_place(server, pos, new);
    }
    // `FrogspawnBlock.onPlace` (`FrogspawnBlock`) — every write arms
    // `getFrogspawnHatchDelay` (`nextInt(3600, 12000)`).
    if new.block().name() == "minecraft:frogspawn" {
        frogspawn::on_place(server, pos);
    }
    // `SnifferEggBlock.onPlace` (`SnifferEggBlock`) — every write
    // (the hatch step's own `setBlock(…, 2)` included) arms the boosted or
    // regular `hatchTime / 3 + rand(300)` crack.
    if new.block().name() == "minecraft:sniffer_egg" {
        sniffer_egg::on_place(server, pos, new);
    }
    // `TurtleEggBlock.onPlace` (`TurtleEggBlock`): the sand
    // sparkle. Fires on every write, like `SnifferEggBlock.onPlace`.
    if new.block().name() == "minecraft:turtle_egg" {
        turtle_egg::on_place(server, pos);
    }
    // `PotentSulfurBlock.onPlace` (`PotentSulfurBlock`) —
    // every write landing in `ERUPTING`/`CONTINUOUS` fires the block event,
    // the start sound and the `BLOCK_ACTIVATE` game event.
    if new.block().name() == "minecraft:potent_sulfur" {
        crate::potent_sulfur::on_place(server, pos, new);
    }
    // `ShelfBlock.onPlace` (`ShelfBlock`): every write, the
    // powered chain joins or the unpowered shelf cuts its links.
    if crate::shelf::is_shelf(new.block().name()) {
        crate::shelf::on_place(server, pos, new, old);
    }
    // `ScaffoldingBlock.onPlace` (`ScaffoldingBlock`) and `FallingBlock.onPlace` (`FallingBlock`)
    // run on every write, the same block included: `LevelChunk.setBlockState` skips only an identical state and gates
    // `onPlace` on flag 512 alone (`LevelChunk`). A scaffold rewritten with a new distance re-arms its tick.
    match server.behaviors().kind(new.block()) {
        // `ConcretePowderBlock extends FallingBlock`, so its `onPlace`
        // schedules the same delay-2 fall/solidify tick as every falling
        // block (its own `Kind` must not skip the arm).
        Falling | Brushable | ConcretePowder => {
            schedule_tick(server, pos, new.block(), falling::delay_after_place(new.block()))
        }
        Scaffold => schedule_tick(server, pos, new.block(), 1),
        _ => {}
    }
    if old.block() == new.block() {
        return;
    }
    // `SpongeBlock.onPlace` (`SpongeBlock`) —
    // `tryAbsorbWater` on the first placement only (the same-block gate
    // above is vanilla's `!oldState.is(state.getBlock())`).
    if new.block().name() == "minecraft:sponge" {
        misc::sponge_try_absorb(server, pos);
    }
    // `WetSpongeBlock.onPlace` (`WetSpongeBlock`) — a wet
    // sponge placed where `EnvironmentAttributes.WATER_EVAPORATES` (the
    // nether) dries to a sponge at once; its `setBlock(sponge, 3)` re-enters
    // here into `SpongeBlock.onPlace` exactly like vanilla.
    if new.block().name() == "minecraft:wet_sponge" {
        misc::wet_sponge_on_place(server, pos);
    }
    // `CopperBulbBlock.onPlace` (`CopperBulbBlock`): a bulb whose block
    // changed resolves LIT/POWERED against its neighbours.
    if old.block().name() != new.block().name() && new.block().name().ends_with("copper_bulb") {
        redstone::copper_bulb_check_and_flip(server, pos, new);
    }
    match server.behaviors().kind(new.block()) {
        Liquid => crate::fluid::on_place(server, pos, new),
        Fire => {
            if new.block().name() == "minecraft:fire" {
                crate::fire::on_place(server, pos, new);
            }
        }
        Tnt => misc::tnt_on_place(server, pos, old),
        Soil => {
            let name = new.block().name();
            if (name == "minecraft:farmland" || name == "minecraft:dirt_path")
                && !grow::soil_survives(server, new, pos)
            {
                schedule_tick(server, pos, new.block(), 1);
            }
        }
        // `BaseRailBlock.onPlace` (`BaseRailBlock`) — resolve
        // the fresh rail's shape against its neighbours (`RailState.place`
        // with `first=true` always writes back).
        Rail => rails::on_place_dyn(*server, pos, new),
        _ => {}
    }
}

/// `Block.neighborChanged` dispatch — the per-neighbor body of
/// `update_neighbors_at` (`NeighborUpdater.executeUpdate` →
/// `handleNeighborChanged`). Liquids + TNT check their hooks; falling
/// re-schedules. A door's missing other half is a shape update (`door_shape`),
/// never a neighbour change: `DoorBlock.neighborChanged` only drives `POWERED`.
#[inline(always)]
pub fn on_neighbor_changed(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    // `neighborPos` of `neighborChanged` (the changed neighbour). No branch reads it now: doors take the shape pass only.
    neighbor_pos: BlockPos,
    source: Block,
) {
    // O(1) LUT fast-skip before crossing the `dyn LevelAccess` boundary:
    // air and >90% of solid blocks have no `neighborChanged` hook.
    if state.is_air() || server.behaviors().neighbor_route(state.block()) == NeighborRoute::None {
        return;
    }
    on_neighbor_changed_dyn(server, pos, state, neighbor_pos, source);
}

/// Non-generic core of [`on_neighbor_changed`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn on_neighbor_changed_dyn(
    mut server: &mut dyn LevelAccess,
    pos: BlockPos,
    state: BlockState,
    _neighbor_pos: BlockPos,
    source: Block,
) {
    let route = crate::access::ShapeContext::behaviors(server).neighbor_route(state.block());
    if route == NeighborRoute::None {
        return;
    }
    let server = &mut server;
    match route {
        NeighborRoute::None => {}
        NeighborRoute::RedstoneWire => redstone_wire_power::neighbor_changed(server, pos, state),
        NeighborRoute::Hopper => check_hopper_powered(server, pos, state),
        NeighborRoute::Jukebox => {
            let next = jukebox_shape(&*server, pos, state);
            if next != state {
                server.set_block(pos, next, crate::update::flags::UPDATE_ALL);
            }
        }
        NeighborRoute::Diode => diode::neighbor_changed(server, pos, state),
        NeighborRoute::Shelf => crate::shelf::neighbor_changed(server, pos, state),
        NeighborRoute::BigDripleaf => misc::big_dripleaf_neighbor_changed(server, pos, state),
        NeighborRoute::FrostedIce => {
            if source == state.block() {
                misc::frosted_ice_neighbor_changed(server, pos);
            }
        }
        NeighborRoute::RedstoneTorch => torch::neighbor_changed(server, pos, state),
        NeighborRoute::CommandBlock => crate::command_block::neighbor_changed(server, pos, state),
        NeighborRoute::Bell => bell::neighbor_changed(server, pos, state),
        NeighborRoute::RedstoneLamp => lamp::neighbor_changed(server, pos, state),
        NeighborRoute::PistonHead => piston::head_neighbor_changed(server, pos, state, source),
        NeighborRoute::PistonBase => piston::check_if_extend(server, pos, state),
        NeighborRoute::Sponge => misc::sponge_try_absorb(server, pos),
        NeighborRoute::Skull => redstone::skull_neighbor_changed(server, pos, state),
        NeighborRoute::NoteBlock => redstone::note_block_neighbor_changed(server, pos, state),
        NeighborRoute::Dispenser => redstone::dispenser_neighbor_changed(server, pos, state),
        NeighborRoute::Crafter => redstone::crafter_neighbor_changed(server, pos, state),
        NeighborRoute::CopperBulb => redstone::copper_bulb_check_and_flip(server, pos, state),
        NeighborRoute::Liquid => crate::fluid::neighbor_changed(server, pos, state),
        NeighborRoute::Tnt => misc::tnt_neighbor_changed(server, pos),
        NeighborRoute::Door => redstone::door_neighbor_changed(server, pos, state, source.name()),
        NeighborRoute::Trapdoor => redstone::trapdoor_neighbor_changed(server, pos, state),
        NeighborRoute::FenceGate => redstone::fence_gate_neighbor_changed(server, pos, state),
        NeighborRoute::Rail => rails::neighbor_changed_dyn(*server, pos, state, source),
    }
}

/// `Block.updateShape` dispatch — the per-block body of
/// `execute_shape_update`. Returns the replacement state (`AIR` pops the
/// block via `updateOrDestroy`). Liquids + fire forward to siblings.
///
/// One table lookup per call: [`BlockBehaviors::shape_route`] holds the
/// handler of every block id, resolved once at boot ([`shape_route_for`]).
#[inline(always)]
pub fn update_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
) -> BlockState {
    update_shape_dyn(server, pos, state, dir_to_neighbor, neighbor_pos, neighbor_state)
}

/// Precomputed 1-bit-per-`BlockState` LUT for states that satisfy
/// `state.block().record().reschedules_water_on_shape && prop(state, "waterlogged") == Some("true")`.
/// Replaces linear property-string scanning on every `update_shape` face call with one bit test.
static WATERLOGGED_RESCHEDULE_BITS: std::sync::LazyLock<Box<[u64]>> =
    std::sync::LazyLock::new(|| {
        let count = BlockState::count();
        let mut bits = vec![0u64; count.div_ceil(64)].into_boxed_slice();
        for id in 0..count {
            let st = BlockState(id as u16);
            if st.block().record().reschedules_water_on_shape
                && prop(st, "waterlogged") == Some("true")
            {
                bits[id >> 6] |= 1u64 << (id & 63);
            }
        }
        bits
    });

#[inline(always)]
pub(crate) fn is_waterlogged_reschedule_state(state: BlockState) -> bool {
    let id = state.0 as usize;
    let bits = &*WATERLOGGED_RESCHEDULE_BITS;
    let w = id >> 6;
    w < bits.len() && (bits[w] & (1u64 << (id & 63))) != 0
}

/// Non-generic core of [`update_shape`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn update_shape_dyn(
    mut server: &mut dyn crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
) -> BlockState {
    let server = &mut server;
    // Every class whose `updateShape` reschedules the water tick when waterlogged (`build.rs`
    // `WATER_RESCHEDULE_CLASSES`: `if (state.getValue(WATERLOGGED)) ticks.scheduleTick(pos, Fluids.WATER, …)` before the
    // super call, e.g. `BaseRailBlock`, `ChestBlock`, `SlabBlock`,
    // `TrapDoorBlock`, `SculkSensorBlock`, `StairBlock`, `FenceBlock`, `IronBarsBlock`, ...).
    if is_waterlogged_reschedule_state(state)
        && !pops_before_water_retick(&**server, pos, state, dir_to_neighbor)
    {
        waterlogged_retick(server, pos, state);
    }
    // Keep the waterlogged tick first. Leaves have no named shape override.
    let route = server.behaviors().shape_route(state.block());
    if route == ShapeRoute::ByKind(Kind::Leaf) {
        return leaves::leaf_shape(server, state, pos, neighbor_state);
    }
    let result = update_shape_route(*server, pos, state, dir_to_neighbor, neighbor_pos, neighbor_state, route);
    // `SeagrassBlock.updateShape` (`SeagrassBlock`): a seagrass that survives the
    // update schedules its water tick, `Fluids.WATER.getTickDelay(level)`.
    if state.block().name() == "minecraft:seagrass" && !result.is_air() {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    result
}

/// Whether this block's vanilla `updateShape` returns air before reaching the waterlogged `scheduleTick(pos, WATER)`, so
/// a popped block schedules no water tick. Pop-first classes: standing signs and banners (DOWN, `!isSolid`,
/// `StandingSignBlock`, `BannerBlock`), wall signs and banners (FACING opposite,
/// `WallSignBlock`), ceiling hanging signs (UP, CENTER, `CeilingHangingSignBlock`), ladders (FACING
/// opposite, `LadderBlock`), live coral wall fans (`CoralWallFanBlock`) and live coral plants and fans
/// (DOWN, `CoralPlantBlock`, `CoralFanBlock`). Wall hanging signs have no `canSurvive` override and
/// never pop; dead wall fans run `BaseCoralWallFanBlock.updateShape`, which ticks first.
fn pops_before_water_retick(server_dyn: &dyn crate::access::ShapeContext, pos: BlockPos, state: BlockState, dir_to_neighbor: u8) -> bool {
    let name = state.block().name();
    // `SeaPickleBlock.updateShape` (`SeaPickleBlock`): `!canSurvive` returns air before the waterlogged
    // `scheduleTick(pos, WATER)`, on any direction.
    if name == "minecraft:sea_pickle" {
        return !can_survive_state_dyn(server_dyn, state, pos);
    }
    let server = &crate::access::ReadShape::new(server_dyn);
    let facing = prop(state, "facing").and_then(dir::from_name);
    if name == "minecraft:ladder" {
        let f = facing.unwrap_or(dir::NORTH);
        return dir_to_neighbor == dir::opposite(f) && !attach::ladder_survives(server, pos, f);
    }
    if name.ends_with("_hanging_sign") {
        if name.contains("wall") {
            return false;
        }
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        return dir_to_neighbor == dir::UP && !sturdy_center(server, above, dir::DOWN);
    }
    if name.ends_with("_wall_sign") || name.ends_with("_wall_banner") {
        return misc::wall_attached_shape(server, state, pos, dir_to_neighbor).is_air();
    }
    if misc::is_standing_banner_or_sign(name) {
        return dir_to_neighbor == dir::DOWN && !at(server, BlockPos::new(pos.x, pos.y - 1, pos.z)).physics().solid;
    }
    if misc::is_live_coral_wall_fan(name) {
        let f = facing.unwrap_or(dir::NORTH);
        return dir_to_neighbor == dir::opposite(f) && !misc::coral_wall_fan_survives(server, state, pos);
    }
    if misc::is_live_coral_plant_type(name) {
        return dir_to_neighbor == dir::DOWN && !misc::coral_survives(server, pos);
    }
    false
}

// Both shape updates and neighbor pulses recheck the container in the
// block above, even when the changed neighbor is on a different face.
fn jukebox_shape(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    let above = server.get_block(BlockPos::new(pos.x, pos.y + 1, pos.z));
    let playlist = above.block().is_in_tag("minecraft:jukebox_containers");
    set(state, "playlist_mode", if playlist { "true" } else { "false" })
}

/// The per-kind shape route behind [`update_shape`].
#[inline(never)]
fn update_shape_route(
    mut server: &mut dyn crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
    route: ShapeRoute,
) -> BlockState {
    let server = &mut server;
    // `RepeaterBlock.updateShape` (`RepeaterBlock`).
    if diode::is_diode(state) {
        return diode::update_shape(&*server, pos, state, dir_to_neighbor, neighbor_pos);
    }
    // `ObserverBlock.updateShape` (`ObserverBlock`).
    if observer::is_observer(state) {
        return observer::update_shape(server, pos, state, dir_to_neighbor);
    }
    // `FrogspawnBlock.updateShape` (`FrogspawnBlock`): air as soon as
    // the cell below stops supporting it.
    if state.block().name() == "minecraft:frogspawn" && !frogspawn::can_survive(server, pos) {
        return BlockState::AIR;
    }
    // `PistonHeadBlock.updateShape`: a head whose base is gone breaks.
    if piston::is_piston_head(state) {
        return piston::head_update_shape(&*server, pos, state, dir_to_neighbor);
    }
    // `CampfireBlock.updateShape` (`CampfireBlock`): a waterlogged campfire reschedules its water tick; the
    // DOWN neighbour sets SIGNAL_FIRE from `isSmokeSource` (a hay block, `CampfireBlock`).
    if matches!(state.block().name(), "minecraft:campfire" | "minecraft:soul_campfire") {
        if prop(state, "waterlogged") == Some("true") {
            let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
            server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
        }
        if dir_to_neighbor == dir::DOWN {
            let smoke = is_smoke_source(neighbor_state);
            return state.with_property("signal_fire", if smoke { "true" } else { "false" }).unwrap_or(state);
        }
        return state;
    }
    // `AbstractBedBlock.updateShape` (`AbstractBedBlock`): the partner direction
    // (`getNeighbourDirection`, `AbstractBedBlock`: foot → FACING, head → opposite FACING)
    // must still hold the other half of the same bed, which copies its OCCUPIED; otherwise air.
    if place::is_bed(state.block()) {
        let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
        let partner_dir = if prop(state, "part") == Some("head") { dir::opposite(facing) } else { facing };
        if dir_to_neighbor == partner_dir {
            let other_half = neighbor_state.block().name() == state.block().name()
                && prop(neighbor_state, "part") != prop(state, "part");
            if other_half {
                let occupied = prop(neighbor_state, "occupied").unwrap_or("false");
                return state.with_property("occupied", occupied).unwrap_or(state);
            }
            return BlockState::AIR;
        }
        return state;
    }
    // `TripWireHookBlock.updateShape` (`TripWireHookBlock`): air when the back
    // support is no longer sturdy. The hook is a plain `Block` (not `FaceAttached`), and its
    // `canSurvive` reads `facing` as the face, which is exactly `attach::face_shape`.
    if tripwire::is_hook(state) {
        return attach::face_shape(server, state, pos, dir_to_neighbor);
    }
    // `TripWireBlock.updateShape` (`TripWireBlock:updateShape`): horizontal neighbours
    // set the connection flags.
    if tripwire::is_string(state) {
        return tripwire::string_shape(state, dir_to_neighbor, neighbor_state);
    }
    match route {
        // `DriedGhastBlock.updateShape` (`DriedGhastBlock`): a
        // waterlogged block reschedules its water tick; the shape is unchanged.
        ShapeRoute::DriedGhast => dried_ghast::update_shape(server, pos, state),
        // `CopperGolemStatueBlock.updateShape`: a waterlogged statue reschedules its water tick.
        ShapeRoute::CopperGolemStatue => copper_golem_statue::update_shape(server, pos, state),
        // `HangingMossBlock.updateShape` (`HangingMossBlock`).
        ShapeRoute::HangingMoss => hanging_moss::update_shape(server, pos, state),
        // `BellBlock.updateShape` (`BellBlock`): the support drop and the wall single/double flips.
        ShapeRoute::Bell => bell::update_shape(server, state, pos, dir_to_neighbor, neighbor_pos, neighbor_state),
        // `ShelfBlock.updateShape` (`ShelfBlock`): a waterlogged
        // shelf reschedules its water tick; the shape is unchanged.
        ShapeRoute::Shelf => crate::shelf::update_shape(server, pos, state),
        ShapeRoute::Jukebox => jukebox_shape(&*server, pos, state),
        // `NoteBlock.updateShape` (`NoteBlock`): a Y-axis neighbour
        // change re-derives the instrument; other faces are the no-op default.
        ShapeRoute::NoteBlock => {
            if dir_to_neighbor == dir::UP || dir_to_neighbor == dir::DOWN {
                crate::note_block::set_instrument(&*server, pos, state)
            } else {
                state
            }
        }
        // `CreakingHeartBlock.updateShape` (`CreakingHeartBlock`):
        // `ticks.scheduleTick(pos, this, 1)`; the state is unchanged.
        ShapeRoute::CreakingHeart => {
            schedule_tick(server, pos, state.block(), 1);
            state
        }
        // `PotentSulfurBlock.updateShape` (`PotentSulfurBlock`):
        // every neighbour change recomputes the wet-state machine, whatever the
        // neighbour is.
        ShapeRoute::Potent => crate::potent_sulfur::valid_block_state(server, state, pos),
        // `MangroveRootsBlock.updateShape` (`MangroveRootsBlock`) and
        // `HeavyCoreBlock.updateShape` (`HeavyCoreBlock`): a waterlogged
        // block reschedules its water tick; the state is otherwise unchanged.
        ShapeRoute::WaterloggedRetick => {
            waterlogged_retick(server, pos, state);
            state
        }
        // `ChestBlock.updateShape` (`ChestBlock`) and
        // `CopperChestBlock.updateShape` (`CopperChestBlock`).
        ShapeRoute::Chest => misc::chest_update_shape(state.block(), state, dir_to_neighbor, neighbor_state),
        // `AttachedStemBlock.updateShape` (`AttachedStemBlock`).
        ShapeRoute::AttachedStem => misc::attached_stem_shape(server, state, pos, dir_to_neighbor, neighbor_state),
        // `BambooSaplingBlock.updateShape` (`BambooSaplingBlock`).
        ShapeRoute::BambooSapling => misc::bamboo_sapling_shape(server, state, pos, dir_to_neighbor, neighbor_state),
        // `VegetationBlock.updateShape` (`VegetationBlock`) over `SaplingBlock`.
        ShapeRoute::Sapling => misc::sapling_shape(server, state, pos),
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `AzaleaBlock.mayPlaceOn` (`AzaleaBlock`).
        ShapeRoute::Azalea => misc::azalea_shape(server, state, pos),
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `CropBlock.canSurvive` (`CropBlock`) — the crop pops on
        // any neighbour direction once it cannot survive.
        ShapeRoute::Crop => misc::crop_shape(server, state, pos),
        // `SugarCaneBlock.updateShape` (`SugarCaneBlock`): the cane
        // extends plain `Block`, so it never pops in `updateShape` — a failed
        // survival check schedules the delay-1 `tick` (
        // `destroyBlock(pos, true)`) instead.
        ShapeRoute::SugarCane => {
            if !misc::sugar_cane_survives(server, pos) {
                schedule_tick(server, pos, state.block(), 1);
            }
            state
        }
        // `VegetationBlock.updateShape` (`VegetationBlock`) with the
        // sweet berry survival rule — the bush pops once it cannot survive.
        ShapeRoute::SweetBerry => misc::sweet_berry_shape(server, state, pos),
        // `VegetationBlock.updateShape` (`VegetationBlock`) for the
        // flowers — air as soon as the soil below leaves.
        ShapeRoute::Flower => misc::flower_shape(server, state, pos),
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `MushroomBlock.canSurvive` (`MushroomBlock`) — the
        // mushroom is air at the shape pass itself, not after a delayed tick.
        ShapeRoute::Mushroom => misc::mushroom_shape(server, state, pos),
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `WitherRoseBlock.mayPlaceOn` (`WitherRoseBlock`).
        ShapeRoute::WitherRose => misc::wither_rose_shape(server, state, pos),
        // `WallBannerBlock.updateShape` (`WallBannerBlock`) and
        // `WallSignBlock.updateShape` (`WallSignBlock`): the
        // wall-side neighbour changed and the cell behind the block is no
        // longer solid.
        ShapeRoute::WallAttached => misc::wall_attached_shape(server, state, pos, dir_to_neighbor),
        // `CeilingHangingSignBlock.canSurvive` (`CeilingHangingSignBlock`): `above.isFaceSturdy(DOWN, CENTER)`.
        ShapeRoute::CeilingHangingSign => {
            let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
            if dir_to_neighbor == dir::UP && !sturdy_center(server, above, dir::DOWN) {
                BlockState::AIR
            } else {
                state
            }
        }
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `StemBlock.mayPlaceOn` (`StemBlock`).
        ShapeRoute::Stem => misc::stem_shape(server, state, pos),
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `NetherWartBlock.mayPlaceOn` (`NetherWartBlock`).
        ShapeRoute::NetherWart => misc::nether_wart_shape(server, state, pos),
        // `MangrovePropaguleBlock.updateShape` (`MangrovePropaguleBlock`).
        ShapeRoute::Propagule => misc::propagule_shape(server, state, pos),
        // `PitcherCropBlock.updateShape` (`PitcherCropBlock`) over
        // `DoublePlantBlock.updateShape` (`DoublePlantBlock`).
        ShapeRoute::Pitcher => misc::pitcher_shape(server, pos, state, dir_to_neighbor, neighbor_state),
        // `VegetationBlock.updateShape` (`VegetationBlock`) with
        // `CactusFlowerBlock.mayPlaceOn` (`CactusFlowerBlock`) —
        // pops on any neighbour direction once the support below is gone (the
        // age-write shape tail of the cactus below must not drop the flower).
        ShapeRoute::CactusFlower => {
            if misc::cactus_flower_survives(server, pos) {
                state
            } else {
                BlockState::AIR
            }
        }
        // `BaseCoralPlantTypeBlock.updateShape`
        // (`BaseCoralPlantTypeBlock`) — name-keyed water retick +
        // DOWN support pop.
        ShapeRoute::DeadCoral => misc::coral_shape(server, state, pos, dir_to_neighbor),
        // `CoralPlantBlock.updateShape` (`CoralPlantBlock`) and
        // `CoralFanBlock.updateShape` (`CoralFanBlock`): the same
        // pop/retick plus the `tryScheduleDieTick` re-arm.
        ShapeRoute::LiveCoralPlant => misc::coral_plant_shape(server, state, pos, dir_to_neighbor),
        // `BaseCoralWallFanBlock.updateShape` (`BaseCoralWallFanBlock`); live fans also re-arm the die tick
        // (`CoralWallFanBlock`).
        ShapeRoute::CoralWallFan => misc::coral_wall_fan_shape(server, state, pos, dir_to_neighbor),
        // `BannerBlock.updateShape` (BannerBlock); the standing sign shares the same DOWN rule.
        ShapeRoute::StandingBannerSign => misc::standing_banner_or_sign_shape(server, state, pos, dir_to_neighbor),
        // `ChorusPlantBlock.updateShape` (`ChorusPlantBlock`).
        ShapeRoute::ChorusPlant => misc::chorus_plant_shape(server, state, pos, dir_to_neighbor, neighbor_state),
        // `CoralBlock.updateShape` (`CoralBlock`): re-arm the die
        // tick only — the state never changes inline.
        ShapeRoute::CoralBlock => misc::coral_block_shape(server, pos, state),
        // `CocoaBlock.updateShape` (`CocoaBlock`): losing the
        // FACING support pops the pod inline.
        ShapeRoute::Cocoa => misc::cocoa_shape(server, pos, state, dir_to_neighbor),
        // `ShelfMushroomBlock.updateShape` (`ShelfMushroomBlock`): losing
        // the FACING support → air.
        ShapeRoute::ShelfMushroom => shelf_mushroom::update_shape(server, state, pos, dir_to_neighbor),
        // `LeafLitterBlock` / `PinkPetalsBlock` / `WildflowersBlock`: `VegetationBlock`
        // any-direction pop via `below_survives` (direct jump without string scans).
        ShapeRoute::LeafLitter => {
            if grow::below_survives(server, pos) {
                state
            } else {
                BlockState::AIR
            }
        }
        // `BambooStalkBlock.updateShape` (`BambooStalkBlock`) —
        // name-keyed: delay-1 support tick + the UP `AGE` cycle.
        ShapeRoute::Bamboo => misc::bamboo_stalk_shape(server, state, pos, dir_to_neighbor, neighbor_state),
        // `CactusBlock.updateShape` (`CactusBlock`): schedule the
        // delay-1 support tick instead of popping inline — the scheduled `tick`
        // destroys it (`tick_scheduled`'s `BelowSturdy` arm).
        ShapeRoute::Cactus => {
            if !misc::cactus_survives(server, pos) {
                schedule_tick(server, pos, state.block(), 1);
            }
            state
        }
        // `CakeBlock.updateShape` (`CakeBlock`): a DOWN support
        // pop (`canSurvive` = `below.isSolid()`).
        ShapeRoute::Cake => {
            if dir_to_neighbor == dir::DOWN && !misc::cake_survives(server, pos) {
                BlockState::AIR
            } else {
                state
            }
        }
        // `BubbleColumnBlock.updateShape` (`BubbleColumnBlock`).
        ShapeRoute::BubbleColumn => {
            crate::fluid::bubble_column_shape(server, pos, dir_to_neighbor, neighbor_state);
            state
        }
        // `BigDripleafBlock.updateShape` (`BigDripleafBlock`).
        ShapeRoute::BigDripleaf => misc::big_dripleaf_shape(server, state, pos, dir_to_neighbor, neighbor_state),
        // `BigDripleafStemBlock.updateShape` (`BigDripleafStemBlock`).
        ShapeRoute::BigDripleafStem => misc::big_dripleaf_stem_shape(server, state, pos, dir_to_neighbor),
        // `CandleBlock.updateShape` (`CandleBlock`): the
        // waterlogged fluid retick only. NO support pop — vanilla candles
        // float once their support is broken (`BlockBehaviour.updateShape`
        // returns `state`; `canSurvive` gates placement only).
        ShapeRoute::Candle => {
            if prop(state, "waterlogged") == Some("true") {
                let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
                server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
            }
            state
        }
        // `CandleCakeBlock.updateShape` (`CandleCakeBlock`): a
        // DOWN support pop (`canSurvive` = `below.isSolid()`).
        ShapeRoute::CandleCake => {
            if dir_to_neighbor == dir::DOWN && !misc::cake_survives(server, pos) {
                BlockState::AIR
            } else {
                state
            }
        }
        // `ChorusFlowerBlock.updateShape` (`ChorusFlowerBlock`):
        // a non-UP neighbour change that breaks `canSurvive` schedules the
        // delay-1 destroy tick — the state is never replaced inline
        // (`super.updateShape` is the identity).
        ShapeRoute::ChorusFlower => {
            if dir_to_neighbor != dir::UP && !misc::chorus_flower_survives(server, pos) {
                schedule_tick(server, pos, state.block(), 1);
            }
            state
        }
        // `GrowingPlantHeadBlock.updateShape` (`GrowingPlantHeadBlock`)
        // and `GrowingPlantBodyBlock.updateShape`
        // (`GrowingPlantBodyBlock`) for the cave-vine pair — the
        // head↔body conversions and the delay-1 destroy tick (the vines
        // classify `BelowSturdy`, whose inline DOWN pop vanilla never runs).
        ShapeRoute::CaveVines => misc::cave_vines_head_shape(server, pos, state, dir_to_neighbor, neighbor_state),
        ShapeRoute::CaveVinesPlant => misc::cave_vines_body_shape(server, pos, state, dir_to_neighbor, neighbor_state),
        // `GrowingPlantHeadBlock.updateShape` (`GrowingPlantHeadBlock`)
        // and `GrowingPlantBodyBlock.updateShape`
        // (`GrowingPlantBodyBlock`) for the kelp pair — the head↔body
        // conversions, the delay-1 destroy tick and the water retick
        // (`scheduleFluidTicks` is true for kelp).
        ShapeRoute::Kelp => misc::kelp_head_shape(server, pos, state, dir_to_neighbor, neighbor_state),
        ShapeRoute::KelpPlant => misc::kelp_body_shape(server, pos, state, dir_to_neighbor, neighbor_state),
        // `GrowingPlantHeadBlock.updateShape` (`GrowingPlantHeadBlock`)
        // and `GrowingPlantBodyBlock.updateShape`
        // (`GrowingPlantBodyBlock`) for the nether vine pair —
        // head↔body conversions and the delay-1 destroy tick, no fluid retick
        // (`scheduleFluidTicks` is false).
        ShapeRoute::NetherVinesHead => {
            misc::nether_vines_head_shape(server, pos, state, dir_to_neighbor, neighbor_state)
        }
        ShapeRoute::NetherVinesBody => {
            misc::nether_vines_body_shape(server, pos, state, dir_to_neighbor, neighbor_state)
        }
        // `CarpetBlock.updateShape` (`CarpetBlock`) and
        // `MossyCarpetBlock.updateShape` (`MossyCarpetBlock`): any
        // neighbour change pops a carpet that `canSurvive` rejects; a
        // base pale moss carpet also recomputes its draped sides.
        ShapeRoute::Carpet => {
            if can_survive_state_dyn(&**server, state, pos) {
                if state.block().name() == "minecraft:pale_moss_carpet"
                    && prop(state, "bottom") == Some("true")
                {
                    misc::mossy_carpet_place(server, state, pos)
                } else {
                    state
                }
            } else {
                BlockState::AIR
            }
        }
        // `MultifaceBlock.updateShape` (MultifaceBlock): the per-face
        // support of the glow lichen and sculk vein, not a below-sturdy pop.
        ShapeRoute::Multiface => {
            crate::sculk_spreader::multiface_shape(server, pos, state, dir_to_neighbor, neighbor_state)
        }
        // `VineBlock.updateShape` (`VineBlock`): the faces are recomputed
        // from their supports; a DOWN update keeps the state (no DOWN face).
        ShapeRoute::Vine => misc::vine_shape(server, pos, state, dir_to_neighbor),
        // `BasePressurePlateBlock.updateShape` (`BasePressurePlateBlock`):
        // a DOWN neighbour change pops a plate that `canSurvive` rejects.
        ShapeRoute::PressurePlate => {
            if dir_to_neighbor == dir::DOWN && !can_survive_state_dyn(&**server, state, pos) {
                BlockState::AIR
            } else {
                state
            }
        }
        // `HugeMushroomBlock.updateShape` (`HugeMushroomBlock`): a
        // same-type neighbour closes the face toward it.
        ShapeRoute::HugeMushroom => misc::huge_mushroom_shape(state, dir_to_neighbor, neighbor_state),
        // `SoulFireBlock.updateShape` — survive only on soul base (`fire.rs`, `update_shape_soul`).
        ShapeRoute::SoulFire => super::fire::update_shape_soul(server, pos, state),
        // The block's profile-filtered kind (the kinds with no name route).
        ShapeRoute::ByKind(kind) => match kind {
            Plain | Cobweb | Axis | FacingOpposite | FacingNearestOpposite | FacingPlayer | Rail | Rot16 | Tnt => state,
            // `LanternBlock.updateShape` (`LanternBlock`): the side the lantern hangs from or stands on (UP when
            // hanging, DOWN when standing) pops it once `canSurvive` fails. The waterlogged retick ran before.
            HangOrSit => {
                let connected_side = if prop(state, "hanging") == Some("true") { dir::UP } else { dir::DOWN };
                if state.property("hanging").is_some() && dir_to_neighbor == connected_side && !can_survive_state_dyn(&**server, state, pos) {
                    BlockState::AIR
                } else {
                    state
                }
            }
            // `HangingRootsBlock`/`SporeBlossomBlock.updateShape`: only the
            // UP neighbour matters — a lost ceiling pops the block to air.
            CeilingAttached => {
                if dir_to_neighbor == dir::UP
                    && !can_survive_state_dyn(&**server, state, pos)
                {
                    BlockState::AIR
                } else {
                    state
                }
            }
            Liquid => crate::fluid::update_shape(server, pos, state, dir_to_neighbor, neighbor_state),
            Fire => crate::fire::update_shape(server, pos, state),
            Falling | Brushable => falling::falling_shape(server, pos, state),
            // `ConcretePowderBlock.updateShape` (ConcretePowderBlock): `touchesLiquid` hardens it, else the falling shape.
            ConcretePowder => misc::concrete_powder_shape(server, pos, state),
            // `RedstoneWireBlock.updateShape` (`RedstoneWireBlock`).
            RedstoneWire => redstone_wire::update_shape(&*server, state, pos, dir_to_neighbor, neighbor_state),
            // `SpeleothemBlock.updateShape` (`SpeleothemBlock`).
            Speleothem => dripstone::speleothem_shape(server, pos, state, dir_to_neighbor),
            NetherPortal => {
                // `NetherPortalBlock.updateShape` (`NetherPortalBlock`):
                // the block survives only while a complete frame surrounds it.
                let update_axis = crate::blocks::dir::axis(dir_to_neighbor);
                let axis = crate::portal::shape::Axis::of_state(state, "axis")
                    .unwrap_or(crate::portal::shape::Axis::X);
                let wrong_axis = axis.as_str() != update_axis && crate::blocks::dir::is_horizontal(dir_to_neighbor);
                if !wrong_axis
                    && neighbor_state.block().name() != "minecraft:nether_portal"
                    && !crate::portal::shape::PortalShape::find_any_shape(
                        &|p| crate::access::ShapeContext::get_block(server, p),
                        server.min_y(),
                        pos,
                        axis,
                    )
                    .is_complete()
                {
                    BlockState::AIR
                } else {
                    state
                }
            }
            // `StairBlock.updateShape` (`StairBlock`): only a horizontal
            // neighbour update recomputes `SHAPE`; a vertical one passes through unchanged.
            Stair => {
                if dir_to_neighbor == dir::UP || dir_to_neighbor == dir::DOWN {
                    state
                } else {
                    misc::stair_shape(server, state, pos)
                }
            }
            Slab => state,
            Fence | Bars => connect::fence_shape(server, state, dir_to_neighbor, neighbor_pos, neighbor_state),
            Wall => connect::wall_shape(server, state, pos, dir_to_neighbor, neighbor_pos, neighbor_state),
            FenceGate => connect::fence_gate_shape(server, state, pos, dir_to_neighbor, neighbor_state),
            Door => attach::door_shape(server, state, pos, dir_to_neighbor, neighbor_state),
            Trapdoor => state,
            FaceAttached => attach::face_shape(server, state, pos, dir_to_neighbor),
            Torch => attach::torch_shape(server, state, pos, dir_to_neighbor),
            Ladder => attach::ladder_shape(server, state, pos, dir_to_neighbor),
            Snow => attach::snow_shape(server, state, pos),
            Leaf => unreachable!("leaf shape dispatched before named overrides"),
            Soil => grow::soil_shape(server, state, pos, dir_to_neighbor),
            BelowSturdy => {
                // `VegetationBlock.updateShape` (`VegetationBlock`) and
                // `FrogspawnBlock.updateShape` (`FrogspawnBlock`) pop on any
                // neighbour direction once `canSurvive` fails; the lily pad and frogspawn
                // survival rules live in `can_survive_state`.
                // `VegetationBlock.updateShape` (`VegetationBlock`) has no direction test: a plant whose
                // support fails pops on any neighbour change (seagrass beside a note block that changed shape, for
                // one). Other `BelowSturdy` blocks pop on the DOWN face only.
                let name = state.block().name();
                // The VegetationBlock classes that do not override updateShape (FlowerBlock, BushBlock, MushroomBlock,
                // DryVegetationBlock, LeafLitterBlock, NetherRootsBlock,
                // NetherSproutsBlock, FireflyBushBlock, CactusFlowerBlock, EyeblossomBlock, WitherRoseBlock, ...) inherit
                // this pop; their survival rule is separate (see `below_sturdy_survives`).
                // `SeaPickleBlock.updateShape` (`SeaPickleBlock`) also pops on any direction.
                let inherits_vegetation_pop = matches!(
                    name,
                    "minecraft:sea_pickle"
                        | "minecraft:bush"
                        | "minecraft:red_shrub"
                        | "minecraft:dead_bush"
                        | "minecraft:short_dry_grass"
                        | "minecraft:tall_dry_grass"
                        | "minecraft:leaf_litter"
                        | "minecraft:pink_petals"
                        | "minecraft:wildflowers"
                        | "minecraft:brown_mushroom"
                        | "minecraft:red_mushroom"
                        | "minecraft:warped_roots"
                        | "minecraft:crimson_roots"
                        | "minecraft:nether_sprouts"
                        | "minecraft:firefly_bush"
                        | "minecraft:cactus_flower"
                        | "minecraft:open_eyeblossom"
                        | "minecraft:closed_eyeblossom"
                        | "minecraft:wither_rose"
                        | "minecraft:crimson_fungus"
                        | "minecraft:warped_fungus"
                );
                // `DoublePlantBlock.updateShape` (DoublePlantBlock) returns air directly only on the Y-axis
                // match; every other direction, the upper half included, falls to `VegetationBlock.updateShape`
                // (VegetationBlock), which pops whenever `canSurvive` fails. So the upper half's own
                // survival (`below_sturdy_survives`: a lower half of the same plant beneath it) decides for any side.
                let vegetation = grow::is_vegetation_plant(name) || grow::is_seagrass(name) || inherits_vegetation_pop;
                if name == "minecraft:tall_seagrass" {
                    misc::tall_seagrass_shape(server, state, pos, dir_to_neighbor, neighbor_state)
                } else if double_plant_name(name) {
                    misc::double_plant_shape(server, pos, state, dir_to_neighbor, neighbor_state)
                } else if name == "minecraft:small_dripleaf" {
                    misc::small_dripleaf_shape(server, pos, state, dir_to_neighbor, neighbor_state)
                } else if tall_grass_name(name) {
                    // `VegetationBlock.updateShape` (`VegetationBlock`) over `TallGrassBlock`
                    // (`TallGrassBlock`): air once `supports_vegetation` is gone, any direction.
                    if misc::sapling_survives(server, pos) { state } else { BlockState::AIR }
                } else if matches!(name, "minecraft:lily_pad" | "minecraft:frogspawn") {
                    if can_survive_state_dyn(&**server, state, pos) { state } else { BlockState::AIR }
                } else if (dir_to_neighbor == dir::DOWN || vegetation) && !grow::below_sturdy_survives(server, state, pos) {
                    BlockState::AIR
                } else {
                    state
                }
            }
            Scaffold => misc::scaffold_shape(server, state, pos),
            // `RodBlock` (`RodBlock`) has no `updateShape`/`canSurvive`
            // override — `EndRodBlock` never pops, support or not — and
            // `LightningRodBlock.updateShape` (`LightningRodBlock`)
            // only reschedules the waterlogged fluid tick.
            Rod => {
                if prop(state, "waterlogged") == Some("true") {
                    let delay = crate::fluid::tick_delay(
                        server.dimension_spec(),
                        crate::fluid::FluidKind::WATER,
                    );
                    server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
                }
                state
            }
            // `AmethystClusterBlock.updateShape` (`AmethystClusterBlock`):
            // air when the face-opposite neighbour leaves `isFaceSturdy`.
            Cluster => {
                // `IceCrystalBlock.updateShape` (`IceCrystalBlock`, 26.4):
                // a waterlogged crystal reschedules its water tick first,
                // like the amethyst cluster classes in
                // `WATER_RESCHEDULE_CLASSES` — its extracted class is not
                // in that list, so the generic gate above misses it.
                if state.block().name() == "minecraft:ice_crystal"
                    && !state.block().record().reschedules_water_on_shape
                {
                    waterlogged_retick(server, pos, state);
                }
                if dir_to_neighbor == dir::opposite(prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::UP))
                    && !misc::cluster_survives(server, pos, state)
                {
                    BlockState::AIR
                } else {
                    state
                }
            }
        },
    }
}

/// `BlockBehaviour.tick` bodies: falling, leaves, soil, scaffold, plus the
/// support-pop tick scheduled by a failed survival check
/// (`SugarCaneBlock.tick` / `CactusBlock.tick`: `destroyBlock(pos, true)`).
#[inline(always)]
pub fn tick_scheduled(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    tick_scheduled_dyn(server, pos, state);
}

/// Non-generic core of [`tick_scheduled`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn tick_scheduled_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let server = &mut server;
    // Large canopy updates need only the profile-filtered kind, not the
    // name and tag checks for blocks with special scheduled behavior.
    let kind = server.behaviors().kind(state.block());
    if kind == Kind::Leaf {
        leaves::leaf_tick(server, pos, state);
        return;
    }
    // `TripWireHookBlock.tick` (`TripWireHookBlock:tick`) and `TripWireBlock.tick` (`:tick`).
    if tripwire::is_hook(state) {
        tripwire::calculate_state_dyn(*server, pos, state, false, true, -1, None);
        return;
    }
    if tripwire::is_string(state) {
        tripwire::string_tick(server, pos);
        return;
    }
    // `DiodeBlock.tick` (`DiodeBlock`), armed by `neighborChanged`
    // and `setPlacedBy`.
    if diode::is_diode(state) {
        diode::tick(server, pos, state);
        return;
    }
    // `ObserverBlock.tick` (`ObserverBlock`), armed by `updateShape`.
    if observer::is_observer(state) {
        observer::tick(server, pos, state);
        return;
    }
    // `RedstoneTorchBlock.tick` (`RedstoneTorchBlock`), armed by `neighborChanged`.
    if torch::is_torch(state) {
        torch::tick(server, pos, state);
        return;
    }
    // `RedstoneLampBlock.tick` (`RedstoneLampBlock`), armed by `neighborChanged`.
    if lamp::is_lamp(state) {
        lamp::tick(server, pos, state);
        return;
    }
    // `DetectorRailBlock.tick` (`DetectorRailBlock`): a powered detector re-checks its minecart.
    if state.block().name() == "minecraft:detector_rail" {
        if prop(state, "powered") == Some("true") {
            rails::detector_check_pressed_dyn(*server, pos, state);
        }
        return;
    }
    // `TargetBlock.tick` (`TargetBlock`): the hit's scheduled tick
    // clears `power` back to 0 (`setBlock(pos, state.setValue(OUTPUT_POWER, 0),
    // 3)`). The hit itself schedules it (`setOutputPower`).
    if state.block().name() == "minecraft:target" {
        if state.property("power") != Some("0") {
            if let Some(cleared) = state.with_property("power", "0") {
                server.set_block(pos, cleared, 3);
            }
        }
        return;
    }
    // `DriedGhastBlock.tick` (`DriedGhastBlock`).
    if state.block().name() == "minecraft:dried_ghast" {
        dried_ghast::tick(server, pos, state);
        return;
    }
    // `HangingMossBlock.tick` (`HangingMossBlock`).
    if state.block().name() == hanging_moss::PALE_HANGING_MOSS {
        hanging_moss::tick(server, pos);
        return;
    }
    // `SculkSensorBlock.tick` (`SculkSensorBlock`): the active
    // deactivation and the cooldown-to-inactive scheduled ticks.
    if crate::sculk_sensor::is_sculk_sensor(state.block().name()) {
        crate::sculk_sensor::scheduled_tick(server, pos, state);
        return;
    }
    // `SculkShriekerBlock.tick` (`SculkShriekerBlock`): the
    // shriek reset.
    if crate::sculk_shrieker::is_shrieker(state.block().name()) {
        crate::sculk_shrieker::scheduled_tick(server, pos, state);
        return;
    }
    // `SculkCatalystBlock.tick` (`SculkCatalystBlock`): end the bloom pulse.
    if crate::sculk_catalyst::is_catalyst(state.block().name()) {
        crate::sculk_catalyst::scheduled_tick(server, pos, state);
        return;
    }
    // `CreakingHeartBlock.tick` (`CreakingHeartBlock`):
    // `updateState(state, level, pos)` then `setBlock(pos, newState, 3)`.
    if state.block().name() == "minecraft:creaking_heart" {
        let active = crate::creaking_heart::creaking_active_at(
            server.world().level_dat.time_of_day,
        );
        let next = crate::creaking_heart::update_state(server, pos, state, active);
        if next != state {
            server.set_block(pos, next, crate::update::flags::UPDATE_ALL);
        }
        return;
    }
    // `BubbleColumnBlock.tick` (`BubbleColumnBlock`) —
    // name-keyed, the column classifies `Plain`.
    if state.block().name() == "minecraft:bubble_column" {
        crate::fluid::bubble_column_tick(server, pos);
        return;
    }
    // `AbstractCauldronBlock.tick` (`AbstractCauldronBlock`):
    // the stalactite drip fill scheduled by
    // `PointedDripstoneBlock.maybeTransferFluid`.
    if state.block().name().ends_with("cauldron") {
        dripstone::cauldron_fill_tick(server, pos, state);
        return;
    }
    // `BigDripleafBlock.tick` (`BigDripleafBlock`) — the TILT
    // state machine driver.
    if state.block().name() == "minecraft:big_dripleaf" {
        misc::big_dripleaf_tick(server, pos, state);
        return;
    }
    // `BigDripleafStemBlock.tick` (`BigDripleafStemBlock`) —
    // `destroyBlock(pos, true)` on a broken support chain.
    if state.block().name() == "minecraft:big_dripleaf_stem" {
        misc::big_dripleaf_stem_tick(server, pos);
        return;
    }
    // `FrostedIceBlock.tick` (`FrostedIceBlock`) — the age/melt
    // ladder driven entirely by the scheduled ticks onPlace and tick arm.
    if state.block().name() == "minecraft:frosted_ice" {
        misc::frosted_ice_tick(server, pos, state);
        return;
    }
    // `SnifferEggBlock.tick` (`SnifferEggBlock`) — one hatch level
    // per tick, the baby sniffer on the last.
    if state.block().name() == "minecraft:sniffer_egg" {
        sniffer_egg::tick(server, pos, state);
        return;
    }
    // `EyeblossomBlock.tick` (`EyeblossomBlock`): the neighbour
    // reschedule's short switch sound.
    if matches!(
        state.block().name(),
        "minecraft:open_eyeblossom" | "minecraft:closed_eyeblossom"
    ) {
        misc::eyeblossom_scheduled_tick(server, pos, state);
        return;
    }
    // `FrogspawnBlock.tick` (`FrogspawnBlock`): a lost support
    // destroys the spawn, otherwise it hatches into tadpoles.
    if state.block().name() == "minecraft:frogspawn" {
        frogspawn::tick(server, pos, state);
        return;
    }
    // `BasePressurePlateBlock.tick` (`BasePressurePlateBlock:tick`): a powered plate re-checks
    // its touch box (`misc::pressure_plate_scheduled_tick`).
    if misc::is_pressure_plate(state.block()) {
        misc::pressure_plate_scheduled_tick(server, pos, state);
        return;
    }
    // `ButtonBlock.tick` (`ButtonBlock`) → `checkPressed`: a
    // powered button releases on its scheduled tick (`misc::button_scheduled_tick`).
    if state.block().is_in_tag("minecraft:buttons") {
        misc::button_scheduled_tick(server, pos, state);
        return;
    }
    // `CandleBlock` keeps the `BlockBehaviour.tick` no-op default (no
    // scheduling site reaches it — the arm keeps the generic destroy
    // below from popping a floating candle on a stray tick).
    if misc::is_candle_block(state.block()) {
        return;
    }
    // `ChorusFlowerBlock.tick` (`ChorusFlowerBlock`) and
    // `GrowingPlantBlock.tick` (`GrowingPlantBlock`):
    // `destroyBlock(pos, true)` when the survival check fails — the same
    // body as the generic arm below, name-keyed so it does not depend on
    // the `Rod`/`BelowSturdy` classification.
    if matches!(
        state.block().name(),
        "minecraft:chorus_flower"
            | "minecraft:chorus_plant"
            | "minecraft:cave_vines"
            | "minecraft:cave_vines_plant"
            | "minecraft:kelp"
            | "minecraft:kelp_plant"
    ) {
        if !can_survive_state(server, state, pos) {
            server.destroy_block(pos, true, None);
        }
        return;
    }
    // `ComposterBlock.tick` (`ComposterBlock`): the level-7
    // READY hop to 8 and its sound (scheduled by `addItem` /`onPlace`).
    if state.block().name() == "minecraft:composter" {
        misc::composter_tick(server, pos, state);
        return;
    }
    // `CoralWallFanBlock.tick` (`CoralWallFanBlock`).
    if misc::is_live_coral_wall_fan(state.block().name()) {
        misc::coral_wall_fan_tick(server, pos, state);
        return;
    }
    // `CoralPlantBlock.tick` (`CoralPlantBlock`) and
    // `CoralFanBlock.tick` (`CoralFanBlock`), and
    // `CoralBlock.tick` (`CoralBlock`): the out-of-water die
    // write to the dead variant (flag 2, no drops).
    if misc::is_live_coral_plant_type(state.block().name()) {
        misc::coral_plant_tick(server, pos, state);
        return;
    }
    if misc::is_coral_block(state.block().name()) {
        misc::coral_block_tick(server, pos, state);
        return;
    }
    if matches!(
        kind,
        Torch | FaceAttached | Ladder | Snow | BelowSturdy | Cluster
    ) && !can_survive_state(server, state, pos)
    {
        server.destroy_block(pos, true, None);
        return;
    }
    match kind {
        Liquid => crate::fluid::liquid_block_tick(server, pos, state),
        Fire => {
            if state.block().name() == "minecraft:soul_fire" {
                crate::fire::tick_soul(server, pos, state);
            } else {
                crate::fire::tick_dyn(*server, pos, state);
            }
        }
        Falling => falling::falling_tick(server, pos, state),
        // `ConcretePowderBlock` inherits `FallingBlock.tick`; the hardening
        // happens on landing (`onLand` → `shouldSolidify`), which
        // `falling_tick`'s land path calls for this kind.
        ConcretePowder => falling::concrete_powder_tick(server, pos, state),
        // `BrushableBlock.tick` (`BrushableBlock`): the entity's
        // `checkReset`, then the fall with `disableDrop` (`brushable.rs`).
        Brushable => falling::brushable_tick(server, pos, state),
        // `SpeleothemBlock.tick` (`SpeleothemBlock`) — the
        // stalagmite pop or the scheduled vein fall.
        Speleothem => dripstone::speleothem_tick(server, pos, state),
        Soil => grow::soil_tick(server, pos, state),
        Scaffold => misc::scaffold_tick(server, pos, state),
        // `LightningRodBlock.tick` (`LightningRodBlock`): the
        // 8-tick delay scheduled by `onLightningStrike` turns the rod
        // back off and pulses its neighbours.
        Rod => {
            if state.block().name() == "minecraft:lightning_rod"
                && prop(state, "powered") == Some("true")
            {
                let off = set(state, "powered", "false");
                server.set_block(pos, off, 3);
                crate::behavior::update_neighbors_at(server, pos, state.block());
            }
        }
        _ => {}
    }
}

/// `BlockState.randomTick` bodies: leaves decay, grass spread/decay,
/// `BambooSaplingBlock.randomTick` (`BambooSaplingBlock`),
/// `SaplingBlock.randomTick` (`SaplingBlock`),
/// `MushroomBlock.randomTick` (`MushroomBlock`),
/// `NyliumBlock.randomTick` (`NyliumBlock`) and
/// `CropBlock.randomTick` (`CropBlock`, with the
/// `BeetrootBlock.randomTick` gate, `BeetrootBlock`).
#[inline(always)]
pub fn tick_random(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    tick_random_dyn(server, pos, state);
}

/// Returns `true` when a block's random-tick behavior is passive/cosmetic
/// growth or spread (kelp, grass/mycelium/podzol/farmland/nylium, vines,
/// crops, stems, sugar cane, cactus, bamboo, mushrooms, dripstone, amethyst,
/// etc.) whose mutations should be ignored by the 3D replay block-delta sink.
///
/// Leaf decay (`Kind::Leaf`), sapling tree growth, and ice/snow melt remain
/// recorded, and player-initiated placement/breaking of any block is unaffected.
pub fn suppress_replay_deltas_for_random_tick(
    behaviors: &BlockBehaviors,
    state: BlockState,
) -> bool {
    let block = state.block();
    let kind = behaviors.kind(block);
    if kind == Leaf {
        return false;
    }
    if kind == Soil || kind == Speleothem {
        return true;
    }
    let name = block.name();
    if matches!(
        name,
        "minecraft:kelp"
            | "minecraft:vine"
            | "minecraft:cave_vines"
            | "minecraft:twisting_vines"
            | "minecraft:weeping_vines"
            | "minecraft:bamboo"
            | "minecraft:bamboo_sapling"
            | "minecraft:sugar_cane"
            | "minecraft:cactus"
            | "minecraft:sweet_berry_bush"
            | "minecraft:nether_wart"
            | "minecraft:cocoa"
            | "minecraft:pitcher_crop"
            | "minecraft:chorus_flower"
            | "minecraft:budding_amethyst"
            | "minecraft:mangrove_propagule"
    ) {
        return true;
    }
    misc::is_mushroom(name)
        || misc::is_nylium(name)
        || misc::crop(name).is_some()
        || misc::stem(name).is_some()
}

/// Non-generic core of [`tick_random`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn tick_random_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let suppress = server.world().replay_deltas.active()
        && suppress_replay_deltas_for_random_tick(server.behaviors(), state);
    if suppress {
        server.world_mut().replay_deltas.push_suppress();
    }
    tick_random_inner(&mut server, pos, state);
    if suppress {
        server.world_mut().replay_deltas.pop_suppress();
    }
}

/// Compact 1-byte random-tick dispatch tag indexed by `Block.0` (~1.2 KiB LUT),
/// eliminating ~30 sequential string comparisons on every random-tick hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum RandomTickKind {
    Behavior = 0,
    TurtleEgg,
    DriedGhast,
    RedstoneOre,
    NetherPortal,
    BambooSapling,
    Vine,
    Sapling,
    Mushroom,
    Nylium,
    BambooStalk,
    Crop,
    Stem,
    NetherWart,
    Propagule,
    PitcherCrop,
    Eyeblossom,
    PottedEyeblossom,
    CopperChest,
    CopperLantern,
    WeatheringCopper,
    BuddingAmethyst,
    Cactus,
    SugarCane,
    SweetBerryBush,
    ChorusFlower,
    CaveVines,
    NetherVinesHead,
    Kelp,
    Cocoa,
    Ice,
    Snow,
}

fn random_tick_kind_table() -> &'static [RandomTickKind] {
    static TABLE: std::sync::OnceLock<Box<[RandomTickKind]>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let count = mc_data::block::block_count();
        let mut table = vec![RandomTickKind::Behavior; count];
        for id in 0..count {
            let name = Block(id as u16).name();
            table[id] = if name == "minecraft:turtle_egg" {
                RandomTickKind::TurtleEgg
            } else if name == "minecraft:dried_ghast" {
                RandomTickKind::DriedGhast
            } else if redstone::is_redstone_ore(name) {
                RandomTickKind::RedstoneOre
            } else if name == "minecraft:nether_portal" {
                RandomTickKind::NetherPortal
            } else if name == "minecraft:bamboo_sapling" {
                RandomTickKind::BambooSapling
            } else if name == "minecraft:vine" {
                RandomTickKind::Vine
            } else if misc::is_sapling(name) {
                RandomTickKind::Sapling
            } else if misc::is_mushroom(name) {
                RandomTickKind::Mushroom
            } else if misc::is_nylium(name) {
                RandomTickKind::Nylium
            } else if name == "minecraft:bamboo" {
                RandomTickKind::BambooStalk
            } else if misc::crop(name).is_some() {
                RandomTickKind::Crop
            } else if misc::stem(name).is_some() {
                RandomTickKind::Stem
            } else if name == "minecraft:nether_wart" {
                RandomTickKind::NetherWart
            } else if name == "minecraft:mangrove_propagule" {
                RandomTickKind::Propagule
            } else if name == "minecraft:pitcher_crop" {
                RandomTickKind::PitcherCrop
            } else if matches!(name, "minecraft:open_eyeblossom" | "minecraft:closed_eyeblossom") {
                RandomTickKind::Eyeblossom
            } else if matches!(name, "minecraft:potted_open_eyeblossom" | "minecraft:potted_closed_eyeblossom") {
                RandomTickKind::PottedEyeblossom
            } else if misc::copper_chest_stage(name).is_some_and(|(_, waxed)| !waxed) {
                RandomTickKind::CopperChest
            } else if misc::copper_lantern_stage(name).is_some_and(|(_, waxed)| !waxed) {
                RandomTickKind::CopperLantern
            } else if misc::weathering_stage_of(name).is_some() {
                RandomTickKind::WeatheringCopper
            } else if name == "minecraft:budding_amethyst" {
                RandomTickKind::BuddingAmethyst
            } else if name == "minecraft:cactus" {
                RandomTickKind::Cactus
            } else if name == "minecraft:sugar_cane" {
                RandomTickKind::SugarCane
            } else if name == "minecraft:sweet_berry_bush" {
                RandomTickKind::SweetBerryBush
            } else if name == "minecraft:chorus_flower" {
                RandomTickKind::ChorusFlower
            } else if name == "minecraft:cave_vines" {
                RandomTickKind::CaveVines
            } else if matches!(name, "minecraft:twisting_vines" | "minecraft:weeping_vines") {
                RandomTickKind::NetherVinesHead
            } else if name == "minecraft:kelp" {
                RandomTickKind::Kelp
            } else if name == "minecraft:cocoa" {
                RandomTickKind::Cocoa
            } else if name == "minecraft:ice" {
                RandomTickKind::Ice
            } else if name == "minecraft:snow" {
                RandomTickKind::Snow
            } else {
                RandomTickKind::Behavior
            };
        }
        table.into_boxed_slice()
    })
}

fn tick_random_inner(server: &mut &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let kind = random_tick_kind_table()
        .get(state.block().0 as usize)
        .copied()
        .unwrap_or(RandomTickKind::Behavior);
    match kind {
        RandomTickKind::Behavior => match crate::access::ShapeContext::behaviors(server).kind(state.block()) {
            Leaf => leaves::leaf_random_tick(server, pos, state),
            Soil => grow::soil_random_tick(server, pos, state),
            Speleothem => dripstone::speleothem_random_tick(server, pos, state),
            _ => {}
        },
        RandomTickKind::TurtleEgg => turtle_egg::random_tick(server, pos, state),
        RandomTickKind::DriedGhast => dried_ghast::random_tick(server, pos, state),
        RandomTickKind::RedstoneOre => redstone::ore_random_tick(server, pos, state),
        RandomTickKind::NetherPortal => crate::portal::nether_portal_random_tick(server, pos, state),
        RandomTickKind::BambooSapling => misc::bamboo_sapling_random_tick(server, pos),
        RandomTickKind::Vine => misc::vine_random_tick(server, pos, state),
        RandomTickKind::Sapling => misc::sapling_random_tick(server, pos, state),
        RandomTickKind::Mushroom => misc::mushroom_random_tick(server, pos, state),
        RandomTickKind::Nylium => misc::nylium_random_tick(server, pos),
        RandomTickKind::BambooStalk => misc::bamboo_stalk_random_tick(server, pos, state),
        RandomTickKind::Crop => misc::crop_random_tick(server, pos, state),
        RandomTickKind::Stem => misc::stem_random_tick(server, pos, state),
        RandomTickKind::NetherWart => misc::nether_wart_random_tick(server, pos, state),
        RandomTickKind::Propagule => misc::propagule_random_tick(server, pos, state),
        RandomTickKind::PitcherCrop => misc::pitcher_random_tick(server, pos, state),
        RandomTickKind::Eyeblossom => misc::eyeblossom_random_tick(server, pos, state),
        RandomTickKind::PottedEyeblossom => misc::potted_eyeblossom_random_tick(server, pos, state),
        RandomTickKind::CopperChest => misc::copper_chest_random_tick(server, pos, state),
        RandomTickKind::CopperLantern => misc::copper_lantern_random_tick(server, pos, state),
        RandomTickKind::WeatheringCopper => misc::weathering_random_tick(server, pos, state),
        RandomTickKind::BuddingAmethyst => misc::budding_amethyst_random_tick(server, pos),
        RandomTickKind::Cactus => misc::cactus_random_tick(server, pos, state),
        RandomTickKind::SugarCane => misc::sugar_cane_random_tick(server, pos, state),
        RandomTickKind::SweetBerryBush => misc::sweet_berry_random_tick(server, pos, state),
        RandomTickKind::ChorusFlower => misc::chorus_flower_random_tick_dyn(*server, pos, state),
        RandomTickKind::CaveVines => misc::cave_vines_random_tick(server, pos, state),
        RandomTickKind::NetherVinesHead => misc::nether_vines_head_random_tick(server, pos, state),
        RandomTickKind::Kelp => misc::kelp_random_tick(server, pos, state),
        RandomTickKind::Cocoa => misc::cocoa_random_tick(server, pos, state),
        RandomTickKind::Ice => misc::ice_random_tick(server, pos, state),
        RandomTickKind::Snow => misc::snow_random_tick(server, pos, state),
    }
}

/// Vanilla `FallingBlock.isFree`-style gravity check for the placement
/// path: `BlockItem.placeBlock` writes then the tick converts. Exposed so
/// `gameplay::blocks` (and tests) can probe "would this fall" without
/// scheduling a tick.
pub fn try_fall(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let kind = server.behaviors().kind(state.block());
    if matches!(kind, Falling | Brushable) && falling::would_fall(server, pos) {
        schedule_tick(server, pos, state.block(), falling::delay_after_place(state.block()));
    }
}

/// `Block.onRemove` side used by commands (`world_cmds` fill/set paths):
/// door upper-half cleanup when the lower half is removed directly.
pub fn on_broken(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if server.behaviors().kind(state.block()) == Door {
        let half = prop(state, "half").unwrap_or("lower");
        let other = if half == "lower" {
            BlockPos::new(pos.x, pos.y + 1, pos.z)
        } else {
            BlockPos::new(pos.x, pos.y - 1, pos.z)
        };
        let os = at(server, other);
        if os.block().is_in_tag("minecraft:doors") {
            server.set_block(other, BlockState::AIR, 3);
        }
    }
}

/// Player `use` without an item on doors/trapdoors/fence gates
/// (`DoorBlock.useWithoutItem` / `TrapDoorBlock` / `FenceGateBlock` toggle
/// `open`; vanilla iron doors ignore hand use — noted, bots treat all
/// doors as wooden). Returns true when the use was consumed.
pub fn on_placed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    on_use_without_item(server, pos, state)
}

/// Shared toggle body behind [`on_placed`].
pub fn on_use_without_item(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    // `RepeaterBlock.useWithoutItem` (`RepeaterBlock`), past its
    // `mayBuild` check (no player reaches this path, as with doors).
    if diode::is_diode(state) {
        diode::use_without_item(server, pos, state);
        return true;
    }
    // `MovingPistonBlock.useWithoutItem` (`MovingPistonBlock`).
    if piston::is_moving(state) {
        return piston::moving_piston_use(server, pos);
    }
    match crate::access::ShapeContext::behaviors(server).kind(state.block()) {
        Door => {
            attach::door_toggle(server, pos, state);
            true
        }
        Trapdoor | FenceGate => {
            let open = prop(state, "open") != Some("true");
            place(server, pos, set(state, "open", if open { "true" } else { "false" }));
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod shape_route_tests {
    use super::*;

    /// Exhaustive: for every block state id, the table route equals the route
    /// computed from the block's name now (the predicates the table was built
    /// from, with the vanilla kind as the fallback).
    #[test]
    fn route_table_equals_name_route_for_every_state() {
        let behaviors = BlockBehaviors::vanilla();
        for id in 0..BlockState::count() {
            let state = BlockState::from_id(id as u16).expect("state id below STATE_COUNT");
            let block = state.block();
            let expected = shape_route_for(block, classify(block));
            assert_eq!(behaviors.shape_route(block), expected, "{} (state {id})", block.name());
        }
    }

    /// Every shelf state routes to the shelf handler, `ShelfBlock.updateShape`
    /// (`ShelfBlock`), which the prelude checked first.
    #[test]
    fn shelf_states_route_to_shelf_handler() {
        let behaviors = BlockBehaviors::vanilla();
        let mut shelves = 0;
        for id in 0..BlockState::count() {
            let state = BlockState::from_id(id as u16).expect("state id below STATE_COUNT");
            let block = state.block();
            if crate::shelf::is_shelf(block.name()) {
                shelves += 1;
                assert_eq!(behaviors.shape_route(block), ShapeRoute::Shelf, "{} (state {id})", block.name());
            }
        }
        assert!(shelves > 0, "no shelf states in the registry");
    }

    /// Every vine state routes to `VineBlock.updateShape` (`VineBlock`),
    /// not to the `BelowSturdy` kind it classifies under for placement.
    #[test]
    fn vine_states_route_to_vine_handler() {
        let behaviors = BlockBehaviors::vanilla();
        let mut vines = 0;
        for id in 0..BlockState::count() {
            let state = BlockState::from_id(id as u16).expect("state id below STATE_COUNT");
            let block = state.block();
            if block.name() == "minecraft:vine" {
                vines += 1;
                assert_eq!(behaviors.shape_route(block), ShapeRoute::Vine, "state {id}");
            }
        }
        assert!(vines > 0, "no vine states in the registry");
    }

    /// The fluid, fire and falling gates filter only the kind fallback: a gated
    /// block with no name route takes `ByKind(Plain)`; name routes are unchanged.
    #[test]
    fn gates_filter_only_the_kind_fallback() {
        let gated = BlockBehaviors::build(BehaviorGates {
            fluids: false,
            fire: false,
            falling: false,
            scheduled_ticks: true,
        });
        for id in 0..BlockState::count() {
            let block = BlockState::from_id(id as u16).expect("state id below STATE_COUNT").block();
            let route = gated.shape_route(block);
            match shape_route_by_name(block) {
                Some(named) => assert_eq!(route, named, "{} keeps its name route", block.name()),
                None => {
                    assert_eq!(route, ShapeRoute::ByKind(gated.kind(block)), "{}", block.name());
                    if matches!(classify(block), Liquid | Fire | Speleothem | Falling) {
                        assert_eq!(route, ShapeRoute::ByKind(Kind::Plain), "{} is gated off", block.name());
                    }
                }
            }
        }
    }
}

/// `HopperBlock.checkPoweredState` (`HopperBlock`): the hopper runs while no neighbour
/// signal reaches it (`ENABLED` = `!level.hasNeighborSignal(pos)`), written at flag 2.
pub fn check_hopper_powered(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let should_be_on = !redstone::has_neighbor_signal(&*server, pos);
    let on = prop(state, "enabled") != Some("false");
    if should_be_on != on {
        server.set_block(pos, set(state, "enabled", if should_be_on { "true" } else { "false" }), 2);
    }
}

#[cfg(test)]
mod block_tag_set_tests {
    use super::BlockTagSet;
    use mc_data::block::Block;

    /// `BlockTagSet::contains` equals the hashed `tags::block_contains` for every block id, for each tag the hot paths use.
    #[test]
    fn block_tag_set_equals_hashed_lookup() {
        for tag in [
            "minecraft:candles",
            "minecraft:pressure_plates",
            "minecraft:washed_away_by_fluids",
            "minecraft:leaves",
            "minecraft:prevents_nearby_leaf_decay",
            "minecraft:logs",
        ] {
            let set = BlockTagSet::new(tag);
            for id in 0..Block::count() as u16 {
                assert_eq!(set.contains(Block(id)), mc_data::tags::block_contains(tag, id), "{tag} block {id}");
            }
        }
    }

    #[test]
    fn replay_random_tick_suppression_skips_growth_and_keeps_leaf_decay() {
        let behaviors = super::BlockBehaviors::vanilla();
        for name in [
            "minecraft:kelp",
            "minecraft:grass_block",
            "minecraft:mycelium",
            "minecraft:podzol",
            "minecraft:farmland",
            "minecraft:crimson_nylium",
            "minecraft:warped_nylium",
            "minecraft:vine",
            "minecraft:cave_vines",
            "minecraft:twisting_vines",
            "minecraft:weeping_vines",
            "minecraft:sugar_cane",
            "minecraft:cactus",
            "minecraft:bamboo",
            "minecraft:bamboo_sapling",
            "minecraft:wheat",
            "minecraft:pumpkin_stem",
            "minecraft:sweet_berry_bush",
            "minecraft:nether_wart",
            "minecraft:cocoa",
            "minecraft:red_mushroom",
            "minecraft:pointed_dripstone",
            "minecraft:budding_amethyst",
        ] {
            let st = Block::from_name(name)
                .unwrap_or_else(|| panic!("missing block {name}"))
                .default_state();
            assert!(
                super::suppress_replay_deltas_for_random_tick(&behaviors, st),
                "expected {name} random tick to be suppressed from replay deltas"
            );
        }

        for name in [
            "minecraft:oak_leaves",
            "minecraft:spruce_leaves",
            "minecraft:oak_sapling",
            "minecraft:ice",
            "minecraft:snow",
        ] {
            let st = Block::from_name(name)
                .unwrap_or_else(|| panic!("missing block {name}"))
                .default_state();
            assert!(
                !super::suppress_replay_deltas_for_random_tick(&behaviors, st),
                "expected {name} random tick to remain recorded in replay deltas"
            );
        }
    }
}

#[cfg(test)]
mod campfire_placement_tests {
    use super::*;
    use mc_data::math::ChunkPos;
    use mc_world::chunk::HeightRange;
    use mc_world::Chunk;

    fn offline_with(blocks: &[(BlockPos, BlockState)]) -> crate::offline::OfflineLevel {
        let mut level =
            crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld").expect("offline level");
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        for &(pos, state) in blocks {
            chunk.set_block(pos, state);
        }
        level.world.insert_offline_chunk(chunk);
        level
    }

    fn named(name: &str) -> BlockState {
        Block::from_name(name).expect(name).default_state()
    }

    fn placement_ctx(pos: BlockPos, block_name: &str, yaw: f32) -> PlaceContext {
        let block = Block::from_name(block_name).expect(block_name);
        PlaceContext {
            pos,
            clicked_pos: BlockPos::new(pos.x, pos.y - 1, pos.z),
            replacing_clicked: false,
            clicked_face: dir::UP,
            cursor: (0.5, 1.0, 0.5),
            yaw,
            x_rot: 0.0,
            item: mc_data::item::Item::from_name(block_name).expect(block_name),
            block,
            secondary_use: false,
        }
    }

    /// `CampfireBlock.getStateForPlacement`: on a hay block the placed fire
    /// is already a signal fire, lit, dry, and facing the placer (yaw 0 =
    /// south, `Direction.fromYRot`).
    #[test]
    fn campfire_on_hay_places_signal_fire_lit_and_facing_player() {
        let pos = BlockPos::new(0, 201, 0);
        let mut level = offline_with(&[(BlockPos::new(0, 200, 0), named("minecraft:hay_block"))]);
        let st = state_for_placement(&mut level, &placement_ctx(pos, "minecraft:campfire", 0.0))
            .expect("a campfire on hay places");
        assert_eq!(prop(st, "signal_fire"), Some("true"), "hay below is a smoke source");
        assert_eq!(prop(st, "lit"), Some("true"));
        assert_eq!(prop(st, "waterlogged"), Some("false"));
        assert_eq!(prop(st, "facing"), Some("south"), "facing = placer's horizontal direction");
    }

    /// `CampfireBlock.getStateForPlacement`: placing into a water source
    /// cell yields a waterlogged, unlit fire with no signal.
    #[test]
    fn campfire_in_water_places_waterlogged_and_unlit() {
        let pos = BlockPos::new(2, 201, 0);
        let mut level = offline_with(&[
            (BlockPos::new(2, 200, 0), named("minecraft:stone")),
            (pos, named("minecraft:water")),
        ]);
        let mut ctx = placement_ctx(pos, "minecraft:campfire", 0.0);
        ctx.replacing_clicked = true;
        let st = state_for_placement(&mut level, &ctx).expect("a campfire in water places");
        assert_eq!(prop(st, "waterlogged"), Some("true"), "placed into the water source cell");
        assert_eq!(prop(st, "lit"), Some("false"), "a waterlogged campfire is placed unlit");
        assert_eq!(prop(st, "signal_fire"), Some("false"), "stone below is no smoke source");
    }

    /// `SoulCampfireBlock` shares `CampfireBlock`'s placement: dry stone
    /// gives a lit, non-signal fire facing the placer (yaw 90 = west).
    #[test]
    fn soul_campfire_on_stone_places_lit_facing_player() {
        let pos = BlockPos::new(0, 201, 0);
        let mut level = offline_with(&[(BlockPos::new(0, 200, 0), named("minecraft:stone"))]);
        let st = state_for_placement(&mut level, &placement_ctx(pos, "minecraft:soul_campfire", 90.0))
            .expect("a soul campfire on stone places");
        assert_eq!(prop(st, "facing"), Some("west"));
        assert_eq!(prop(st, "lit"), Some("true"));
        assert_eq!(prop(st, "signal_fire"), Some("false"));
        assert_eq!(prop(st, "waterlogged"), Some("false"));
    }
}
