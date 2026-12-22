//! Real Minecraft 26.4 chunk mesher: exact `ProtoChunkSections` -> quad-list `ChunkMesh3D`.

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_worldgen::chunk::ProtoChunkSections;

use crate::atlas;
use crate::biome::BiomeId;
use crate::vanilla_engine::mc_biome_to_seedmap;
use crate::voxel3d::{ChunkMesh3D, Voxel3DConfig, VoxelVertex, biome_grass_rgb, biome_leaf_rgb};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisualShape {
    Air,
    SolidCube,
    CutoutCube,
    Water,
    Lava,
    CrossFlora,
    FlatGround,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TintKind {
    None,
    GrassTop,
    BiomeFoliage,
    Water,
    Fixed([u8; 3]),
}

#[derive(Clone, Copy)]
struct BlockVisual {
    shape: VisualShape,
    top_tile: u8,
    side_tile: u8,
    bot_tile: u8,
    tint: TintKind,
    emissive: bool,
    waterlogged: bool,
}

impl BlockVisual {
    #[inline(always)]
    const fn is_opaque_occluder(self) -> bool {
        matches!(self.shape, VisualShape::SolidCube | VisualShape::Lava)
    }

    #[inline(always)]
    const fn is_water_like(self) -> bool {
        matches!(self.shape, VisualShape::Water) || self.waterlogged
    }
}

const AIR_VISUAL: BlockVisual = BlockVisual {
    shape: VisualShape::Air,
    top_tile: 0,
    side_tile: 0,
    bot_tile: 0,
    tint: TintKind::None,
    emissive: false,
    waterlogged: false,
};

static BLOCK_VISUAL_LUT: LazyLock<Vec<BlockVisual>> = LazyLock::new(build_block_visual_lut);

fn build_block_visual_lut() -> Vec<BlockVisual> {
    let count = mc_data::block::state_count().max(1);
    let mut lut = vec![AIR_VISUAL; count];
    for id in 0..count {
        let Some(bs) = BlockState::from_id(id as u16) else {
            continue;
        };
        if bs.is_air() {
            continue;
        }
        let name = bs.block().name();
        let short = name.strip_prefix("minecraft:").unwrap_or(name);
        let mut vis = classify_vanilla_block(short, bs);
        if bs.property("waterlogged") == Some("true") {
            vis.waterlogged = true;
        }
        lut[id] = vis;
    }
    lut
}

fn classify_vanilla_block(short: &str, bs: BlockState) -> BlockVisual {
    use atlas::*;

    let solid = |top: u8, side: u8, bot: u8| BlockVisual {
        shape: VisualShape::SolidCube,
        top_tile: top,
        side_tile: side,
        bot_tile: bot,
        tint: TintKind::None,
        emissive: false,
        waterlogged: false,
    };
    let solid_all = |t: u8| solid(t, t, t);
    let ground = |t: u8| BlockVisual {
        shape: VisualShape::FlatGround,
        ..solid_all(t)
    };
    let tinted = |t: u8, rgb: [u8; 3]| BlockVisual {
        shape: VisualShape::SolidCube,
        top_tile: t,
        side_tile: t,
        bot_tile: t,
        tint: TintKind::Fixed(rgb),
        emissive: false,
        waterlogged: false,
    };
    let flora = |t: u8, tint: TintKind| BlockVisual {
        shape: VisualShape::CrossFlora,
        top_tile: t,
        side_tile: t,
        bot_tile: t,
        tint,
        emissive: false,
        waterlogged: false,
    };
    let waterlogged_flora = |t: u8, tint: TintKind| BlockVisual {
        shape: VisualShape::CrossFlora,
        top_tile: t,
        side_tile: t,
        bot_tile: t,
        tint,
        emissive: false,
        waterlogged: true,
    };
    let leaf = |t: u8, tint: TintKind| BlockVisual {
        shape: VisualShape::CutoutCube,
        top_tile: t,
        side_tile: t,
        bot_tile: t,
        tint,
        emissive: false,
        waterlogged: false,
    };

    match short {
        "air" | "cave_air" | "void_air" | "structure_void" | "barrier" | "light" => AIR_VISUAL,
        "water" | "bubble_column" => BlockVisual {
            shape: VisualShape::Water,
            top_tile: T_WATER,
            side_tile: T_WATER,
            bot_tile: T_WATER,
            tint: TintKind::Water,
            emissive: false,
            waterlogged: false,
        },
        "lava" => BlockVisual {
            shape: VisualShape::Lava,
            top_tile: T_LAVA,
            side_tile: T_LAVA,
            bot_tile: T_LAVA,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },

        // Grass, soils & terrain crusts
        "grass_block" => {
            let snowy = bs.property("snowy") == Some("true");
            if snowy {
                solid(T_SNOW, T_GRASS_SNOW_SIDE, T_DIRT)
            } else {
                BlockVisual {
                    shape: VisualShape::SolidCube,
                    top_tile: T_GRASS_TOP,
                    side_tile: T_GRASS_SIDE,
                    bot_tile: T_DIRT,
                    tint: TintKind::GrassTop,
                    emissive: false,
                    waterlogged: false,
                }
            }
        }
        "dirt" | "rooted_dirt" => solid_all(T_DIRT),
        "coarse_dirt" => solid_all(T_COARSE_DIRT),
        "dirt_path" => solid(T_DIRT_PATH_TOP, T_DIRT_PATH_SIDE, T_DIRT),
        "farmland" => solid(T_FARMLAND_MOIST, T_DIRT, T_DIRT),
        "podzol" => solid(T_PODZOL_TOP, T_PODZOL_SIDE, T_DIRT),
        "mycelium" => solid(T_MYCELIUM_TOP, T_MYCELIUM_SIDE, T_DIRT),
        "mud" | "muddy_mangrove_roots" | "packed_mud" => solid_all(T_MUD),
        "clay" => solid_all(T_CLAY),
        "sand" | "suspicious_sand" => solid_all(T_SAND),
        "red_sand" => solid_all(T_RED_SAND),
        "gravel" | "suspicious_gravel" => solid_all(T_GRAVEL),
        "sandstone" | "smooth_sandstone" | "sandstone_stairs" | "sandstone_slab"
        | "sandstone_wall" => solid(T_SANDSTONE_TOP, T_SANDSTONE_SIDE, T_SANDSTONE_TOP),
        "cut_sandstone" | "cut_sandstone_slab" => {
            solid(T_SANDSTONE_TOP, T_CUT_SANDSTONE, T_SANDSTONE_TOP)
        }
        "chiseled_sandstone" => solid(T_SANDSTONE_TOP, T_CHISELED_SANDSTONE, T_SANDSTONE_TOP),
        "red_sandstone"
        | "smooth_red_sandstone"
        | "cut_red_sandstone"
        | "chiseled_red_sandstone"
        | "red_sandstone_stairs"
        | "red_sandstone_slab"
        | "red_sandstone_wall" => solid_all(T_RED_SANDSTONE),
        "snow_block" | "powder_snow" | "snow_bricks" | "snow_brick_slab" | "snow_brick_stairs"
        | "snow_brick_wall" => solid_all(T_SNOW),
        "snow" => ground(T_SNOW),
        "ice" | "frosted_ice" => BlockVisual {
            shape: VisualShape::CutoutCube,
            top_tile: T_ICE,
            side_tile: T_ICE,
            bot_tile: T_ICE,
            tint: TintKind::None,
            emissive: false,
            waterlogged: false,
        },
        "brittle_ice" => BlockVisual {
            shape: VisualShape::CutoutCube,
            top_tile: T_BRITTLE_ICE,
            side_tile: T_BRITTLE_ICE,
            bot_tile: T_BRITTLE_ICE,
            tint: TintKind::None,
            emissive: false,
            waterlogged: false,
        },
        "packed_ice"
        | "blue_ice"
        | "packed_ice_bricks"
        | "chiseled_packed_ice"
        | "packed_ice_brick_slab"
        | "packed_ice_brick_stairs"
        | "packed_ice_brick_wall" => solid_all(T_PACKED_ICE),

        // Rocks, caves & minerals
        "stone" | "smooth_stone" | "smooth_stone_slab" | "stone_stairs" | "stone_slab"
        | "infested_stone" => solid_all(T_STONE),
        "cobblestone"
        | "cobblestone_stairs"
        | "cobblestone_slab"
        | "cobblestone_wall"
        | "infested_cobblestone" => solid_all(T_COBBLESTONE),
        "mossy_cobblestone"
        | "mossy_cobblestone_stairs"
        | "mossy_cobblestone_slab"
        | "mossy_cobblestone_wall" => solid_all(T_MOSSY_COBBLESTONE),
        "stone_bricks"
        | "cracked_stone_bricks"
        | "chiseled_stone_bricks"
        | "stone_brick_stairs"
        | "stone_brick_slab"
        | "stone_brick_wall"
        | "bricks"
        | "brick_stairs"
        | "brick_slab" => solid_all(T_STONE_BRICKS),
        "mossy_stone_bricks"
        | "mossy_stone_brick_stairs"
        | "mossy_stone_brick_slab"
        | "mossy_stone_brick_wall" => solid_all(T_MOSSY_STONE_BRICKS),
        "deepslate"
        | "cobbled_deepslate"
        | "polished_deepslate"
        | "deepslate_bricks"
        | "deepslate_tiles"
        | "reinforced_deepslate"
        | "cobbled_deepslate_stairs"
        | "cobbled_deepslate_slab"
        | "cobbled_deepslate_wall"
        | "deepslate_brick_stairs"
        | "deepslate_brick_slab"
        | "deepslate_brick_wall"
        | "deepslate_tile_stairs"
        | "deepslate_tile_slab"
        | "basalt"
        | "smooth_basalt"
        | "polished_basalt" => solid_all(T_DEEPSLATE),
        "granite" | "polished_granite" => solid_all(T_GRANITE),
        "diorite" | "polished_diorite" => solid_all(T_DIORITE),
        "andesite" | "polished_andesite" => solid_all(T_ANDESITE),
        "tuff"
        | "polished_tuff"
        | "tuff_bricks"
        | "chiseled_tuff"
        | "chiseled_tuff_bricks"
        | "tuff_stairs"
        | "tuff_slab"
        | "tuff_wall"
        | "tuff_brick_stairs"
        | "tuff_brick_slab" => solid_all(T_TUFF),
        "calcite"
        | "quartz_block"
        | "bone_block"
        | "calcite_pillar"
        | "calcite_slab"
        | "calcite_stairs"
        | "calcite_wall"
        | "polished_calcite"
        | "polished_calcite_bricks"
        | "polished_calcite_slab"
        | "polished_calcite_stairs"
        | "polished_calcite_wall"
        | "polished_calcite_brick_slab"
        | "polished_calcite_brick_stairs"
        | "polished_calcite_brick_wall" => solid_all(T_CALCITE),
        "bedrock" => solid_all(T_BEDROCK),
        "obsidian" => solid_all(T_OBSIDIAN),
        "crying_obsidian" => BlockVisual {
            shape: VisualShape::SolidCube,
            top_tile: T_CRYING_OBSIDIAN,
            side_tile: T_CRYING_OBSIDIAN,
            bot_tile: T_CRYING_OBSIDIAN,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },
        "netherrack" => solid_all(T_NETHERRACK),
        "nether_portal" => BlockVisual {
            shape: VisualShape::CutoutCube,
            top_tile: T_PORTAL,
            side_tile: T_PORTAL,
            bot_tile: T_PORTAL,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },
        "magma_block" => BlockVisual {
            shape: VisualShape::SolidCube,
            top_tile: T_MAGMA,
            side_tile: T_MAGMA,
            bot_tile: T_MAGMA,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },
        "gold_block" => solid_all(T_GOLD_BLOCK),
        "moss_block" => solid_all(T_MOSS),
        "moss_carpet" => ground(T_MOSS),
        "dripstone_block" => solid_all(T_DRIPSTONE),
        "pointed_dripstone" => flora(T_DRIPSTONE, TintKind::None),
        "sculk" | "sculk_catalyst" | "sculk_sensor" | "sculk_shrieker" => solid_all(T_SCULK),
        "sulfur"
        | "sulfur_slab"
        | "sulfur_stairs"
        | "sulfur_wall"
        | "sulfur_bricks"
        | "sulfur_brick_slab"
        | "sulfur_brick_stairs"
        | "sulfur_brick_wall"
        | "polished_sulfur"
        | "polished_sulfur_slab"
        | "polished_sulfur_stairs"
        | "polished_sulfur_wall"
        | "chiseled_sulfur" => solid_all(T_SULFUR),
        "potent_sulfur" => solid_all(T_POTENT_SULFUR),
        "sulfur_spike" => flora(T_SULFUR_SPIKE, TintKind::None),
        "cinnabar"
        | "cinnabar_slab"
        | "cinnabar_stairs"
        | "cinnabar_wall"
        | "cinnabar_bricks"
        | "cinnabar_brick_slab"
        | "cinnabar_brick_stairs"
        | "cinnabar_brick_wall"
        | "polished_cinnabar"
        | "polished_cinnabar_slab"
        | "polished_cinnabar_stairs"
        | "polished_cinnabar_wall"
        | "chiseled_cinnabar" => solid_all(T_CINNABAR),
        "ice_crystal" => flora(T_ICE_CRYSTAL, TintKind::None),
        "icicle" => flora(T_ICICLE, TintKind::None),
        "sculk_vein" => ground(T_SCULK),
        "amethyst_block" | "budding_amethyst" => tinted(T_CALCITE, [168, 118, 224]),
        "prismarine" | "prismarine_bricks" | "dark_prismarine" | "prismarine_stairs"
        | "prismarine_slab" => solid_all(T_PRISMARINE),
        "sea_lantern" => BlockVisual {
            shape: VisualShape::SolidCube,
            top_tile: T_SEA_LANTERN,
            side_tile: T_SEA_LANTERN,
            bot_tile: T_SEA_LANTERN,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },
        "glowstone"
        | "lantern"
        | "soul_lantern"
        | "shroomlight"
        | "jack_o_lantern"
        | "ochre_froglight"
        | "verdant_froglight"
        | "pearlescent_froglight"
        | "campfire"
        | "soul_campfire" => BlockVisual {
            shape: VisualShape::SolidCube,
            top_tile: T_LANTERN,
            side_tile: T_LANTERN,
            bot_tile: T_LANTERN,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },
        "torch"
        | "wall_torch"
        | "soul_torch"
        | "soul_wall_torch"
        | "redstone_torch"
        | "redstone_wall_torch" => BlockVisual {
            shape: VisualShape::CrossFlora,
            top_tile: T_TORCH,
            side_tile: T_TORCH,
            bot_tile: T_TORCH,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },

        // Ores
        "coal_ore" => solid_all(T_COAL_ORE),
        "iron_ore" => solid_all(T_IRON_ORE),
        "copper_ore" => solid_all(T_COPPER_ORE),
        "gold_ore" => solid_all(T_GOLD_ORE),
        "redstone_ore" => solid_all(T_REDSTONE_ORE),
        "emerald_ore" => solid_all(T_EMERALD_ORE),
        "lapis_ore" => solid_all(T_LAPIS_ORE),
        "diamond_ore" => solid_all(T_DIAMOND_ORE),
        "deepslate_coal_ore" => solid_all(T_DEEPSLATE_COAL_ORE),
        "deepslate_iron_ore" => solid_all(T_DEEPSLATE_IRON_ORE),
        "deepslate_copper_ore" => solid_all(T_DEEPSLATE_COPPER_ORE),
        "deepslate_gold_ore" => solid_all(T_DEEPSLATE_GOLD_ORE),
        "deepslate_redstone_ore" => solid_all(T_DEEPSLATE_REDSTONE_ORE),
        "deepslate_emerald_ore" => solid_all(T_DEEPSLATE_EMERALD_ORE),
        "deepslate_lapis_ore" => solid_all(T_DEEPSLATE_LAPIS_ORE),
        "deepslate_diamond_ore" => solid_all(T_DEEPSLATE_DIAMOND_ORE),

        // Raw metal storage blocks
        "raw_iron_block" => solid_all(T_RAW_IRON_BLOCK),
        "raw_copper_block" => solid_all(T_RAW_COPPER_BLOCK),
        "raw_gold_block" => solid_all(T_RAW_GOLD_BLOCK),

        // Terracotta (Badlands mesas!)
        "terracotta" => tinted(T_TERRACOTTA_WHITE, [152, 94, 67]),
        "white_terracotta" => solid_all(T_TERRACOTTA_WHITE),
        "orange_terracotta" => solid_all(T_TERRACOTTA_ORANGE),
        "yellow_terracotta" => solid_all(T_TERRACOTTA_YELLOW),
        "red_terracotta" => solid_all(T_TERRACOTTA_RED),
        "brown_terracotta" => solid_all(T_TERRACOTTA_BROWN),
        "light_gray_terracotta" => solid_all(T_TERRACOTTA_LGRAY),

        // Logs & Wood
        "oak_log" | "oak_wood" | "stripped_oak_log" | "stripped_oak_wood" => {
            solid(T_OAK_LOG_TOP, T_OAK_LOG_SIDE, T_OAK_LOG_TOP)
        }
        "birch_log" | "birch_wood" | "stripped_birch_log" | "stripped_birch_wood" => {
            solid(T_BIRCH_LOG_TOP, T_BIRCH_LOG_SIDE, T_BIRCH_LOG_TOP)
        }
        "spruce_log" | "spruce_wood" | "stripped_spruce_log" | "stripped_spruce_wood" => {
            solid(T_SPRUCE_LOG_TOP, T_SPRUCE_LOG_SIDE, T_SPRUCE_LOG_TOP)
        }
        "dark_oak_log" | "dark_oak_wood" | "stripped_dark_oak_log" | "stripped_dark_oak_wood" => {
            solid(T_DARK_OAK_LOG_TOP, T_DARK_OAK_LOG_SIDE, T_DARK_OAK_LOG_TOP)
        }
        "pale_oak_log" | "pale_oak_wood" | "stripped_pale_oak_log" | "stripped_pale_oak_wood" => {
            solid(T_PALE_OAK_LOG_TOP, T_PALE_OAK_LOG_SIDE, T_PALE_OAK_LOG_TOP)
        }
        "acacia_log" | "acacia_wood" | "stripped_acacia_log" | "stripped_acacia_wood" => {
            solid(T_ACACIA_LOG_TOP, T_ACACIA_LOG_SIDE, T_ACACIA_LOG_TOP)
        }
        "jungle_log" | "jungle_wood" | "stripped_jungle_log" | "stripped_jungle_wood" => {
            solid(T_JUNGLE_LOG_TOP, T_JUNGLE_LOG_SIDE, T_JUNGLE_LOG_TOP)
        }
        "cherry_log" | "cherry_wood" | "stripped_cherry_log" | "stripped_cherry_wood" => {
            solid(T_CHERRY_LOG_TOP, T_CHERRY_LOG_SIDE, T_CHERRY_LOG_TOP)
        }
        "mangrove_log" | "mangrove_wood" | "stripped_mangrove_log" | "stripped_mangrove_wood" => {
            solid(T_MANGROVE_LOG_TOP, T_MANGROVE_LOG_SIDE, T_MANGROVE_LOG_TOP)
        }
        "mangrove_roots" => leaf(T_MANGROVE_LOG_SIDE, TintKind::None),

        // Leaves (Fancy Cutout with authentic Minecraft tinting!)
        "oak_leaves" | "azalea_leaves" | "flowering_azalea_leaves" => {
            leaf(T_OAK_LEAVES, TintKind::BiomeFoliage)
        }
        "birch_leaves" => leaf(T_BIRCH_LEAVES, TintKind::Fixed([128, 167, 85])),
        "spruce_leaves" => leaf(T_SPRUCE_LEAVES, TintKind::Fixed([97, 153, 97])),
        "dark_oak_leaves" => leaf(T_DARK_OAK_LEAVES, TintKind::BiomeFoliage),
        "pale_oak_leaves" => leaf(T_PALE_OAK_LEAVES, TintKind::None),
        "acacia_leaves" => leaf(T_ACACIA_LEAVES, TintKind::BiomeFoliage),
        "jungle_leaves" => leaf(T_JUNGLE_LEAVES, TintKind::BiomeFoliage),
        "cherry_leaves" => leaf(T_CHERRY_LEAVES, TintKind::None),
        "mangrove_leaves" => leaf(T_MANGROVE_LEAVES, TintKind::Fixed([146, 198, 73])),

        // Giant Mushrooms & Cactus
        "mushroom_stem" => solid_all(T_MUSHROOM_STEM),
        "red_mushroom_block" => solid_all(T_RED_MUSHROOM_CAP),
        "brown_mushroom_block" => solid_all(T_BROWN_MUSHROOM_CAP),
        "cactus" => solid(T_CACTUS_TOP, T_CACTUS_SIDE, T_CACTUS_TOP),

        // Village & Structure Architecture
        "oak_planks" | "oak_stairs" | "oak_slab" | "oak_fence" | "oak_fence_gate"
        | "oak_trapdoor" | "oak_pressure_plate" | "jungle_planks" | "jungle_stairs"
        | "jungle_slab" | "composter" | "barrel" | "chest" | "trapped_chest" | "lectern"
        | "loom" | "cartography_table" | "fletching_table" => solid_all(T_OAK_PLANKS),
        "spruce_planks" | "spruce_stairs" | "spruce_slab" | "spruce_fence"
        | "spruce_fence_gate" | "spruce_trapdoor" => solid_all(T_SPRUCE_PLANKS),
        "birch_planks" | "birch_stairs" | "birch_slab" | "birch_fence" | "birch_trapdoor" => {
            solid_all(T_BIRCH_PLANKS)
        }
        "acacia_planks" | "acacia_stairs" | "acacia_slab" | "acacia_fence" | "acacia_trapdoor" => {
            solid_all(T_ACACIA_PLANKS)
        }
        "dark_oak_planks" | "dark_oak_stairs" | "dark_oak_slab" | "dark_oak_fence"
        | "dark_oak_trapdoor" | "mangrove_planks" | "pale_oak_planks" => {
            solid_all(T_DARK_OAK_PLANKS)
        }
        "cherry_planks" | "cherry_stairs" | "cherry_slab" => {
            tinted(T_BIRCH_PLANKS, [238, 178, 186])
        }
        "hay_block" => solid(T_HAY_TOP, T_HAY_SIDE, T_HAY_TOP),
        "bookshelf" | "chiseled_bookshelf" => solid(T_OAK_PLANKS, T_BOOKSHELF, T_OAK_PLANKS),
        "crafting_table" => solid(T_CRAFTING_TOP, T_OAK_PLANKS, T_OAK_PLANKS),
        "furnace" | "blast_furnace" | "smoker" | "dispenser" | "dropper" | "stonecutter"
        | "smithing_table" | "cauldron" | "water_cauldron" | "grindstone" => {
            solid(T_STONE, T_FURNACE_FRONT, T_STONE)
        }
        "pumpkin" | "carved_pumpkin" | "melon" => {
            solid(T_PUMPKIN_TOP, T_PUMPKIN_SIDE, T_PUMPKIN_TOP)
        }
        "glass" | "glass_pane" | "iron_bars" | "spawner" | "trial_spawner" | "vault" | "cobweb" => {
            leaf(T_GLASS, TintKind::None)
        }
        "oak_door" | "birch_door" | "acacia_door" | "jungle_door" => {
            let top = bs.property("half") == Some("upper");
            leaf(
                if top { T_OAK_DOOR_TOP } else { T_OAK_DOOR_BOT },
                TintKind::None,
            )
        }
        "spruce_door" | "dark_oak_door" | "mangrove_door" | "iron_door" => {
            let top = bs.property("half") == Some("upper");
            leaf(
                if top {
                    T_SPRUCE_DOOR_TOP
                } else {
                    T_SPRUCE_DOOR_BOT
                },
                TintKind::None,
            )
        }
        "bell" => solid_all(T_GOLD_BLOCK),

        // Cross-mesh Flora, Flowers, Crops & Ground Cover
        "short_grass" | "short_dry_grass" => flora(T_SHORT_GRASS, TintKind::GrassTop),
        "tall_grass" | "tall_dry_grass" => {
            let top = bs.property("half") == Some("upper");
            flora(
                if top {
                    T_TALL_GRASS_TOP
                } else {
                    T_TALL_GRASS_BOT
                },
                TintKind::GrassTop,
            )
        }
        "fern" | "large_fern" => flora(T_FERN, TintKind::GrassTop),
        "dandelion" => flora(T_DANDELION, TintKind::None),
        "poppy" | "red_tulip" | "rose_bush" => flora(T_POPPY, TintKind::None),
        "oxeye_daisy" | "white_tulip" | "lily_of_the_valley" => {
            flora(T_OXEYE_DAISY, TintKind::None)
        }
        "cornflower" | "blue_orchid" => flora(T_CORNFLOWER, TintKind::None),
        "azure_bluet" | "allium" | "lilac" | "peony" | "pink_tulip" | "orange_tulip" => {
            flora(T_AZURE_BLUET, TintKind::None)
        }
        "sunflower" => flora(T_SUNFLOWER_FRONT, TintKind::None),
        "pink_petals" => ground(T_PINK_PETALS),
        "wildflowers" => ground(T_WILDFLOWERS),
        "leaf_litter" => ground(T_LEAF_LITTER),
        "sugar_cane" => flora(T_SUGAR_CANE, TintKind::GrassTop),
        "bamboo" | "bamboo_sapling" => flora(T_BAMBOO_STALK, TintKind::None),
        "dead_bush" | "bush" | "firefly_bush" | "cactus_flower" => {
            flora(T_DEAD_BUSH, TintKind::None)
        }
        "lily_pad" => BlockVisual {
            shape: VisualShape::FlatGround,
            top_tile: T_LILY_PAD,
            side_tile: T_LILY_PAD,
            bot_tile: T_LILY_PAD,
            tint: TintKind::Fixed([55, 130, 50]),
            emissive: false,
            waterlogged: false,
        },
        "red_mushroom" => flora(T_RED_MUSHROOM, TintKind::None),
        "brown_mushroom" => flora(T_BROWN_MUSHROOM, TintKind::None),
        "sweet_berry_bush" => flora(T_SWEET_BERRY_BUSH, TintKind::None),
        "wheat" | "carrots" | "potatoes" | "beetroots" => flora(T_WHEAT_MATURE, TintKind::None),
        // Inherently underwater plants (always waterlogged in Minecraft — no waterlogged blockstate property)
        "kelp" => waterlogged_flora(T_KELP, TintKind::None),
        "kelp_plant" => waterlogged_flora(T_KELP_PLANT, TintKind::None),
        "seagrass" => waterlogged_flora(T_SEAGRASS, TintKind::None),
        "tall_seagrass" => {
            let top = bs.property("half") == Some("upper");
            waterlogged_flora(
                if top {
                    T_TALL_SEAGRASS_TOP
                } else {
                    T_TALL_SEAGRASS_BOT
                },
                TintKind::None,
            )
        }
        // `sea_pickle` carries an explicit `waterlogged` property handled in `build_block_visual_lut`.
        "sea_pickle" => flora(T_SEAGRASS, TintKind::Fixed([126, 186, 94])),
        "glow_lichen" => BlockVisual {
            shape: VisualShape::CrossFlora,
            top_tile: T_GLOW_LICHEN,
            side_tile: T_GLOW_LICHEN,
            bot_tile: T_GLOW_LICHEN,
            tint: TintKind::None,
            emissive: true,
            waterlogged: false,
        },
        "vine" | "cave_vines" | "cave_vines_plant" | "hanging_roots" | "pale_hanging_moss" => {
            flora(T_FERN, TintKind::BiomeFoliage)
        }

        // Pattern-matched families (colored wool, beds, carpets, concrete, terracotta, glass, saplings)
        _ => {
            if let Some(rgb) = color_prefix_rgb(short) {
                if short.ends_with("_carpet") {
                    BlockVisual {
                        shape: VisualShape::FlatGround,
                        top_tile: T_SOLID_WHITE,
                        side_tile: T_SOLID_WHITE,
                        bot_tile: T_SOLID_WHITE,
                        tint: TintKind::Fixed(rgb),
                        emissive: false,
                        waterlogged: false,
                    }
                } else if short.contains("glass") {
                    leaf(T_GLASS, TintKind::Fixed(rgb))
                } else if short.ends_with("_terracotta") {
                    tinted(T_TERRACOTTA_WHITE, rgb)
                } else {
                    tinted(T_SOLID_WHITE, rgb)
                }
            } else if short.ends_with("_sapling")
                || short.contains("coral")
                || short.contains("rail")
                || short.contains("flower")
            {
                flora(T_SHORT_GRASS, TintKind::GrassTop)
            } else if short.contains("copper") {
                tinted(T_STONE_BRICKS, [186, 108, 76])
            } else if short.contains("sign")
                || short.contains("button")
                || short.contains("ladder")
                || short.contains("tripwire")
                || short.contains("lever")
                || short.contains("banner")
            {
                AIR_VISUAL
            } else if bs.physics().solid {
                solid_all(T_STONE)
            } else {
                AIR_VISUAL
            }
        }
    }
}

fn color_prefix_rgb(name: &str) -> Option<[u8; 3]> {
    if name.starts_with("white_") {
        Some([238, 240, 242])
    } else if name.starts_with("orange_") {
        Some([235, 128, 36])
    } else if name.starts_with("magenta_") {
        Some([198, 78, 186])
    } else if name.starts_with("light_blue_") {
        Some([94, 178, 224])
    } else if name.starts_with("yellow_") {
        Some([242, 208, 56])
    } else if name.starts_with("lime_") {
        Some([126, 202, 42])
    } else if name.starts_with("pink_") {
        Some([240, 146, 176])
    } else if name.starts_with("gray_") {
        Some([78, 84, 88])
    } else if name.starts_with("light_gray_") {
        Some([162, 164, 160])
    } else if name.starts_with("cyan_") {
        Some([36, 148, 158])
    } else if name.starts_with("purple_") {
        Some([136, 56, 186])
    } else if name.starts_with("blue_") {
        Some([56, 74, 174])
    } else if name.starts_with("brown_") {
        Some([126, 82, 48])
    } else if name.starts_with("green_") {
        Some([88, 126, 40])
    } else if name.starts_with("red_") {
        Some([186, 48, 44])
    } else if name.starts_with("black_") {
        Some([32, 34, 40])
    } else {
        None
    }
}

#[inline]
fn biome_water_rgb(b: BiomeId) -> [u8; 3] {
    match b {
        BiomeId::WarmOcean => [67, 213, 238],
        BiomeId::LukewarmOcean | BiomeId::DeepLukewarmOcean => [69, 173, 242],
        BiomeId::ColdOcean | BiomeId::DeepColdOcean => [61, 87, 214],
        BiomeId::FrozenOcean | BiomeId::DeepFrozenOcean | BiomeId::FrozenRiver => [57, 56, 201],
        BiomeId::Swamp => [97, 123, 100],
        BiomeId::MangroveSwamp => [58, 122, 106],
        BiomeId::Meadow => [14, 78, 207],
        BiomeId::CherryGrove => [93, 183, 239],
        _ => [63, 118, 228],
    }
}

// ---------------------------------------------------------------------------
// Reusable ±1 cross-chunk occupancy/visibility layer masks.
//
// Every neighbor query made by the mesher is at a horizontal offset in
// `-1..=16` and a Y offset in `-1..=1`. Three rotated 18×18 layer masks
// (Y-1, Y, Y+1), classified through a compact precomputed flags table, answer
// every face-cull, AO, water-boundary and whole-row occlusion test without
// re-resolving chunk/section indices or the block-visual LUT per query.
// ---------------------------------------------------------------------------

const VIS_OPAQUE: u8 = 1 << 0;
const VIS_WATER_LIKE: u8 = 1 << 1;
const VIS_CUBE: u8 = 1 << 2;
const VIS_VISIBLE: u8 = 1 << 3;
const LAYER_WIDTH: usize = 18;
const LAYER_CELLS: usize = LAYER_WIDTH * LAYER_WIDTH;
type LayerMask = [u8; LAYER_CELLS];

/// One padded `18×18` block layer plus row bitmasks derived while filling it.
///
/// `opaque_rows`, `cube_rows` and `visible_rows` hold one 18-bit row each
/// (`bit k` = padded `x = k - 1`), so whole rows of buried cubes and empty
/// rows can be tested without touching the per-cell occupancy array.
#[derive(Clone, Copy)]
struct Layer {
    cells: LayerMask,
    opaque_rows: [u32; LAYER_WIDTH],
    cube_rows: [u32; LAYER_WIDTH],
    visible_rows: [u32; LAYER_WIDTH],
}

impl Layer {
    const ZERO: Self = Self {
        cells: [0; LAYER_CELLS],
        opaque_rows: [0; LAYER_WIDTH],
        cube_rows: [0; LAYER_WIDTH],
        visible_rows: [0; LAYER_WIDTH],
    };

    fn clear(&mut self) {
        *self = Self::ZERO;
    }
}

#[inline(always)]
fn layer_at(layer: &Layer, lx: i32, lz: i32) -> u8 {
    layer.cells[((lz + 1) as usize) * LAYER_WIDTH + (lx + 1) as usize]
}

#[inline(always)]
fn visual_flags(vis: BlockVisual) -> u8 {
    let mut flags = 0u8;
    if vis.is_opaque_occluder() {
        flags |= VIS_OPAQUE;
    }
    if vis.is_water_like() {
        flags |= VIS_WATER_LIKE;
    }
    match vis.shape {
        VisualShape::Air => {}
        VisualShape::SolidCube | VisualShape::CutoutCube | VisualShape::Lava => {
            flags |= VIS_CUBE | VIS_VISIBLE;
        }
        VisualShape::Water | VisualShape::CrossFlora | VisualShape::FlatGround => {
            flags |= VIS_VISIBLE;
        }
    }
    flags
}

static STATE_FLAGS_LUT: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let mut flags: Vec<u8> = BLOCK_VISUAL_LUT.iter().map(|&v| visual_flags(v)).collect();
    // Raw state 0 is air/empty regardless of the visual LUT entry.
    if let Some(first) = flags.first_mut() {
        *first = 0;
    }
    flags
});

#[inline(always)]
fn state_flag(raw: u16, flags_lut: &[u8]) -> u8 {
    flags_lut.get(raw as usize).copied().unwrap_or(0)
}

fn highest_non_empty_section(chunk: &ProtoChunkSections) -> Option<usize> {
    let section_count = (chunk.height.max(0) / 16) as usize;
    for section_i in (0..section_count).rev() {
        let Some(section) = chunk.raw_section_opt(section_i) else {
            continue;
        };
        if section.iter().any(|&raw| raw != 0) {
            return Some(section_i);
        }
    }
    None
}

fn fill_layer(
    layer: &mut Layer,
    grid: &[&ProtoChunkSections; 9],
    y: i32,
    min_y: i32,
    max_world_y: i32,
    flags_lut: &[u8],
) {
    if y < min_y || y > max_world_y {
        layer.clear();
        return;
    }

    // Resolve each of the 9 chunks' raw section containing `y` once per layer.
    let mut sections: [Option<(&[u16; 4096], usize)>; 9] = [None; 9];
    for (i, &chunk) in grid.iter().enumerate() {
        let rel_y = y - chunk.min_y;
        if rel_y < 0 || rel_y >= chunk.height {
            continue;
        }
        let section_i = (rel_y >> 4) as usize;
        if let Some(section) = chunk.raw_section_opt(section_i) {
            sections[i] = Some((section, ((y as usize) & 15) << 8));
        }
    }

    for zi in 0..LAYER_WIDTH {
        let z = zi as i32 - 1;
        let (oz, lz) = if z < 0 {
            (0usize, 15usize)
        } else if z >= 16 {
            (2usize, 0usize)
        } else {
            (1usize, z as usize)
        };
        let z_off = lz << 4;
        let row_base = zi * LAYER_WIDTH;
        let sec_row = oz * 3;

        let mut opaque_row = 0u32;
        let mut cube_row = 0u32;
        let mut visible_row = 0u32;

        // Left padding column (`x = -1`) comes from the west chunk's `x = 15`.
        let flags = match sections[sec_row] {
            Some((section, y_off)) => state_flag(section[y_off | z_off | 15], flags_lut),
            None => 0,
        };
        layer.cells[row_base] = flags;
        if flags & VIS_OPAQUE != 0 {
            opaque_row |= 1;
        }
        if flags & VIS_CUBE != 0 {
            cube_row |= 1;
        }
        if flags & VIS_VISIBLE != 0 {
            visible_row |= 1;
        }

        // Center 16 columns are one contiguous row of the center chunk section.
        if let Some((section, y_off)) = sections[sec_row + 1] {
            let base = y_off | z_off;
            for lx in 0..16 {
                let flags = state_flag(section[base | lx], flags_lut);
                layer.cells[row_base + 1 + lx] = flags;
                let bit = 1u32 << (lx + 1);
                if flags & VIS_OPAQUE != 0 {
                    opaque_row |= bit;
                }
                if flags & VIS_CUBE != 0 {
                    cube_row |= bit;
                }
                if flags & VIS_VISIBLE != 0 {
                    visible_row |= bit;
                }
            }
        } else {
            layer.cells[row_base + 1..row_base + 17].fill(0);
        }

        // Right padding column (`x = 16`) comes from the east chunk's `x = 0`.
        let flags = match sections[sec_row + 2] {
            Some((section, y_off)) => state_flag(section[y_off | z_off], flags_lut),
            None => 0,
        };
        layer.cells[row_base + 17] = flags;
        if flags & VIS_OPAQUE != 0 {
            opaque_row |= 1 << 17;
        }
        if flags & VIS_CUBE != 0 {
            cube_row |= 1 << 17;
        }
        if flags & VIS_VISIBLE != 0 {
            visible_row |= 1 << 17;
        }

        layer.opaque_rows[zi] = opaque_row;
        layer.cube_rows[zi] = cube_row;
        layer.visible_rows[zi] = visible_row;
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_water_boundaries(
    water: &mut Vec<VoxelVertex>,
    prev: &Layer,
    curr: &Layer,
    next: &Layer,
    lxi: i32,
    lzi: i32,
    y: i32,
    min_y: i32,
    wx: f32,
    yf: f32,
    wz: f32,
    biome: BiomeId,
) {
    let rgb = biome_water_rgb(biome);
    // Top water surface exposed when block above is neither water/waterlogged nor opaque.
    let above = layer_at(next, lxi, lzi);
    if above & (VIS_WATER_LIKE | VIS_OPAQUE) == 0 {
        emit_water_top(water, wx, yf + 0.88, wz, rgb);
    }
    // Bottom water face when exposed above air/caves (e.g., underground aquifers viewed from below).
    if y > min_y {
        let below = layer_at(prev, lxi, lzi);
        if below & (VIS_WATER_LIKE | VIS_OPAQUE) == 0 {
            emit_cube_face(water, wx, yf, wz, 1, atlas::T_WATER, rgb, 180, 1, [1.0; 4]);
        }
    }
    // Side faces ONLY where neighbor is neither water/waterlogged nor opaque (zero walls around kelp/seagrass!).
    const WATER_SIDES: [(i32, i32, u8); 4] = [(1, 0, 2), (-1, 0, 3), (0, 1, 4), (0, -1, 5)];
    for &(dx, dz, face) in &WATER_SIDES {
        let nb = layer_at(curr, lxi + dx, lzi + dz);
        if nb & (VIS_WATER_LIKE | VIS_OPAQUE) == 0 {
            emit_cube_face(
                water,
                wx,
                yf,
                wz,
                face,
                atlas::T_WATER,
                rgb,
                186,
                1, // water flag
                [1.0; 4],
            );
        }
    }
}

/// Mesh the center chunk (`grid[4]`) from the z-major NW..SE 3×3 neighbor grid.
///
/// Emits exactly four vertices per quad (`[0,1,2,0,2,3]` implied triangles);
/// a flipped AO diagonal rotates the quad start vertex instead of duplicating
/// geometry.
pub(crate) fn mesh_chunk(
    grid: [&mc_worldgen::chunk::ProtoChunkSections; 9],
    cfg: Voxel3DConfig,
) -> crate::voxel3d::ChunkMesh3D {
    mesh_chunk_impl::<true>(grid, cfg)
}

fn mesh_chunk_impl<const SKIP_OCCLUDED: bool>(
    grid: [&mc_worldgen::chunk::ProtoChunkSections; 9],
    cfg: Voxel3DConfig,
) -> crate::voxel3d::ChunkMesh3D {
    let center = grid[4];
    let cx = center.chunk_x;
    let cz = center.chunk_z;
    let mut mesh = ChunkMesh3D {
        cx,
        cz,
        opaque: Vec::with_capacity(4096),
        water: Vec::with_capacity(512),
    };
    let lut: &[BlockVisual] = &BLOCK_VISUAL_LUT;
    let flags_lut: &[u8] = &STATE_FLAGS_LUT;

    let min_y = center.min_y;
    let max_world_y = (min_y + center.height - 1).min(cfg.y_cut);
    let highest_sec = match highest_non_empty_section(center) {
        Some(s) => s,
        None => return mesh,
    };
    let top_y = (min_y + ((highest_sec as i32 + 1) << 4) - 1).min(max_world_y);
    if top_y < min_y {
        return mesh;
    }

    let section_count = (center.height.max(0) / 16) as usize;
    let max_sec = (((top_y - min_y) as usize) >> 4).min(section_count.saturating_sub(1));
    let min_scan_y = min_y;

    let base_wx = (cx << 4) as f32;
    let base_wz = (cz << 4) as f32;

    let mut layers = [Layer::ZERO; 3];
    let mut prev_i = 0usize;
    let mut curr_i = 1usize;
    let mut next_i = 2usize;
    let mut layers_y: Option<i32> = None;

    for sec_i in 0..=max_sec {
        let Some(sec_arr) = center.raw_section_opt(sec_i) else {
            continue;
        };
        let sec_base_y = min_y + ((sec_i as i32) << 4);
        let biome_sec = center.biome_section(sec_i);

        for ly in 0..16usize {
            let y = sec_base_y + ly as i32;
            if y < min_scan_y || y > top_y {
                continue;
            }

            if layers_y != Some(y - 1) {
                fill_layer(&mut layers[0], &grid, y - 1, min_y, max_world_y, flags_lut);
                fill_layer(&mut layers[1], &grid, y, min_y, max_world_y, flags_lut);
                prev_i = 0;
                curr_i = 1;
                next_i = 2;
            } else {
                let new_next = prev_i;
                prev_i = curr_i;
                curr_i = next_i;
                next_i = new_next;
            }
            fill_layer(
                &mut layers[next_i],
                &grid,
                y + 1,
                min_y,
                max_world_y,
                flags_lut,
            );
            layers_y = Some(y);
            let prev = &layers[prev_i];
            let curr = &layers[curr_i];
            let next = &layers[next_i];

            let yf = y as f32;
            let qy = ly >> 2;
            let y_off = ly << 8;

            for lz in 0..16usize {
                let qz = lz >> 2;
                let z_off = y_off | (lz << 4);
                let wz = base_wz + lz as f32;
                let lzi = lz as i32;
                // Skip empty cells and (when enabled) cube shapes whose six
                // neighbors are opaque: all faces are culled and any water
                // boundary is suppressed by those same opaque neighbors. Skipped
                // cubes stay in the masks for neighbor AO/face culling.
                let mut lx_mask = if SKIP_OCCLUDED {
                    let curr_row = curr.opaque_rows[lz + 1];
                    let all_opaque = ((curr_row & 0xFFFF) as u16)
                        & ((curr_row >> 2) as u16)
                        & ((curr.opaque_rows[lz] >> 1) as u16)
                        & ((curr.opaque_rows[lz + 2] >> 1) as u16)
                        & ((prev.opaque_rows[lz + 1] >> 1) as u16)
                        & ((next.opaque_rows[lz + 1] >> 1) as u16);
                    let visible = (curr.visible_rows[lz + 1] >> 1) as u16;
                    let cubes = (curr.cube_rows[lz + 1] >> 1) as u16;
                    visible & !(cubes & all_opaque)
                } else {
                    0xFFFF
                };

                while lx_mask != 0 {
                    let lx = lx_mask.trailing_zeros() as usize;
                    lx_mask &= lx_mask - 1;
                    let idx = z_off | lx;
                    let raw = sec_arr[idx];
                    if raw == 0 {
                        continue;
                    }
                    let vis = lut.get(raw as usize).copied().unwrap_or(AIR_VISUAL);
                    if vis.shape == VisualShape::Air {
                        continue;
                    }
                    if vis.shape == VisualShape::Water && !cfg.show_water {
                        continue;
                    }

                    let lxi = lx as i32;
                    let wx = base_wx + lx as f32;
                    let qx = lx >> 2;
                    let mc_b = biome_sec[(qy << 4) | (qz << 2) | qx];
                    let biome = mc_biome_to_seedmap(mc_b);

                    match vis.shape {
                        VisualShape::CrossFlora => {
                            let rgb = resolve_tint(vis.tint, biome, 0);
                            let flags = 2u8 | if vis.emissive { 4 } else { 0 };
                            // Stacked underwater stalks (`kelp_plant`, `tall_seagrass` lower) reach full 1.0
                            // height so segments connect seamlessly; top-of-water tips stay at 0.86 below
                            // the 0.88 water surface!
                            let top_h = if vis.waterlogged {
                                if layer_at(next, lxi, lzi) & VIS_WATER_LIKE != 0 {
                                    1.0
                                } else {
                                    0.86
                                }
                            } else {
                                0.92
                            };
                            emit_cross_flora(
                                &mut mesh.opaque,
                                wx,
                                yf,
                                wz,
                                vis.side_tile,
                                rgb,
                                flags,
                                top_h,
                            );
                            if vis.waterlogged && cfg.show_water {
                                emit_water_boundaries(
                                    &mut mesh.water,
                                    prev,
                                    curr,
                                    next,
                                    lxi,
                                    lzi,
                                    y,
                                    min_y,
                                    wx,
                                    yf,
                                    wz,
                                    biome,
                                );
                            }
                        }
                        VisualShape::FlatGround => {
                            let rgb = resolve_tint(vis.tint, biome, 0);
                            // Alpha cutout is a property of the texture, not the tint.
                            let flags = match vis.top_tile {
                                atlas::T_LILY_PAD
                                | atlas::T_PINK_PETALS
                                | atlas::T_LEAF_LITTER
                                | atlas::T_WILDFLOWERS => 2,
                                _ => 0,
                            };
                            emit_flat_quad(
                                &mut mesh.opaque,
                                wx,
                                yf + 0.08,
                                wz,
                                vis.top_tile,
                                rgb,
                                flags,
                            );
                            if vis.waterlogged && cfg.show_water {
                                emit_water_boundaries(
                                    &mut mesh.water,
                                    prev,
                                    curr,
                                    next,
                                    lxi,
                                    lzi,
                                    y,
                                    min_y,
                                    wx,
                                    yf,
                                    wz,
                                    biome,
                                );
                            }
                        }
                        VisualShape::Water => {
                            emit_water_boundaries(
                                &mut mesh.water,
                                &prev,
                                &curr,
                                &next,
                                lxi,
                                lzi,
                                y,
                                min_y,
                                wx,
                                yf,
                                wz,
                                biome,
                            );
                        }
                        VisualShape::SolidCube | VisualShape::CutoutCube | VisualShape::Lava => {
                            let is_cutout = vis.shape == VisualShape::CutoutCube;
                            let mat_flags = (if is_cutout { 2 } else { 0 })
                                | (if vis.emissive { 4 } else { 0 });

                            // 6 faces: 0=+Y, 1=-Y, 2=+X, 3=-X, 4=+Z, 5=-Z
                            const DIRS: [(i32, i32, i32, u8); 6] = [
                                (0, 1, 0, 0),
                                (0, -1, 0, 1),
                                (1, 0, 0, 2),
                                (-1, 0, 0, 3),
                                (0, 0, 1, 4),
                                (0, 0, -1, 5),
                            ];
                            let is_occluder = |ax: i32, ay: i32, az: i32| -> bool {
                                let layer = if ay > y {
                                    next
                                } else if ay < y {
                                    prev
                                } else {
                                    curr
                                };
                                layer_at(layer, ax, az) & VIS_OPAQUE != 0
                            };
                            for &(dx, dy, dz, face) in &DIRS {
                                // Skip unreachable bottom-of-world void faces at `y == min_y` (-64).
                                if face == 1 && y == min_y {
                                    continue;
                                }
                                let nb = match dy {
                                    -1 => layer_at(prev, lxi + dx, lzi + dz),
                                    1 => layer_at(next, lxi + dx, lzi + dz),
                                    _ => layer_at(curr, lxi + dx, lzi + dz),
                                };
                                // Cull faces hidden behind opaque cubes
                                if nb & VIS_OPAQUE != 0 {
                                    continue;
                                }
                                let tile = match face {
                                    0 => vis.top_tile,
                                    1 => vis.bot_tile,
                                    _ => vis.side_tile,
                                };
                                let tint = if vis.tint == TintKind::GrassTop && face != 0 {
                                    TintKind::None
                                } else {
                                    vis.tint
                                };
                                let rgb = resolve_tint(tint, biome, face);
                                let ao = if cfg.ambient_occlusion && !vis.emissive {
                                    compute_face_ao(&is_occluder, lxi, y, lzi, face)
                                } else {
                                    [1.0; 4]
                                };
                                emit_cube_face(
                                    &mut mesh.opaque,
                                    wx,
                                    yf,
                                    wz,
                                    face,
                                    tile,
                                    rgb,
                                    255,
                                    mat_flags,
                                    ao,
                                );
                            }
                            if vis.waterlogged && is_cutout && cfg.show_water {
                                emit_water_boundaries(
                                    &mut mesh.water,
                                    prev,
                                    curr,
                                    next,
                                    lxi,
                                    lzi,
                                    y,
                                    min_y,
                                    wx,
                                    yf,
                                    wz,
                                    biome,
                                );
                            }
                        }
                        VisualShape::Air => {}
                    }
                }
            }
        }
    }

    mesh
}

#[inline]
fn resolve_tint(tint: TintKind, biome: BiomeId, face: u8) -> [u8; 3] {
    match tint {
        TintKind::None => [255, 255, 255],
        TintKind::GrassTop => {
            if face == 0 {
                biome_grass_rgb(biome)
            } else {
                [255, 255, 255]
            }
        }
        TintKind::BiomeFoliage => biome_leaf_rgb(biome),
        TintKind::Water => biome_water_rgb(biome),
        TintKind::Fixed(rgb) => rgb,
    }
}

#[inline]
fn ao_factor(side1: bool, side2: bool, corner: bool) -> f32 {
    let occ = if side1 && side2 {
        3
    } else {
        (side1 as u8) + (side2 as u8) + (corner as u8)
    };
    match occ {
        0 => 1.0,
        1 => 0.80,
        2 => 0.62,
        _ => 0.45,
    }
}

#[inline]
fn compute_face_ao(
    occ: &impl Fn(i32, i32, i32) -> bool,
    x: i32,
    y: i32,
    z: i32,
    face: u8,
) -> [f32; 4] {
    match face {
        // +Y: corners (0,0), (0,1), (1,1), (1,0) in (x, z)
        0 => {
            let yy = y + 1;
            let xm = occ(x - 1, yy, z);
            let xp = occ(x + 1, yy, z);
            let zm = occ(x, yy, z - 1);
            let zp = occ(x, yy, z + 1);
            [
                ao_factor(xm, zm, occ(x - 1, yy, z - 1)),
                ao_factor(xm, zp, occ(x - 1, yy, z + 1)),
                ao_factor(xp, zp, occ(x + 1, yy, z + 1)),
                ao_factor(xp, zm, occ(x + 1, yy, z - 1)),
            ]
        }
        // -Y
        1 => [0.85; 4],
        // +X: corners (z=1,y=1), (z=1,y=0), (z=0,y=0), (z=0,y=1)
        2 => {
            let xx = x + 1;
            let yp = occ(xx, y + 1, z);
            let ym = occ(xx, y - 1, z);
            let zp = occ(xx, y, z + 1);
            let zm = occ(xx, y, z - 1);
            [
                ao_factor(zp, yp, occ(xx, y + 1, z + 1)),
                ao_factor(zp, ym, occ(xx, y - 1, z + 1)),
                ao_factor(zm, ym, occ(xx, y - 1, z - 1)),
                ao_factor(zm, yp, occ(xx, y + 1, z - 1)),
            ]
        }
        // -X: corners (z=0,y=1), (z=0,y=0), (z=1,y=0), (z=1,y=1)
        3 => {
            let xx = x - 1;
            let yp = occ(xx, y + 1, z);
            let ym = occ(xx, y - 1, z);
            let zp = occ(xx, y, z + 1);
            let zm = occ(xx, y, z - 1);
            [
                ao_factor(zm, yp, occ(xx, y + 1, z - 1)),
                ao_factor(zm, ym, occ(xx, y - 1, z - 1)),
                ao_factor(zp, ym, occ(xx, y - 1, z + 1)),
                ao_factor(zp, yp, occ(xx, y + 1, z + 1)),
            ]
        }
        // +Z: corners (x=0,y=1), (x=0,y=0), (x=1,y=0), (x=1,y=1)
        4 => {
            let zz = z + 1;
            let yp = occ(x, y + 1, zz);
            let ym = occ(x, y - 1, zz);
            let xp = occ(x + 1, y, zz);
            let xm = occ(x - 1, y, zz);
            [
                ao_factor(xm, yp, occ(x - 1, y + 1, zz)),
                ao_factor(xm, ym, occ(x - 1, y - 1, zz)),
                ao_factor(xp, ym, occ(x + 1, y - 1, zz)),
                ao_factor(xp, yp, occ(x + 1, y + 1, zz)),
            ]
        }
        // -Z: corners (x=1,y=1), (x=1,y=0), (x=0,y=0), (x=0,y=1)
        _ => {
            let zz = z - 1;
            let yp = occ(x, y + 1, zz);
            let ym = occ(x, y - 1, zz);
            let xp = occ(x + 1, y, zz);
            let xm = occ(x - 1, y, zz);
            [
                ao_factor(xp, yp, occ(x + 1, y + 1, zz)),
                ao_factor(xp, ym, occ(x + 1, y - 1, zz)),
                ao_factor(xm, ym, occ(x - 1, y - 1, zz)),
                ao_factor(xm, yp, occ(x - 1, y + 1, zz)),
            ]
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn emit_cube_face(
    out: &mut Vec<VoxelVertex>,
    x: f32,
    y: f32,
    z: f32,
    face: u8,
    tile: u8,
    rgb: [u8; 3],
    alpha: u8,
    flags: u8,
    ao: [f32; 4],
) {
    // Classic Minecraft directional face brightness: top=1.0, Z-sides=0.84, X-sides=0.72, bottom=0.52.
    let face_shade = match face {
        0 => 1.00f32,
        1 => 0.52,
        2 => 0.78,
        3 => 0.68,
        4 => 0.88,
        _ => 0.80,
    };

    let (p, uv): ([[f32; 3]; 4], [[u8; 2]; 4]) = match face {
        // +Y (CCW viewed from above)
        0 => (
            [
                [x, y + 1.0, z],
                [x, y + 1.0, z + 1.0],
                [x + 1.0, y + 1.0, z + 1.0],
                [x + 1.0, y + 1.0, z],
            ],
            [[0, 0], [0, 1], [1, 1], [1, 0]],
        ),
        // -Y (CCW viewed from below)
        1 => (
            [
                [x, y, z + 1.0],
                [x, y, z],
                [x + 1.0, y, z],
                [x + 1.0, y, z + 1.0],
            ],
            [[0, 0], [0, 1], [1, 1], [1, 0]],
        ),
        // +X
        2 => (
            [
                [x + 1.0, y + 1.0, z + 1.0],
                [x + 1.0, y, z + 1.0],
                [x + 1.0, y, z],
                [x + 1.0, y + 1.0, z],
            ],
            [[0, 0], [0, 1], [1, 1], [1, 0]],
        ),
        // -X
        3 => (
            [
                [x, y + 1.0, z],
                [x, y, z],
                [x, y, z + 1.0],
                [x, y + 1.0, z + 1.0],
            ],
            [[0, 0], [0, 1], [1, 1], [1, 0]],
        ),
        // +Z
        4 => (
            [
                [x, y + 1.0, z + 1.0],
                [x, y, z + 1.0],
                [x + 1.0, y, z + 1.0],
                [x + 1.0, y + 1.0, z + 1.0],
            ],
            [[0, 0], [0, 1], [1, 1], [1, 0]],
        ),
        // -Z
        _ => (
            [
                [x + 1.0, y + 1.0, z],
                [x + 1.0, y, z],
                [x, y, z],
                [x, y + 1.0, z],
            ],
            [[0, 0], [0, 1], [1, 1], [1, 0]],
        ),
    };

    let v = |i: usize| {
        let s = face_shade * ao[i];
        VoxelVertex {
            pos: p[i],
            color: [
                (rgb[0] as f32 * s).clamp(0.0, 255.0) as u8,
                (rgb[1] as f32 * s).clamp(0.0, 255.0) as u8,
                (rgb[2] as f32 * s).clamp(0.0, 255.0) as u8,
                alpha,
            ],
            meta: [uv[i][0], uv[i][1], tile, flags],
        }
    };

    // Flip quad diagonal when AO anisotropy warrants smoother gradients.
    if ao[0] + ao[2] >= ao[1] + ao[3] {
        out.push(v(0));
        out.push(v(1));
        out.push(v(2));
        out.push(v(3));
    } else {
        // Same implied diagonal as `[1,2,3,1,3,0]`, rotated start vertex for quad output.
        out.push(v(1));
        out.push(v(2));
        out.push(v(3));
        out.push(v(0));
    }
}

#[inline]
fn emit_water_top(out: &mut Vec<VoxelVertex>, x: f32, y: f32, z: f32, rgb: [u8; 3]) {
    let col = [rgb[0], rgb[1], rgb[2], 192];
    let p = [
        [x, y, z],
        [x, y, z + 1.0],
        [x + 1.0, y, z + 1.0],
        [x + 1.0, y, z],
    ];
    let uv = [[0u8, 0], [0, 1], [1, 1], [1, 0]];
    let v = |i: usize| VoxelVertex {
        pos: p[i],
        color: col,
        meta: [uv[i][0], uv[i][1], atlas::T_WATER, 1],
    };
    out.push(v(0));
    out.push(v(1));
    out.push(v(2));
    out.push(v(3));
}

#[inline]
fn emit_flat_quad(
    out: &mut Vec<VoxelVertex>,
    x: f32,
    y: f32,
    z: f32,
    tile: u8,
    rgb: [u8; 3],
    flags: u8,
) {
    let col = [rgb[0], rgb[1], rgb[2], 255];
    let p = [
        [x, y, z],
        [x, y, z + 1.0],
        [x + 1.0, y, z + 1.0],
        [x + 1.0, y, z],
    ];
    let uv = [[0u8, 0], [0, 1], [1, 1], [1, 0]];
    let v = |i: usize| VoxelVertex {
        pos: p[i],
        color: col,
        meta: [uv[i][0], uv[i][1], tile, flags],
    };
    out.push(v(0));
    out.push(v(1));
    out.push(v(2));
    out.push(v(3));
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn emit_cross_flora(
    out: &mut Vec<VoxelVertex>,
    x: f32,
    y: f32,
    z: f32,
    tile: u8,
    rgb: [u8; 3],
    flags: u8,
    top_h: f32,
) {
    let col = [
        (rgb[0] as f32 * 0.94) as u8,
        (rgb[1] as f32 * 0.94) as u8,
        (rgb[2] as f32 * 0.94) as u8,
        255,
    ];
    let m = 0.14f32;
    let x0 = x + m;
    let x1 = x + 1.0 - m;
    let z0 = z + m;
    let z1 = z + 1.0 - m;
    let y0 = y;
    let y1 = y + top_h;

    // Two double-sided diagonal X planes so flora looks lush from every angle!
    let planes: [[[f32; 3]; 4]; 4] = [
        [[x0, y1, z0], [x0, y0, z0], [x1, y0, z1], [x1, y1, z1]],
        [[x1, y1, z1], [x1, y0, z1], [x0, y0, z0], [x0, y1, z0]],
        [[x0, y1, z1], [x0, y0, z1], [x1, y0, z0], [x1, y1, z0]],
        [[x1, y1, z0], [x1, y0, z0], [x0, y0, z1], [x0, y1, z1]],
    ];
    let uv = [[0u8, 0], [0, 1], [1, 1], [1, 0]];
    for p in &planes {
        let v = |i: usize| VoxelVertex {
            pos: p[i],
            color: col,
            meta: [uv[i][0], uv[i][1], tile, flags],
        };
        out.push(v(0));
        out.push(v(1));
        out.push(v(2));
        out.push(v(3));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vanilla_engine::init_vanilla_data;
    use mc_data::block::state_from_name_and_props;

    fn init() {
        init_vanilla_data().expect("vanilla-data available");
    }

    fn block_state(name: &str) -> BlockState {
        state_from_name_and_props(name, &[]).unwrap_or_else(|| panic!("missing block state {name}"))
    }

    fn make_grid(cx: i32, cz: i32) -> [ProtoChunkSections; 9] {
        std::array::from_fn(|i| {
            let dx = (i % 3) as i32 - 1;
            let dz = (i / 3) as i32 - 1;
            ProtoChunkSections::new(-64, 384, cx + dx, cz + dz)
        })
    }

    fn mesh_grid(grid: &[ProtoChunkSections; 9], cfg: Voxel3DConfig) -> ChunkMesh3D {
        let refs: [&ProtoChunkSections; 9] = std::array::from_fn(|i| &grid[i]);
        mesh_chunk(refs, cfg)
    }

    fn mesh_grid_with_skip<const SKIP: bool>(
        grid: &[ProtoChunkSections; 9],
        cfg: Voxel3DConfig,
    ) -> ChunkMesh3D {
        let refs: [&ProtoChunkSections; 9] = std::array::from_fn(|i| &grid[i]);
        mesh_chunk_impl::<SKIP>(refs, cfg)
    }

    fn assert_same_vertex_stream(a: &[VoxelVertex], b: &[VoxelVertex], stream: &str) {
        assert_eq!(a.len(), b.len(), "{stream} vertex count");
        for (i, (va, vb)) in a.iter().zip(b).enumerate() {
            assert_eq!(
                va.pos.map(f32::to_bits),
                vb.pos.map(f32::to_bits),
                "{stream}[{i}] position float bits"
            );
            assert_eq!(va.color, vb.color, "{stream}[{i}] color");
            assert_eq!(va.meta, vb.meta, "{stream}[{i}] meta");
        }
    }

    fn as_quads(verts: &[VoxelVertex]) -> Vec<[VoxelVertex; 4]> {
        assert_eq!(verts.len() % 4, 0, "vertex list must be quad-aligned");
        verts
            .chunks_exact(4)
            .map(|q| [q[0], q[1], q[2], q[3]])
            .collect()
    }

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn default_cfg() -> Voxel3DConfig {
        let mut cfg = Voxel3DConfig::default();
        cfg.y_cut = 320;
        cfg.ambient_occlusion = true;
        cfg.show_water = true;
        cfg
    }

    #[test]
    fn kelp_and_waterlogged_blocks_classified_correctly() {
        init();
        let lut = build_block_visual_lut();
        let find_state = |block: &str, prop: Option<(&str, &str)>| -> BlockVisual {
            let count = mc_data::block::state_count();
            for id in 0..count {
                let Some(bs) = BlockState::from_id(id as u16) else {
                    continue;
                };
                if bs.block().name() != block {
                    continue;
                }
                if let Some((k, v)) = prop {
                    if bs.property(k) != Some(v) {
                        continue;
                    }
                }
                return lut[id];
            }
            panic!("missing block state {block} ({prop:?})");
        };

        let kelp = find_state("minecraft:kelp", None);
        assert_eq!(kelp.side_tile, atlas::T_KELP);
        assert!(kelp.waterlogged, "kelp must be waterlogged");

        let kelp_plant = find_state("minecraft:kelp_plant", None);
        assert_eq!(kelp_plant.side_tile, atlas::T_KELP_PLANT);
        assert!(kelp_plant.waterlogged, "kelp_plant must be waterlogged");

        let seagrass = find_state("minecraft:seagrass", None);
        assert_eq!(seagrass.side_tile, atlas::T_SEAGRASS);
        assert!(seagrass.waterlogged, "seagrass must be waterlogged");

        let tall_bot = find_state("minecraft:tall_seagrass", Some(("half", "lower")));
        assert_eq!(tall_bot.side_tile, atlas::T_TALL_SEAGRASS_BOT);
        assert!(tall_bot.waterlogged);

        let tall_top = find_state("minecraft:tall_seagrass", Some(("half", "upper")));
        assert_eq!(tall_top.side_tile, atlas::T_TALL_SEAGRASS_TOP);
        assert!(tall_top.waterlogged);

        let wet_pickle = find_state("minecraft:sea_pickle", Some(("waterlogged", "true")));
        assert!(wet_pickle.waterlogged);
        let dry_pickle = find_state("minecraft:sea_pickle", Some(("waterlogged", "false")));
        assert!(!dry_pickle.waterlogged);
    }

    #[test]
    fn ao_factor_weights_are_preserved() {
        assert_eq!(ao_factor(false, false, false), 1.0);
        assert_eq!(ao_factor(true, false, false), 0.80);
        assert_eq!(ao_factor(false, false, true), 0.80);
        assert_eq!(ao_factor(true, false, true), 0.62);
        assert_eq!(ao_factor(true, true, false), 0.45);
    }

    #[test]
    fn cube_quads_keep_winding_and_rotate_start_for_flipped_ao() {
        init();
        let stone = block_state("minecraft:stone");
        let mut grid = make_grid(0, 0);
        grid[4].set(8, 5, 8, stone);
        let cfg = default_cfg();
        let mesh = mesh_grid(&grid, cfg);
        assert_eq!((mesh.cx, mesh.cz), (0, 0));
        assert!(mesh.water.is_empty());
        let quads = as_quads(&mesh.opaque);
        assert_eq!(quads.len(), 6);

        let block_center = [8.5f32, 5.5, 8.5];
        for q in &quads {
            let p0 = q[0].pos;
            let p1 = q[1].pos;
            let p2 = q[2].pos;
            let u = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
            let v = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
            let n = [
                u[1] * v[2] - u[2] * v[1],
                u[2] * v[0] - u[0] * v[2],
                u[0] * v[1] - u[1] * v[0],
            ];
            let center = [
                (q[0].pos[0] + q[1].pos[0] + q[2].pos[0] + q[3].pos[0]) * 0.25,
                (q[0].pos[1] + q[1].pos[1] + q[2].pos[1] + q[3].pos[1]) * 0.25,
                (q[0].pos[2] + q[1].pos[2] + q[2].pos[2] + q[3].pos[2]) * 0.25,
            ];
            let rel = [
                center[0] - block_center[0],
                center[1] - block_center[1],
                center[2] - block_center[2],
            ];
            let dot = n[0] * rel[0] + n[1] * rel[1] + n[2] * rel[2];
            assert!(
                dot > 0.0,
                "quad winding must face outward, n={n:?}, rel={rel:?}"
            );
        }

        let top = quads
            .iter()
            .find(|q| q.iter().all(|v| v.pos[1] == 6.0))
            .expect("isolated top face");
        assert_eq!(top[0].pos, [8.0, 6.0, 8.0]);
        assert_eq!(top[1].pos, [8.0, 6.0, 9.0]);
        assert_eq!(top[2].pos, [9.0, 6.0, 9.0]);
        assert_eq!(top[3].pos, [9.0, 6.0, 8.0]);

        let bottom = quads
            .iter()
            .find(|q| q.iter().all(|v| v.pos[1] == 5.0))
            .expect("isolated bottom face");
        assert_eq!(bottom[0].pos, [8.0, 5.0, 9.0]);
        assert_eq!(bottom[1].pos, [8.0, 5.0, 8.0]);
        assert_eq!(bottom[2].pos, [9.0, 5.0, 8.0]);
        assert_eq!(bottom[3].pos, [9.0, 5.0, 9.0]);

        // A single occluder at the NW diagonal of the top face yields AO
        // `[0.80, 1.0, 1.0, 1.0]`, forcing the flipped diagonal.
        let mut grid = make_grid(0, 0);
        grid[4].set(8, 5, 8, stone);
        grid[4].set(7, 6, 7, stone);
        let mesh = mesh_grid(&grid, cfg);
        let quads = as_quads(&mesh.opaque);
        let top = quads
            .iter()
            .find(|q| {
                q.iter().all(|v| v.pos[1] == 6.0)
                    && q.iter().all(|v| {
                        v.pos[0] >= 8.0 && v.pos[0] <= 9.0 && v.pos[2] >= 8.0 && v.pos[2] <= 9.0
                    })
            })
            .expect("occluded top face");
        assert_eq!(top[0].pos, [8.0, 6.0, 9.0]);
        assert_eq!(top[1].pos, [9.0, 6.0, 9.0]);
        assert_eq!(top[2].pos, [9.0, 6.0, 8.0]);
        assert_eq!(top[3].pos, [8.0, 6.0, 8.0]);
        assert_eq!(top[0].color[0], 255);
        assert_eq!(top[1].color[0], 255);
        assert_eq!(top[2].color[0], 255);
        assert!(top[3].color[0] < 255);
        let u = [
            top[1].pos[0] - top[0].pos[0],
            top[1].pos[1] - top[0].pos[1],
            top[1].pos[2] - top[0].pos[2],
        ];
        let v = [
            top[2].pos[0] - top[0].pos[0],
            top[2].pos[1] - top[0].pos[1],
            top[2].pos[2] - top[0].pos[2],
        ];
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        assert_eq!(n[0], 0.0);
        assert_eq!(n[2], 0.0);
        assert!(n[1] > 0.0, "rotated top quad must still face +Y, n={n:?}");

        // Disabling AO falls back to the canonical start vertex p0.
        let mut cfg_no_ao = default_cfg();
        cfg_no_ao.ambient_occlusion = false;
        let mesh = mesh_grid(&grid, cfg_no_ao);
        let quads = as_quads(&mesh.opaque);
        let top = quads
            .iter()
            .find(|q| {
                q.iter().all(|v| v.pos[1] == 6.0)
                    && q.iter().all(|v| {
                        v.pos[0] >= 8.0 && v.pos[0] <= 9.0 && v.pos[2] >= 8.0 && v.pos[2] <= 9.0
                    })
            })
            .expect("unoccluded top face with AO off");
        assert_eq!(top[0].pos, [8.0, 6.0, 8.0]);
        assert_eq!(top[0].color[0], 255);
    }

    #[test]
    fn water_faces_waterlogged_flora_and_cutout_flags_match() {
        init();
        let water = block_state("minecraft:water");
        let stone = block_state("minecraft:stone");
        let kelp = block_state("minecraft:kelp");
        let leaves = block_state("minecraft:oak_leaves");
        let snow = block_state("minecraft:snow");
        let cfg = default_cfg();

        // Isolated water: top surface + bottom + 4 sides = 6 quads.
        let mut grid = make_grid(0, 0);
        grid[4].set(5, 5, 5, water);
        let mesh = mesh_grid(&grid, cfg);
        assert!(mesh.opaque.is_empty());
        let wq = as_quads(&mesh.water);
        assert_eq!(wq.len(), 6);
        let y_top = 5.0 + 0.88;
        let top = wq
            .iter()
            .find(|q| q.iter().all(|v| approx(v.pos[1], y_top)))
            .expect("water top surface");
        let expected_top = [
            [5.0, y_top, 5.0],
            [5.0, y_top, 6.0],
            [6.0, y_top, 6.0],
            [6.0, y_top, 5.0],
        ];
        for i in 0..4 {
            assert!(approx(top[i].pos[0], expected_top[i][0]));
            assert!(approx(top[i].pos[1], expected_top[i][1]));
            assert!(approx(top[i].pos[2], expected_top[i][2]));
        }
        assert_eq!(top[0].meta, [0, 0, atlas::T_WATER, 1]);
        assert_eq!(top[0].color[3], 192);

        let bottom = wq
            .iter()
            .find(|q| q.iter().all(|v| v.pos[1] == 5.0))
            .expect("water bottom face");
        assert_eq!(bottom[0].pos, [5.0, 5.0, 6.0]);
        assert_eq!(bottom[1].pos, [5.0, 5.0, 5.0]);
        assert_eq!(bottom[2].pos, [6.0, 5.0, 5.0]);
        assert_eq!(bottom[3].pos, [6.0, 5.0, 6.0]);
        assert_eq!(bottom[0].meta, [0, 0, atlas::T_WATER, 1]);
        assert_eq!(bottom[0].color[3], 180);
        assert_eq!(
            wq.iter()
                .filter(|q| q.iter().any(|v| v.pos[1] == 5.0) && q.iter().any(|v| v.pos[1] == 6.0))
                .count(),
            4
        );

        let mut cfg_no_water = default_cfg();
        cfg_no_water.show_water = false;
        let mesh = mesh_grid(&grid, cfg_no_water);
        assert!(mesh.opaque.is_empty());
        assert!(mesh.water.is_empty());

        // Opaque neighbor culls the water side face.
        let mut grid = make_grid(0, 0);
        grid[4].set(5, 5, 5, water);
        grid[4].set(6, 5, 5, stone);
        let mesh = mesh_grid(&grid, cfg);
        assert_eq!(as_quads(&mesh.water).len(), 5);

        // Underwater kelp with water above: kelp reaches full height, water
        // surface/bottom between water-like cells are suppressed.
        let mut grid = make_grid(0, 0);
        grid[4].set(5, 5, 5, kelp);
        grid[4].set(5, 6, 5, water);
        let mesh = mesh_grid(&grid, cfg);
        let oq = as_quads(&mesh.opaque);
        assert_eq!(oq.len(), 4);
        for v in mesh.opaque.iter() {
            assert_eq!(v.color[3], 255);
            assert_eq!(v.meta[2], atlas::T_KELP);
            assert_eq!(v.meta[3], 2);
        }
        let min_y = mesh
            .opaque
            .iter()
            .map(|v| v.pos[1])
            .fold(f32::INFINITY, f32::min);
        let max_y = mesh
            .opaque
            .iter()
            .map(|v| v.pos[1])
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(approx(min_y, 5.0));
        assert!(approx(max_y, 6.0));
        assert_eq!(as_quads(&mesh.water).len(), 10);

        // Kelp in air: tip height is 0.86 below the 0.88 water surface and
        // all six boundaries emit.
        let mut grid = make_grid(0, 0);
        grid[4].set(5, 5, 5, kelp);
        let mesh = mesh_grid(&grid, cfg);
        let max_y = mesh
            .opaque
            .iter()
            .map(|v| v.pos[1])
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(approx(max_y, 5.0 + 0.86));
        let wq = as_quads(&mesh.water);
        assert_eq!(wq.len(), 6);
        assert!(
            wq.iter()
                .any(|q| q.iter().all(|v| approx(v.pos[1], 5.0 + 0.88)))
        );

        // Cutout cube (leaves): whole cube, cutout flag set; adjacent cutout
        // cubes are not opaque occluders and do not cull each other.
        let mut grid = make_grid(0, 0);
        grid[4].set(3, 5, 3, leaves);
        let mesh = mesh_grid(&grid, cfg);
        let lq = as_quads(&mesh.opaque);
        assert_eq!(lq.len(), 6);
        for v in mesh.opaque.iter() {
            assert_eq!(v.color[3], 255);
            assert_eq!(v.meta[2], atlas::T_OAK_LEAVES);
            assert_eq!(v.meta[3], 2);
        }
        let mut grid = make_grid(0, 0);
        grid[4].set(3, 5, 3, leaves);
        grid[4].set(4, 5, 3, leaves);
        let mesh = mesh_grid(&grid, cfg);
        assert_eq!(as_quads(&mesh.opaque).len(), 12);

        // Flat ground (snow): one quad at y + 0.08, no cutout/tint flag.
        let mut grid = make_grid(0, 0);
        grid[4].set(2, 5, 2, snow);
        let mesh = mesh_grid(&grid, cfg);
        let fq = as_quads(&mesh.opaque);
        assert_eq!(fq.len(), 1);
        let y_flat = 5.0 + 0.08;
        for v in mesh.opaque.iter() {
            assert!(approx(v.pos[1], y_flat));
            assert_eq!(v.meta[2], atlas::T_SNOW);
            assert_eq!(v.meta[3], 0);
            assert_eq!(v.color[3], 255);
        }
        assert_eq!(fq[0][0].pos, [2.0, y_flat, 2.0]);
        assert_eq!(fq[0][2].pos, [3.0, y_flat, 3.0]);
    }

    #[test]
    fn untinted_ground_cover_does_not_replace_the_grass_under_it() {
        init();
        for (name, tile) in [
            ("minecraft:leaf_litter", atlas::T_LEAF_LITTER),
            ("minecraft:wildflowers", atlas::T_WILDFLOWERS),
            ("minecraft:pink_petals", atlas::T_PINK_PETALS),
        ] {
            let mut grid = make_grid(0, 0);
            grid[4].set(1, 4, 1, block_state("minecraft:grass_block"));
            grid[4].set(1, 5, 1, block_state(name));
            let mesh = mesh_grid(&grid, default_cfg());
            let top = as_quads(&mesh.opaque);
            assert!(top.iter().any(|q| q[0].meta[2] == atlas::T_GRASS_TOP));
            assert!(top.iter().any(|q| q[0].meta[2..] == [tile, 2]), "{name}");
        }
    }

    #[test]
    fn y_cut_and_min_y_boundaries_are_exact() {
        init();
        let stone = block_state("minecraft:stone");
        let mut grid = make_grid(7, -3);
        grid[4].set(4, 5, 4, stone);
        grid[4].set(4, 6, 4, stone);

        let mut cfg = default_cfg();
        cfg.y_cut = 5;
        let mesh = mesh_grid(&grid, cfg);
        assert_eq!(as_quads(&mesh.opaque).len(), 6);
        assert!(mesh.opaque.iter().all(|v| v.pos[1] <= 6.0));

        cfg.y_cut = 6;
        let mesh = mesh_grid(&grid, cfg);
        assert_eq!(as_quads(&mesh.opaque).len(), 10);

        cfg.y_cut = -65;
        let mesh = mesh_grid(&grid, cfg);
        assert_eq!((mesh.cx, mesh.cz), (7, -3));
        assert!(mesh.opaque.is_empty());
        assert!(mesh.water.is_empty());

        // At y == min_y the unreachable -Y void face is omitted.
        let mut grid = make_grid(-2, 9);
        grid[4].set(4, -64, 4, stone);
        let mut cfg = default_cfg();
        cfg.y_cut = -64;
        let mesh = mesh_grid(&grid, cfg);
        let q = as_quads(&mesh.opaque);
        assert_eq!(q.len(), 5);
        assert!(q.iter().all(|quad| !quad.iter().all(|v| v.pos[1] == -64.0)));
    }

    #[test]
    fn negative_chunk_coords_and_cross_chunk_face_culling_are_exact() {
        init();
        let stone = block_state("minecraft:stone");
        let cx = -1;
        let cz = -2;
        let mut grid = make_grid(cx, cz);
        grid[4].set(15, 5, 15, stone);
        let cfg = default_cfg();

        let mesh = mesh_grid(&grid, cfg);
        assert_eq!((mesh.cx, mesh.cz), (cx, cz));
        let q = as_quads(&mesh.opaque);
        assert_eq!(q.len(), 6);
        assert!(mesh.opaque.iter().all(|v| {
            v.pos[0] >= -1.0 && v.pos[0] <= 0.0 && v.pos[2] >= -17.0 && v.pos[2] <= -16.0
        }));
        assert!(q.iter().any(|quad| quad.iter().all(|v| v.pos[0] == 0.0)));
        assert!(q.iter().any(|quad| quad.iter().all(|v| v.pos[2] == -16.0)));

        // Z-major grid order: grid[5] is east (cx+1, cz), grid[7] is south (cx, cz+1).
        grid[5].set(0, 5, 15, stone);
        grid[7].set(15, 5, 0, stone);
        let mesh = mesh_grid(&grid, cfg);
        let q = as_quads(&mesh.opaque);
        assert_eq!(q.len(), 4);
        assert!(!q.iter().any(|quad| quad.iter().all(|v| v.pos[0] == 0.0)));
        assert!(!q.iter().any(|quad| quad.iter().all(|v| v.pos[2] == -16.0)));
        assert_eq!(
            q.iter()
                .filter(|quad| quad.iter().all(|v| v.pos[1] == 6.0))
                .count(),
            1
        );
        assert_eq!(
            q.iter()
                .filter(|quad| quad.iter().all(|v| v.pos[1] == 5.0))
                .count(),
            1
        );
    }

    #[test]
    fn row_skip_matches_full_scan_across_seams_and_y_cut() {
        init();
        let stone = block_state("minecraft:stone");
        let dirt = block_state("minecraft:dirt");
        let grass = block_state("minecraft:grass_block");
        let log = block_state("minecraft:oak_log");
        let leaves = block_state("minecraft:oak_leaves");
        let glass = block_state("minecraft:glass");
        let water = block_state("minecraft:water");
        let lava = block_state("minecraft:lava");
        let kelp = block_state("minecraft:kelp");
        let flora = block_state("minecraft:short_grass");
        let snow = block_state("minecraft:snow");
        let litter = block_state("minecraft:leaf_litter");
        let petals = block_state("minecraft:pink_petals");
        let air = block_state("minecraft:air");

        fn fill_box(
            chunk: &mut ProtoChunkSections,
            x0: usize,
            x1: usize,
            y0: i32,
            y1: i32,
            z0: usize,
            z1: usize,
            state: BlockState,
        ) {
            for y in y0..=y1 {
                for z in z0..=z1 {
                    for x in x0..=x1 {
                        chunk.set(x, y, z, state);
                    }
                }
            }
        }

        let mut grid = make_grid(-2, -1);
        for chunk in grid.iter_mut() {
            // World-bottom slab and a thick slab spanning the y=0/-1 and y=15/16 seams.
            fill_box(chunk, 0, 15, -64, -61, 0, 15, stone);
            fill_box(chunk, 0, 15, -1, 17, 0, 15, stone);
            // Mixed top-surface materials on every chunk so seams carry non-full,
            // water, cutout and tinted blocks.
            for z in 0..16 {
                for x in 0..16 {
                    let key =
                        ((x * 3 + z * 5) as i32 + chunk.chunk_x + chunk.chunk_z * 2).rem_euclid(12);
                    let top = match key {
                        0 => grass,
                        1 => dirt,
                        2 => leaves,
                        3 => log,
                        4 => snow,
                        5 => glass,
                        6 => water,
                        7 => flora,
                        8 => litter,
                        9 => petals,
                        _ => stone,
                    };
                    chunk.set(x, 17, z, top);
                }
            }
        }

        // Cave pocket with air, water, waterlogged flora, cutout cubes and lava.
        fill_box(&mut grid[4], 4, 8, 4, 7, 3, 9, air);
        grid[4].set(5, 5, 5, water);
        grid[4].set(6, 5, 5, water);
        grid[4].set(5, 6, 5, kelp);
        grid[4].set(7, 6, 8, leaves);
        grid[4].set(8, 7, 3, glass);
        grid[4].set(4, 4, 3, lava);

        // Fully stone-enclosed odd materials inside the unbroken slab.
        grid[4].set(12, 10, 12, lava);
        grid[4].set(13, 10, 14, glass);
        grid[4].set(14, 12, 12, water);
        grid[4].set(11, 13, 13, leaves);

        // 3×3×4 stone tower above the slab (buried interior rows).
        fill_box(&mut grid[4], 7, 9, 17, 17, 7, 9, stone);
        fill_box(&mut grid[4], 7, 9, 18, 21, 7, 9, stone);

        // Solid masses straddling the east and corner chunk seams.
        fill_box(&mut grid[4], 14, 15, 22, 24, 7, 9, stone);
        fill_box(&mut grid[5], 0, 1, 22, 24, 7, 9, stone);
        fill_box(&mut grid[4], 15, 15, 18, 20, 8, 8, log);
        fill_box(&mut grid[5], 0, 0, 18, 20, 8, 8, stone);
        fill_box(&mut grid[3], 15, 15, 18, 18, 4, 6, leaves);
        fill_box(&mut grid[1], 6, 8, 18, 18, 15, 15, glass);
        grid[4].set(15, 18, 15, stone);
        grid[5].set(0, 18, 15, leaves);
        grid[7].set(15, 18, 0, glass);
        grid[8].set(0, 18, 0, stone);
        grid[2].set(0, 18, 15, dirt);

        // Surface pool, waterlogged kelp and flat/flora/cutout variety.
        grid[4].set(2, 18, 12, water);
        grid[4].set(3, 18, 12, water);
        grid[4].set(2, 18, 13, kelp);
        grid[4].set(3, 18, 13, water);
        grid[4].set(5, 18, 2, snow);
        grid[4].set(6, 18, 2, litter);
        grid[4].set(7, 18, 2, petals);
        grid[4].set(8, 18, 2, flora);
        grid[4].set(9, 18, 2, leaves);
        grid[4].set(10, 18, 2, glass);
        grid[4].set(0, 18, 15, kelp);

        for (y_cut, show_water, ambient_occlusion) in [
            (320, true, true),
            (12, true, true),
            (19, true, true),
            (19, false, true),
            (12, true, false),
        ] {
            let mut cfg = default_cfg();
            cfg.y_cut = y_cut;
            cfg.show_water = show_water;
            cfg.ambient_occlusion = ambient_occlusion;
            let skipped = mesh_grid_with_skip::<true>(&grid, cfg);
            let full = mesh_grid_with_skip::<false>(&grid, cfg);
            assert_eq!((skipped.cx, skipped.cz), (full.cx, full.cz));
            assert_same_vertex_stream(&skipped.opaque, &full.opaque, "opaque");
            assert_same_vertex_stream(&skipped.water, &full.water, "water");
            assert!(
                !skipped.opaque.is_empty(),
                "mixed scene must emit opaque geometry (y_cut={y_cut})"
            );
            if show_water {
                assert!(
                    !skipped.water.is_empty(),
                    "mixed scene must emit water geometry (y_cut={y_cut})"
                );
            } else {
                assert!(skipped.water.is_empty());
            }
        }
    }

    #[test]
    fn buried_solid_cubes_are_skipped_without_changing_shell() {
        init();
        let stone = block_state("minecraft:stone");
        let mut grid = make_grid(3, -4);
        // 5×5×5 solid spanning the section boundary at y=0/-1.
        for y in -2..=2 {
            for z in 2..=6 {
                for x in 2..=6 {
                    grid[4].set(x, y, z, stone);
                }
            }
        }
        let cfg = default_cfg();
        let mesh = mesh_grid(&grid, cfg);
        assert!(mesh.water.is_empty());
        let q = as_quads(&mesh.opaque);
        assert_eq!(q.len(), 150);
        for quad in &q {
            let on_plane = |coord: usize, lo: f32, hi: f32| {
                quad.iter().all(|v| v.pos[coord] == lo) || quad.iter().all(|v| v.pos[coord] == hi)
            };
            assert!(
                on_plane(0, 3.0 * 16.0 + 2.0, 3.0 * 16.0 + 7.0)
                    || on_plane(1, -2.0, 3.0)
                    || on_plane(2, -4.0 * 16.0 + 2.0, -4.0 * 16.0 + 7.0),
                "only outer shell faces may be emitted"
            );
        }
    }

    #[test]
    fn ore_raw_metal_and_26_4_cave_tiles_are_not_impostors() {
        init();
        let lut = build_block_visual_lut();
        let visual = |name: &str| -> BlockVisual {
            let state = block_state(name);
            lut[state.0 as usize]
        };

        let regular_ores = [
            ("minecraft:coal_ore", atlas::T_COAL_ORE),
            ("minecraft:iron_ore", atlas::T_IRON_ORE),
            ("minecraft:copper_ore", atlas::T_COPPER_ORE),
            ("minecraft:gold_ore", atlas::T_GOLD_ORE),
            ("minecraft:redstone_ore", atlas::T_REDSTONE_ORE),
            ("minecraft:emerald_ore", atlas::T_EMERALD_ORE),
            ("minecraft:lapis_ore", atlas::T_LAPIS_ORE),
            ("minecraft:diamond_ore", atlas::T_DIAMOND_ORE),
        ];
        let deepslate_ores = [
            ("minecraft:deepslate_coal_ore", atlas::T_DEEPSLATE_COAL_ORE),
            ("minecraft:deepslate_iron_ore", atlas::T_DEEPSLATE_IRON_ORE),
            (
                "minecraft:deepslate_copper_ore",
                atlas::T_DEEPSLATE_COPPER_ORE,
            ),
            ("minecraft:deepslate_gold_ore", atlas::T_DEEPSLATE_GOLD_ORE),
            (
                "minecraft:deepslate_redstone_ore",
                atlas::T_DEEPSLATE_REDSTONE_ORE,
            ),
            (
                "minecraft:deepslate_emerald_ore",
                atlas::T_DEEPSLATE_EMERALD_ORE,
            ),
            (
                "minecraft:deepslate_lapis_ore",
                atlas::T_DEEPSLATE_LAPIS_ORE,
            ),
            (
                "minecraft:deepslate_diamond_ore",
                atlas::T_DEEPSLATE_DIAMOND_ORE,
            ),
        ];
        let mut ore_tiles = Vec::new();
        for &(name, tile) in regular_ores.iter().chain(deepslate_ores.iter()) {
            let vis = visual(name);
            assert_eq!(vis.shape, VisualShape::SolidCube, "{name} shape");
            assert_eq!(vis.side_tile, tile, "{name} side tile");
            assert_eq!(vis.top_tile, tile, "{name} top tile");
            assert_eq!(vis.bot_tile, tile, "{name} bottom tile");
            assert!(
                !ore_tiles.contains(&tile),
                "{name} reuses another ore tile {tile}"
            );
            ore_tiles.push(tile);
        }

        let raw_blocks = [
            ("minecraft:raw_iron_block", atlas::T_RAW_IRON_BLOCK),
            ("minecraft:raw_copper_block", atlas::T_RAW_COPPER_BLOCK),
            ("minecraft:raw_gold_block", atlas::T_RAW_GOLD_BLOCK),
        ];
        let mut raw_tiles = Vec::new();
        for &(name, tile) in &raw_blocks {
            let vis = visual(name);
            assert_eq!(vis.shape, VisualShape::SolidCube, "{name} shape");
            assert_eq!(vis.side_tile, tile, "{name} tile");
            assert!(!ore_tiles.contains(&tile), "{name} impersonates an ore");
            assert_ne!(tile, atlas::T_GOLD_BLOCK, "{name} impersonates gold block");
            assert!(!raw_tiles.contains(&tile), "{name} reuses another raw tile");
            raw_tiles.push(tile);
        }

        let brittle_ice = visual("minecraft:brittle_ice");
        assert_eq!(brittle_ice.shape, VisualShape::CutoutCube);
        assert_eq!(brittle_ice.side_tile, atlas::T_BRITTLE_ICE);
        assert_ne!(brittle_ice.side_tile, atlas::T_ICE);
        assert_ne!(brittle_ice.side_tile, atlas::T_PACKED_ICE);

        let sulfur = visual("minecraft:sulfur");
        assert_eq!(sulfur.shape, VisualShape::SolidCube);
        assert_eq!(sulfur.side_tile, atlas::T_SULFUR);
        assert_ne!(sulfur.side_tile, atlas::T_STONE);

        for &(name, tile) in &[
            ("minecraft:potent_sulfur", atlas::T_POTENT_SULFUR),
            ("minecraft:cinnabar", atlas::T_CINNABAR),
            ("minecraft:sulfur_spike", atlas::T_SULFUR_SPIKE),
            ("minecraft:icicle", atlas::T_ICICLE),
            ("minecraft:ice_crystal", atlas::T_ICE_CRYSTAL),
        ] {
            assert_eq!(visual(name).side_tile, tile, "{name} tile");
        }
        assert_eq!(
            visual("minecraft:potent_sulfur").shape,
            VisualShape::SolidCube
        );
        assert_eq!(visual("minecraft:cinnabar").shape, VisualShape::SolidCube);
        assert_eq!(
            visual("minecraft:sulfur_spike").shape,
            VisualShape::CrossFlora
        );
        assert_eq!(visual("minecraft:icicle").shape, VisualShape::CrossFlora);
        assert_eq!(
            visual("minecraft:ice_crystal").shape,
            VisualShape::CrossFlora
        );

        assert_eq!(
            visual("minecraft:packed_ice_bricks").side_tile,
            atlas::T_PACKED_ICE
        );
        assert_eq!(
            visual("minecraft:calcite_pillar").side_tile,
            atlas::T_CALCITE
        );
        assert_eq!(visual("minecraft:snow_bricks").side_tile, atlas::T_SNOW);
        assert_eq!(
            visual("minecraft:polished_sulfur").side_tile,
            atlas::T_SULFUR
        );
        assert_eq!(
            visual("minecraft:cinnabar_bricks").side_tile,
            atlas::T_CINNABAR
        );
    }
}
