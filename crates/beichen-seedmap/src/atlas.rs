//! Procedural CC0 16×16 pixel-art block & flora texture atlas (`256 × 256` RGBA, 16×16 = 256 tiles)
//! and official Minecraft block-texture path manifest for runtime client-side overlay.
//!
//! Zero Mojang assets are bundled or committed. At runtime, the viewer can overlay
//! official Minecraft `client.jar` block PNGs onto this exact `16×16` grid (and cache
//! the resulting `256×256` RGBA buffer locally for instant `<1 ms` warm startups).

pub const TILE_PX: usize = 16;
pub const ATLAS_COLS: usize = 16;
pub const ATLAS_ROWS: usize = 16;
pub const ATLAS_TILES: usize = ATLAS_COLS * ATLAS_ROWS; // 256
pub const ATLAS_W: usize = ATLAS_COLS * TILE_PX; // 256
pub const ATLAS_H: usize = ATLAS_ROWS * TILE_PX; // 256
pub const ATLAS_BYTES: usize = ATLAS_W * ATLAS_H * 4; // 262_144

// Stable tile indices (`0..127`) shared between `voxel3d`, `gl3d`, and `textures`.
pub const T_GRASS_TOP: u8 = 0; // grayscale -> biome tinted
pub const T_GRASS_SIDE: u8 = 1; // dirt + composited green grass fringe
pub const T_DIRT: u8 = 2;
pub const T_STONE: u8 = 3;
pub const T_COBBLESTONE: u8 = 4;
pub const T_DEEPSLATE: u8 = 5;
pub const T_BEDROCK: u8 = 6;
pub const T_SAND: u8 = 7;
pub const T_RED_SAND: u8 = 8;
pub const T_GRAVEL: u8 = 9;
pub const T_SANDSTONE_TOP: u8 = 10;
pub const T_SANDSTONE_SIDE: u8 = 11;
pub const T_RED_SANDSTONE: u8 = 12;
pub const T_CLAY: u8 = 13;
pub const T_PODZOL_TOP: u8 = 14;
pub const T_PODZOL_SIDE: u8 = 15;

pub const T_MYCELIUM_TOP: u8 = 16;
pub const T_MYCELIUM_SIDE: u8 = 17;
pub const T_MUD: u8 = 18;
pub const T_SNOW: u8 = 19;
pub const T_GRASS_SNOW_SIDE: u8 = 20;
pub const T_ICE: u8 = 21;
pub const T_PACKED_ICE: u8 = 22;
pub const T_CALCITE: u8 = 23;
pub const T_TERRACOTTA_WHITE: u8 = 24;
pub const T_TERRACOTTA_ORANGE: u8 = 25;
pub const T_TERRACOTTA_YELLOW: u8 = 26;
pub const T_TERRACOTTA_RED: u8 = 27;
pub const T_TERRACOTTA_BROWN: u8 = 28;
pub const T_TERRACOTTA_LGRAY: u8 = 29;
pub const T_WATER: u8 = 30; // grayscale -> biome tinted translucent
pub const T_LAVA: u8 = 31;

pub const T_OAK_LOG_SIDE: u8 = 32;
pub const T_OAK_LOG_TOP: u8 = 33;
pub const T_BIRCH_LOG_SIDE: u8 = 34;
pub const T_BIRCH_LOG_TOP: u8 = 35;
pub const T_SPRUCE_LOG_SIDE: u8 = 36;
pub const T_SPRUCE_LOG_TOP: u8 = 37;
pub const T_DARK_OAK_LOG_SIDE: u8 = 38;
pub const T_DARK_OAK_LOG_TOP: u8 = 39;
pub const T_PALE_OAK_LOG_SIDE: u8 = 40;
pub const T_PALE_OAK_LOG_TOP: u8 = 41;
pub const T_ACACIA_LOG_SIDE: u8 = 42;
pub const T_ACACIA_LOG_TOP: u8 = 43;
pub const T_JUNGLE_LOG_SIDE: u8 = 44;
pub const T_JUNGLE_LOG_TOP: u8 = 45;
pub const T_CHERRY_LOG_SIDE: u8 = 46;
pub const T_CHERRY_LOG_TOP: u8 = 47;

pub const T_MANGROVE_LOG_SIDE: u8 = 48;
pub const T_MANGROVE_LOG_TOP: u8 = 49;
pub const T_OAK_LEAVES: u8 = 50; // grayscale -> tinted
pub const T_BIRCH_LEAVES: u8 = 51; // grayscale -> tinted
pub const T_SPRUCE_LEAVES: u8 = 52; // grayscale -> tinted
pub const T_DARK_OAK_LEAVES: u8 = 53; // grayscale -> tinted
pub const T_PALE_OAK_LEAVES: u8 = 54;
pub const T_ACACIA_LEAVES: u8 = 55; // grayscale -> tinted
pub const T_JUNGLE_LEAVES: u8 = 56; // grayscale -> tinted
pub const T_CHERRY_LEAVES: u8 = 57; // pink blossoms (untinted!)
pub const T_MANGROVE_LEAVES: u8 = 58; // grayscale -> tinted
pub const T_MUSHROOM_STEM: u8 = 59;
pub const T_RED_MUSHROOM_CAP: u8 = 60;
pub const T_BROWN_MUSHROOM_CAP: u8 = 61;
pub const T_CACTUS_SIDE: u8 = 62;
pub const T_CACTUS_TOP: u8 = 63;

pub const T_OAK_PLANKS: u8 = 64;
pub const T_SPRUCE_PLANKS: u8 = 65;
pub const T_STONE_BRICKS: u8 = 66;
pub const T_MOSSY_STONE_BRICKS: u8 = 67;
pub const T_OBSIDIAN: u8 = 68;
pub const T_NETHERRACK: u8 = 69;
pub const T_PORTAL: u8 = 70;
pub const T_GOLD_BLOCK: u8 = 71;
pub const T_PRISMARINE: u8 = 72;
pub const T_SEA_LANTERN: u8 = 73;
pub const T_LANTERN: u8 = 74;
pub const T_MOSS: u8 = 75;
pub const T_DRIPSTONE: u8 = 76;
pub const T_SCULK: u8 = 77;
pub const T_DIAMOND_ORE: u8 = 78;
pub const T_GOLD_ORE: u8 = 79;

pub const T_IRON_ORE: u8 = 80;
pub const T_COAL_ORE: u8 = 81;
pub const T_DEEPSLATE_DIAMOND_ORE: u8 = 82;
pub const T_DEEPSLATE_GOLD_ORE: u8 = 83;
pub const T_DEEPSLATE_IRON_ORE: u8 = 84;
pub const T_DEEPSLATE_COAL_ORE: u8 = 85;
// Extended architecture, geology, and village tiles (`86..=114`)
pub const T_ACACIA_PLANKS: u8 = 86;
pub const T_DARK_OAK_PLANKS: u8 = 87;
pub const T_BIRCH_PLANKS: u8 = 88;
pub const T_DIRT_PATH_TOP: u8 = 89;
pub const T_DIRT_PATH_SIDE: u8 = 90;
pub const T_FARMLAND_MOIST: u8 = 91;
pub const T_HAY_SIDE: u8 = 92;
pub const T_HAY_TOP: u8 = 93;
pub const T_GLASS: u8 = 94;
pub const T_OAK_DOOR_BOT: u8 = 95;
pub const T_OAK_DOOR_TOP: u8 = 96;
pub const T_SPRUCE_DOOR_BOT: u8 = 97;
pub const T_SPRUCE_DOOR_TOP: u8 = 98;
pub const T_BOOKSHELF: u8 = 99;
pub const T_FURNACE_FRONT: u8 = 100;
pub const T_CRAFTING_TOP: u8 = 101;
pub const T_CUT_SANDSTONE: u8 = 102;
pub const T_CHISELED_SANDSTONE: u8 = 103;
pub const T_MOSSY_COBBLESTONE: u8 = 104;
pub const T_GRANITE: u8 = 105;
pub const T_DIORITE: u8 = 106;
pub const T_ANDESITE: u8 = 107;
pub const T_TUFF: u8 = 108;
pub const T_COARSE_DIRT: u8 = 109;
pub const T_CRYING_OBSIDIAN: u8 = 110;
pub const T_PUMPKIN_SIDE: u8 = 111;
pub const T_PUMPKIN_TOP: u8 = 112;
pub const T_MAGMA: u8 = 113;
// Cross-mesh flora, crops & ground cover (`114..=134`)
pub const T_SHORT_GRASS: u8 = 114; // grayscale -> biome tinted
pub const T_TALL_GRASS_BOT: u8 = 115; // grayscale -> biome tinted
pub const T_TALL_GRASS_TOP: u8 = 116; // grayscale -> biome tinted
pub const T_FERN: u8 = 117; // grayscale -> biome tinted
pub const T_DANDELION: u8 = 118;
pub const T_POPPY: u8 = 119;
pub const T_OXEYE_DAISY: u8 = 120;
pub const T_CORNFLOWER: u8 = 121;
pub const T_AZURE_BLUET: u8 = 122;
pub const T_SUNFLOWER_FRONT: u8 = 123;
pub const T_PINK_PETALS: u8 = 124;
pub const T_SUGAR_CANE: u8 = 125; // grayscale/bright -> biome tinted
pub const T_BAMBOO_STALK: u8 = 126;
pub const T_DEAD_BUSH: u8 = 127;
pub const T_LILY_PAD: u8 = 128; // grayscale -> swamp green tinted
pub const T_RED_MUSHROOM: u8 = 129;
pub const T_BROWN_MUSHROOM: u8 = 130;
pub const T_SWEET_BERRY_BUSH: u8 = 131;
pub const T_WHEAT_MATURE: u8 = 132;
pub const T_TORCH: u8 = 133;
pub const T_SEAGRASS: u8 = 134;
pub const T_KELP: u8 = 135;
pub const T_KELP_PLANT: u8 = 136;
pub const T_TALL_SEAGRASS_BOT: u8 = 137;
pub const T_TALL_SEAGRASS_TOP: u8 = 138;
pub const T_GLOW_LICHEN: u8 = 139;
// Distinct ore, raw-metal and 26.4 cave material tiles (`140..=157`)
pub const T_EMERALD_ORE: u8 = 140;
pub const T_DEEPSLATE_EMERALD_ORE: u8 = 141;
pub const T_LAPIS_ORE: u8 = 142;
pub const T_DEEPSLATE_LAPIS_ORE: u8 = 143;
pub const T_COPPER_ORE: u8 = 144;
pub const T_DEEPSLATE_COPPER_ORE: u8 = 145;
pub const T_REDSTONE_ORE: u8 = 146;
pub const T_DEEPSLATE_REDSTONE_ORE: u8 = 147;
pub const T_RAW_IRON_BLOCK: u8 = 148;
pub const T_RAW_COPPER_BLOCK: u8 = 149;
pub const T_RAW_GOLD_BLOCK: u8 = 150;
pub const T_SULFUR: u8 = 151;
pub const T_POTENT_SULFUR: u8 = 152;
pub const T_SULFUR_SPIKE: u8 = 153;
pub const T_CINNABAR: u8 = 154;
pub const T_BRITTLE_ICE: u8 = 155;
pub const T_ICE_CRYSTAL: u8 = 156;
pub const T_ICICLE: u8 = 157;
pub const T_LEAF_LITTER: u8 = 158;
pub const T_WILDFLOWERS: u8 = 159;
const CACHED_UPGRADE_TILE_START: u8 = T_EMERALD_ORE;
const CACHED_UPGRADE_TILE_END: u8 = T_WILDFLOWERS;
pub const T_SOLID_WHITE: u8 = 255;

/// Mapping from tile index -> asset path inside a standard Minecraft client `.jar`.
/// Used purely at runtime when the user loads/caches textures from their client `.jar`
/// or Mojang's official client distribution.
pub const JAR_TILE_PATHS: &[(u8, &str)] = &[
    (
        T_GRASS_TOP,
        "assets/minecraft/textures/block/grass_block_top.png",
    ),
    (
        T_GRASS_SIDE,
        "assets/minecraft/textures/block/grass_block_side.png",
    ),
    (T_DIRT, "assets/minecraft/textures/block/dirt.png"),
    (T_STONE, "assets/minecraft/textures/block/stone.png"),
    (
        T_COBBLESTONE,
        "assets/minecraft/textures/block/cobblestone.png",
    ),
    (T_DEEPSLATE, "assets/minecraft/textures/block/deepslate.png"),
    (T_BEDROCK, "assets/minecraft/textures/block/bedrock.png"),
    (T_SAND, "assets/minecraft/textures/block/sand.png"),
    (T_RED_SAND, "assets/minecraft/textures/block/red_sand.png"),
    (T_GRAVEL, "assets/minecraft/textures/block/gravel.png"),
    (
        T_SANDSTONE_TOP,
        "assets/minecraft/textures/block/sandstone_top.png",
    ),
    (
        T_SANDSTONE_SIDE,
        "assets/minecraft/textures/block/sandstone.png",
    ),
    (
        T_RED_SANDSTONE,
        "assets/minecraft/textures/block/red_sandstone.png",
    ),
    (T_CLAY, "assets/minecraft/textures/block/clay.png"),
    (
        T_PODZOL_TOP,
        "assets/minecraft/textures/block/podzol_top.png",
    ),
    (
        T_PODZOL_SIDE,
        "assets/minecraft/textures/block/podzol_side.png",
    ),
    (
        T_MYCELIUM_TOP,
        "assets/minecraft/textures/block/mycelium_top.png",
    ),
    (
        T_MYCELIUM_SIDE,
        "assets/minecraft/textures/block/mycelium_side.png",
    ),
    (T_MUD, "assets/minecraft/textures/block/mud.png"),
    (T_SNOW, "assets/minecraft/textures/block/snow.png"),
    (
        T_GRASS_SNOW_SIDE,
        "assets/minecraft/textures/block/grass_block_snow.png",
    ),
    (T_ICE, "assets/minecraft/textures/block/ice.png"),
    (
        T_PACKED_ICE,
        "assets/minecraft/textures/block/packed_ice.png",
    ),
    (T_CALCITE, "assets/minecraft/textures/block/calcite.png"),
    (
        T_TERRACOTTA_WHITE,
        "assets/minecraft/textures/block/white_terracotta.png",
    ),
    (
        T_TERRACOTTA_ORANGE,
        "assets/minecraft/textures/block/orange_terracotta.png",
    ),
    (
        T_TERRACOTTA_YELLOW,
        "assets/minecraft/textures/block/yellow_terracotta.png",
    ),
    (
        T_TERRACOTTA_RED,
        "assets/minecraft/textures/block/red_terracotta.png",
    ),
    (
        T_TERRACOTTA_BROWN,
        "assets/minecraft/textures/block/brown_terracotta.png",
    ),
    (
        T_TERRACOTTA_LGRAY,
        "assets/minecraft/textures/block/light_gray_terracotta.png",
    ),
    (T_WATER, "assets/minecraft/textures/block/water_still.png"),
    (T_LAVA, "assets/minecraft/textures/block/lava_still.png"),
    (
        T_OAK_LOG_SIDE,
        "assets/minecraft/textures/block/oak_log.png",
    ),
    (
        T_OAK_LOG_TOP,
        "assets/minecraft/textures/block/oak_log_top.png",
    ),
    (
        T_BIRCH_LOG_SIDE,
        "assets/minecraft/textures/block/birch_log.png",
    ),
    (
        T_BIRCH_LOG_TOP,
        "assets/minecraft/textures/block/birch_log_top.png",
    ),
    (
        T_SPRUCE_LOG_SIDE,
        "assets/minecraft/textures/block/spruce_log.png",
    ),
    (
        T_SPRUCE_LOG_TOP,
        "assets/minecraft/textures/block/spruce_log_top.png",
    ),
    (
        T_DARK_OAK_LOG_SIDE,
        "assets/minecraft/textures/block/dark_oak_log.png",
    ),
    (
        T_DARK_OAK_LOG_TOP,
        "assets/minecraft/textures/block/dark_oak_log_top.png",
    ),
    (
        T_PALE_OAK_LOG_SIDE,
        "assets/minecraft/textures/block/pale_oak_log.png",
    ),
    (
        T_PALE_OAK_LOG_TOP,
        "assets/minecraft/textures/block/pale_oak_log_top.png",
    ),
    (
        T_ACACIA_LOG_SIDE,
        "assets/minecraft/textures/block/acacia_log.png",
    ),
    (
        T_ACACIA_LOG_TOP,
        "assets/minecraft/textures/block/acacia_log_top.png",
    ),
    (
        T_JUNGLE_LOG_SIDE,
        "assets/minecraft/textures/block/jungle_log.png",
    ),
    (
        T_JUNGLE_LOG_TOP,
        "assets/minecraft/textures/block/jungle_log_top.png",
    ),
    (
        T_CHERRY_LOG_SIDE,
        "assets/minecraft/textures/block/cherry_log.png",
    ),
    (
        T_CHERRY_LOG_TOP,
        "assets/minecraft/textures/block/cherry_log_top.png",
    ),
    (
        T_MANGROVE_LOG_SIDE,
        "assets/minecraft/textures/block/mangrove_log.png",
    ),
    (
        T_MANGROVE_LOG_TOP,
        "assets/minecraft/textures/block/mangrove_log_top.png",
    ),
    (
        T_OAK_LEAVES,
        "assets/minecraft/textures/block/oak_leaves.png",
    ),
    (
        T_BIRCH_LEAVES,
        "assets/minecraft/textures/block/birch_leaves.png",
    ),
    (
        T_SPRUCE_LEAVES,
        "assets/minecraft/textures/block/spruce_leaves.png",
    ),
    (
        T_DARK_OAK_LEAVES,
        "assets/minecraft/textures/block/dark_oak_leaves.png",
    ),
    (
        T_PALE_OAK_LEAVES,
        "assets/minecraft/textures/block/pale_oak_leaves.png",
    ),
    (
        T_ACACIA_LEAVES,
        "assets/minecraft/textures/block/acacia_leaves.png",
    ),
    (
        T_JUNGLE_LEAVES,
        "assets/minecraft/textures/block/jungle_leaves.png",
    ),
    (
        T_CHERRY_LEAVES,
        "assets/minecraft/textures/block/cherry_leaves.png",
    ),
    (
        T_MANGROVE_LEAVES,
        "assets/minecraft/textures/block/mangrove_leaves.png",
    ),
    (
        T_MUSHROOM_STEM,
        "assets/minecraft/textures/block/mushroom_stem.png",
    ),
    (
        T_RED_MUSHROOM_CAP,
        "assets/minecraft/textures/block/red_mushroom_block.png",
    ),
    (
        T_BROWN_MUSHROOM_CAP,
        "assets/minecraft/textures/block/brown_mushroom_block.png",
    ),
    (
        T_CACTUS_SIDE,
        "assets/minecraft/textures/block/cactus_side.png",
    ),
    (
        T_CACTUS_TOP,
        "assets/minecraft/textures/block/cactus_top.png",
    ),
    (
        T_OAK_PLANKS,
        "assets/minecraft/textures/block/oak_planks.png",
    ),
    (
        T_SPRUCE_PLANKS,
        "assets/minecraft/textures/block/spruce_planks.png",
    ),
    (
        T_STONE_BRICKS,
        "assets/minecraft/textures/block/stone_bricks.png",
    ),
    (
        T_MOSSY_STONE_BRICKS,
        "assets/minecraft/textures/block/mossy_stone_bricks.png",
    ),
    (T_OBSIDIAN, "assets/minecraft/textures/block/obsidian.png"),
    (
        T_NETHERRACK,
        "assets/minecraft/textures/block/netherrack.png",
    ),
    (
        T_PORTAL,
        "assets/minecraft/textures/block/nether_portal.png",
    ),
    (
        T_GOLD_BLOCK,
        "assets/minecraft/textures/block/gold_block.png",
    ),
    (
        T_PRISMARINE,
        "assets/minecraft/textures/block/prismarine.png",
    ),
    (
        T_SEA_LANTERN,
        "assets/minecraft/textures/block/sea_lantern.png",
    ),
    (T_LANTERN, "assets/minecraft/textures/block/glowstone.png"),
    (T_MOSS, "assets/minecraft/textures/block/moss_block.png"),
    (
        T_DRIPSTONE,
        "assets/minecraft/textures/block/dripstone_block.png",
    ),
    (T_SCULK, "assets/minecraft/textures/block/sculk.png"),
    (
        T_DIAMOND_ORE,
        "assets/minecraft/textures/block/diamond_ore.png",
    ),
    (T_GOLD_ORE, "assets/minecraft/textures/block/gold_ore.png"),
    (T_IRON_ORE, "assets/minecraft/textures/block/iron_ore.png"),
    (T_COAL_ORE, "assets/minecraft/textures/block/coal_ore.png"),
    (
        T_DEEPSLATE_DIAMOND_ORE,
        "assets/minecraft/textures/block/deepslate_diamond_ore.png",
    ),
    (
        T_DEEPSLATE_GOLD_ORE,
        "assets/minecraft/textures/block/deepslate_gold_ore.png",
    ),
    (
        T_DEEPSLATE_IRON_ORE,
        "assets/minecraft/textures/block/deepslate_iron_ore.png",
    ),
    (
        T_DEEPSLATE_COAL_ORE,
        "assets/minecraft/textures/block/deepslate_coal_ore.png",
    ),
    (
        T_ACACIA_PLANKS,
        "assets/minecraft/textures/block/acacia_planks.png",
    ),
    (
        T_DARK_OAK_PLANKS,
        "assets/minecraft/textures/block/dark_oak_planks.png",
    ),
    (
        T_BIRCH_PLANKS,
        "assets/minecraft/textures/block/birch_planks.png",
    ),
    (
        T_DIRT_PATH_TOP,
        "assets/minecraft/textures/block/dirt_path_top.png",
    ),
    (
        T_DIRT_PATH_SIDE,
        "assets/minecraft/textures/block/dirt_path_side.png",
    ),
    (
        T_FARMLAND_MOIST,
        "assets/minecraft/textures/block/farmland_moist.png",
    ),
    (
        T_HAY_SIDE,
        "assets/minecraft/textures/block/hay_block_side.png",
    ),
    (
        T_HAY_TOP,
        "assets/minecraft/textures/block/hay_block_top.png",
    ),
    (T_GLASS, "assets/minecraft/textures/block/glass.png"),
    (
        T_OAK_DOOR_BOT,
        "assets/minecraft/textures/block/oak_door_bottom.png",
    ),
    (
        T_OAK_DOOR_TOP,
        "assets/minecraft/textures/block/oak_door_top.png",
    ),
    (
        T_SPRUCE_DOOR_BOT,
        "assets/minecraft/textures/block/spruce_door_bottom.png",
    ),
    (
        T_SPRUCE_DOOR_TOP,
        "assets/minecraft/textures/block/spruce_door_top.png",
    ),
    (T_BOOKSHELF, "assets/minecraft/textures/block/bookshelf.png"),
    (
        T_FURNACE_FRONT,
        "assets/minecraft/textures/block/furnace_front.png",
    ),
    (
        T_CRAFTING_TOP,
        "assets/minecraft/textures/block/crafting_table_top.png",
    ),
    (
        T_CUT_SANDSTONE,
        "assets/minecraft/textures/block/cut_sandstone.png",
    ),
    (
        T_CHISELED_SANDSTONE,
        "assets/minecraft/textures/block/chiseled_sandstone.png",
    ),
    (
        T_MOSSY_COBBLESTONE,
        "assets/minecraft/textures/block/mossy_cobblestone.png",
    ),
    (T_GRANITE, "assets/minecraft/textures/block/granite.png"),
    (T_DIORITE, "assets/minecraft/textures/block/diorite.png"),
    (T_ANDESITE, "assets/minecraft/textures/block/andesite.png"),
    (T_TUFF, "assets/minecraft/textures/block/tuff.png"),
    (
        T_COARSE_DIRT,
        "assets/minecraft/textures/block/coarse_dirt.png",
    ),
    (
        T_CRYING_OBSIDIAN,
        "assets/minecraft/textures/block/crying_obsidian.png",
    ),
    (
        T_PUMPKIN_SIDE,
        "assets/minecraft/textures/block/pumpkin_side.png",
    ),
    (
        T_PUMPKIN_TOP,
        "assets/minecraft/textures/block/pumpkin_top.png",
    ),
    (T_MAGMA, "assets/minecraft/textures/block/magma.png"),
    (
        T_SHORT_GRASS,
        "assets/minecraft/textures/block/short_grass.png",
    ),
    (
        T_TALL_GRASS_BOT,
        "assets/minecraft/textures/block/tall_grass_bottom.png",
    ),
    (
        T_TALL_GRASS_TOP,
        "assets/minecraft/textures/block/tall_grass_top.png",
    ),
    (T_FERN, "assets/minecraft/textures/block/fern.png"),
    (T_DANDELION, "assets/minecraft/textures/block/dandelion.png"),
    (T_POPPY, "assets/minecraft/textures/block/poppy.png"),
    (
        T_OXEYE_DAISY,
        "assets/minecraft/textures/block/oxeye_daisy.png",
    ),
    (
        T_CORNFLOWER,
        "assets/minecraft/textures/block/cornflower.png",
    ),
    (
        T_AZURE_BLUET,
        "assets/minecraft/textures/block/azure_bluet.png",
    ),
    (
        T_SUNFLOWER_FRONT,
        "assets/minecraft/textures/block/sunflower_front.png",
    ),
    (
        T_PINK_PETALS,
        "assets/minecraft/textures/block/pink_petals.png",
    ),
    (
        T_SUGAR_CANE,
        "assets/minecraft/textures/block/sugar_cane.png",
    ),
    (
        T_BAMBOO_STALK,
        "assets/minecraft/textures/block/bamboo_stalk.png",
    ),
    (T_DEAD_BUSH, "assets/minecraft/textures/block/dead_bush.png"),
    (T_LILY_PAD, "assets/minecraft/textures/block/lily_pad.png"),
    (
        T_RED_MUSHROOM,
        "assets/minecraft/textures/block/red_mushroom.png",
    ),
    (
        T_BROWN_MUSHROOM,
        "assets/minecraft/textures/block/brown_mushroom.png",
    ),
    (
        T_SWEET_BERRY_BUSH,
        "assets/minecraft/textures/block/sweet_berry_bush_stage3.png",
    ),
    (
        T_WHEAT_MATURE,
        "assets/minecraft/textures/block/wheat_stage7.png",
    ),
    (T_TORCH, "assets/minecraft/textures/block/torch.png"),
    (T_SEAGRASS, "assets/minecraft/textures/block/seagrass.png"),
    (T_KELP, "assets/minecraft/textures/block/kelp.png"),
    (
        T_KELP_PLANT,
        "assets/minecraft/textures/block/kelp_plant.png",
    ),
    (
        T_TALL_SEAGRASS_BOT,
        "assets/minecraft/textures/block/tall_seagrass_bottom.png",
    ),
    (
        T_TALL_SEAGRASS_TOP,
        "assets/minecraft/textures/block/tall_seagrass_top.png",
    ),
    (
        T_GLOW_LICHEN,
        "assets/minecraft/textures/block/glow_lichen.png",
    ),
    (
        T_EMERALD_ORE,
        "assets/minecraft/textures/block/emerald_ore.png",
    ),
    (
        T_DEEPSLATE_EMERALD_ORE,
        "assets/minecraft/textures/block/deepslate_emerald_ore.png",
    ),
    (T_LAPIS_ORE, "assets/minecraft/textures/block/lapis_ore.png"),
    (
        T_DEEPSLATE_LAPIS_ORE,
        "assets/minecraft/textures/block/deepslate_lapis_ore.png",
    ),
    (
        T_COPPER_ORE,
        "assets/minecraft/textures/block/copper_ore.png",
    ),
    (
        T_DEEPSLATE_COPPER_ORE,
        "assets/minecraft/textures/block/deepslate_copper_ore.png",
    ),
    (
        T_REDSTONE_ORE,
        "assets/minecraft/textures/block/redstone_ore.png",
    ),
    (
        T_DEEPSLATE_REDSTONE_ORE,
        "assets/minecraft/textures/block/deepslate_redstone_ore.png",
    ),
    (
        T_RAW_IRON_BLOCK,
        "assets/minecraft/textures/block/raw_iron_block.png",
    ),
    (
        T_RAW_COPPER_BLOCK,
        "assets/minecraft/textures/block/raw_copper_block.png",
    ),
    (
        T_RAW_GOLD_BLOCK,
        "assets/minecraft/textures/block/raw_gold_block.png",
    ),
    (T_SULFUR, "assets/minecraft/textures/block/sulfur.png"),
    (
        T_POTENT_SULFUR,
        "assets/minecraft/textures/block/potent_sulfur.png",
    ),
    (
        T_SULFUR_SPIKE,
        "assets/minecraft/textures/block/sulfur_spike.png",
    ),
    (T_CINNABAR, "assets/minecraft/textures/block/cinnabar.png"),
    (
        T_BRITTLE_ICE,
        "assets/minecraft/textures/block/brittle_ice.png",
    ),
    (
        T_ICE_CRYSTAL,
        "assets/minecraft/textures/block/ice_crystal.png",
    ),
    (T_ICICLE, "assets/minecraft/textures/block/icicle.png"),
    (
        T_LEAF_LITTER,
        "assets/minecraft/textures/block/leaf_litter.png",
    ),
    (
        T_WILDFLOWERS,
        "assets/minecraft/textures/block/wildflowers.png",
    ),
];

pub const JAR_GRASS_SIDE_OVERLAY: &str =
    "assets/minecraft/textures/block/grass_block_side_overlay.png";

/// Default per-user cache file path (`atlas_16x16_v3.rgba`) shared by GUI & CLI.
pub fn default_cached_atlas_path() -> Option<std::path::PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")));
    base.map(|b| b.join("BeichenBiomes").join("atlas_16x16_v3.rgba"))
}

/// Load the cached official RGBA atlas if present, otherwise return the procedural fallback atlas.
///
/// Cached atlases from before the extended tile range keep every existing
/// (official or procedural) tile and only get the newly introduced tile range
/// filled from the current procedural atlas, so old `atlas_16x16_v3.rgba`
/// files stay usable without losing downloaded/original textures.
pub fn load_best_atlas_rgba() -> (Vec<u8>, bool) {
    if let Some(path) = default_cached_atlas_path() {
        if let Ok(mut bytes) = std::fs::read(&path) {
            if bytes.len() == ATLAS_BYTES {
                upgrade_cached_atlas_rgba(&mut bytes);
                return (bytes, true);
            }
        }
    }
    (build_procedural_atlas_rgba(), false)
}

fn tile_pixel_origin(tile: u8) -> (usize, usize) {
    let t = tile as usize;
    ((t % ATLAS_COLS) * TILE_PX, (t / ATLAS_COLS) * TILE_PX)
}

fn is_legacy_placeholder_tile(atlas: &[u8], tile: u8) -> bool {
    let (tx, ty) = tile_pixel_origin(tile);
    // Old v3 clients left unused atlas cells opaque white; the procedural
    // generator left a seeded gray texture instead. Match an entire tile,
    // never a single bright texel in a real resource pack.
    let first = (ty * ATLAS_W + tx) * 4;
    let white = atlas[first..first + 4] == [255; 4];
    for y in 0..TILE_PX {
        for x in 0..TILE_PX {
            let p = ((ty + y) * ATLAS_W + (tx + x)) * 4;
            let legacy = if white {
                [255; 4]
            } else {
                speck([200, 200, 200], x, y, tile as u32 + 11, 16, 255)
            };
            if atlas[p..p + 4] != legacy[..] {
                return false;
            }
        }
    }
    true
}

fn blit_procedural_tile(dst: &mut [u8], src: &[u8], tile: u8) {
    let (tx, ty) = tile_pixel_origin(tile);
    for y in 0..TILE_PX {
        let row = ((ty + y) * ATLAS_W + tx) * 4;
        let row_end = row + TILE_PX * 4;
        dst[row..row_end].copy_from_slice(&src[row..row_end]);
    }
}

fn upgrade_cached_atlas_rgba(cached: &mut [u8]) -> bool {
    if cached.len() != ATLAS_BYTES {
        return false;
    }
    let mut procedural = None;
    for tile in CACHED_UPGRADE_TILE_START..=CACHED_UPGRADE_TILE_END {
        if is_legacy_placeholder_tile(cached, tile) {
            let tiles = procedural.get_or_insert_with(build_procedural_atlas_rgba);
            blit_procedural_tile(cached, tiles, tile);
        }
    }
    procedural.is_some()
}

#[inline(always)]
fn h2(x: usize, y: usize, seed: u32) -> u32 {
    let mut h = (x as u32)
        .wrapping_mul(374_761_393)
        .wrapping_add((y as u32).wrapping_mul(668_265_263))
        .wrapping_add(seed.wrapping_mul(1_442_695_041));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^ (h >> 16)
}

#[inline(always)]
fn c8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline(always)]
fn speck(base: [i32; 3], x: usize, y: usize, seed: u32, amp: i32, a: u8) -> [u8; 4] {
    let d = (((h2(x, y, seed) & 255) as i32 - 128) * amp) / 128;
    [c8(base[0] + d), c8(base[1] + d), c8(base[2] + d), a]
}

fn paint_tile(buf: &mut [u8], tile: u8, mut f: impl FnMut(usize, usize) -> [u8; 4]) {
    let t = tile as usize;
    let tx = (t % ATLAS_COLS) * TILE_PX;
    let ty = (t / ATLAS_COLS) * TILE_PX;
    for y in 0..TILE_PX {
        for x in 0..TILE_PX {
            let p = ((ty + y) * ATLAS_W + (tx + x)) * 4;
            buf[p..p + 4].copy_from_slice(&f(x, y));
        }
    }
}

#[inline(always)]
fn add_jitter(base: [i32; 3], h: u32, amp: i32) -> [u8; 4] {
    let d = (((h & 255) as i32 - 128) * amp) / 128;
    [c8(base[0] + d), c8(base[1] + d), c8(base[2] + d), 255]
}

fn paint_speckled(buf: &mut [u8], tile: u8, base: [i32; 3], amp: i32, seed: u32) {
    paint_tile(buf, tile, |x, y| speck(base, x, y, seed, amp, 255));
}

fn paint_planks(buf: &mut [u8], tile: u8, base: [i32; 3], seed: u32) {
    paint_tile(buf, tile, |x, y| {
        let seam = (y % 4 == 0) || (x == ((y / 4) * 5 + 3) % 16);
        let c = if seam {
            [base[0] - 28, base[1] - 24, base[2] - 20]
        } else {
            base
        };
        speck(c, x, y, seed, 12, 255)
    });
}

fn paint_bark(buf: &mut [u8], tile: u8, base: [i32; 3], dark: [i32; 3], seed: u32) {
    paint_tile(buf, tile, |x, y| {
        let ridge = (h2(x, y / 3, seed) & 7) < 2;
        let col = if ridge { dark } else { base };
        speck(col, x, y, seed + 1, 14, 255)
    });
}

fn paint_log_top(buf: &mut [u8], tile: u8, bark: [i32; 3], wood: [i32; 3], seed: u32) {
    paint_tile(buf, tile, |x, y| {
        let edge = x == 0 || x == 15 || y == 0 || y == 15;
        let dx = (x as i32 - 7).abs().max((y as i32 - 7).abs());
        let ring = dx == 2 || dx == 5;
        let col = if edge {
            bark
        } else if ring {
            [wood[0] - 20, wood[1] - 18, wood[2] - 14]
        } else {
            wood
        };
        speck(col, x, y, seed, 10, 255)
    });
}

fn paint_leaves(buf: &mut [u8], tile: u8, base: [i32; 3], seed: u32) {
    paint_tile(buf, tile, |x, y| {
        let r = h2(x, y, seed) & 15;
        if r < 3 {
            speck(
                [base[0] - 42, base[1] - 42, base[2] - 42],
                x,
                y,
                seed + 1,
                12,
                255,
            )
        } else if r > 12 {
            speck(
                [base[0] + 22, base[1] + 22, base[2] + 22],
                x,
                y,
                seed + 2,
                10,
                255,
            )
        } else {
            speck(base, x, y, seed + 3, 18, 255)
        }
    });
}

fn paint_ore(buf: &mut [u8], tile: u8, rock: [i32; 3], ore: [i32; 3], seed: u32) {
    paint_tile(buf, tile, |x, y| {
        let cluster = (h2(x / 2, y / 2, seed) & 7) == 0 || (h2(x, y, seed + 7) & 15) == 0;
        let on_edge = x == 0 || y == 0 || x == 15 || y == 15;
        if cluster && !on_edge {
            speck(ore, x, y, seed + 3, 18, 255)
        } else {
            speck(rock, x, y, seed + 1, 16, 255)
        }
    });
}

fn paint_ore_dual(
    buf: &mut [u8],
    tile: u8,
    rock: [i32; 3],
    ore_a: [i32; 3],
    ore_b: [i32; 3],
    seed: u32,
) {
    paint_tile(buf, tile, |x, y| {
        let cluster = (h2(x / 2, y / 2, seed) & 7) == 0 || (h2(x, y, seed + 7) & 15) == 0;
        let on_edge = x == 0 || y == 0 || x == 15 || y == 15;
        if cluster && !on_edge {
            let ore = if (h2(x / 2, y / 2, seed + 9) & 3) == 0 {
                ore_b
            } else {
                ore_a
            };
            speck(ore, x, y, seed + 3, 18, 255)
        } else {
            speck(rock, x, y, seed + 1, 16, 255)
        }
    });
}

fn paint_raw_metal(
    buf: &mut [u8],
    tile: u8,
    base: [i32; 3],
    light: [i32; 3],
    dark: [i32; 3],
    patina: Option<[i32; 3]>,
    seed: u32,
) {
    paint_tile(buf, tile, |x, y| {
        let facet = h2(x / 2, y / 2, seed) & 7;
        let dark_edge = (h2(x, y, seed + 1) & 15) < 3;
        let col = if dark_edge {
            dark
        } else if facet == 0 {
            light
        } else if let Some(p) = patina {
            if (h2(x, y, seed + 5) & 31) == 0 {
                p
            } else {
                base
            }
        } else {
            base
        };
        speck(col, x, y, seed + 2, 12, 255)
    });
}

fn paint_bricks(
    buf: &mut [u8],
    tile: u8,
    base: [i32; 3],
    mortar: [i32; 3],
    mossy: bool,
    seed: u32,
) {
    paint_tile(buf, tile, |x, y| {
        let row = y / 4;
        let off = if (row & 1) == 0 { 0 } else { 4 };
        let is_mortar = (y % 4 == 0) || ((x + off) % 8 == 0);
        if is_mortar {
            if mossy && (h2(x, y, seed) & 3) == 0 {
                speck([82, 118, 56], x, y, seed + 2, 12, 255)
            } else {
                speck(mortar, x, y, seed + 1, 8, 255)
            }
        } else if mossy && (h2(x / 2, y / 2, seed + 9) & 7) == 0 {
            speck([88, 126, 62], x, y, seed + 4, 14, 255)
        } else {
            speck(base, x, y, seed + 5, 14, 255)
        }
    });
}

/// Generate a crisp 16×16 procedural pixel-art fallback atlas (`256×128` RGBA) in `< 1 ms`.
pub fn build_procedural_atlas_rgba() -> Vec<u8> {
    let mut buf = vec![255u8; ATLAS_BYTES];
    for t in 0..ATLAS_TILES as u8 {
        paint_tile(&mut buf, t, |x, y| {
            speck([200, 200, 200], x, y, t as u32 + 11, 16, 255)
        });
    }

    // Grass top (grayscale for exact biome tinting!)
    paint_tile(&mut buf, T_GRASS_TOP, |x, y| {
        speck([206, 206, 206], x, y, 1, 24, 255)
    });
    // Grass side (dirt with lush green overhang fringe)
    paint_tile(&mut buf, T_GRASS_SIDE, |x, y| {
        let fringe = 3 + (h2(x, 0, 2) % 3) as usize;
        if y < fringe {
            speck([116, 178, 72], x, y, 3, 20, 255)
        } else {
            speck([134, 96, 67], x, y, 4, 20, 255)
        }
    });
    paint_tile(&mut buf, T_DIRT, |x, y| {
        let pebble = (h2(x, y, 5) & 15) == 0;
        let base = if pebble { [112, 82, 58] } else { [134, 96, 67] };
        speck(base, x, y, 6, 20, 255)
    });
    paint_tile(&mut buf, T_STONE, |x, y| {
        let band = if (h2(x / 2, y, 7) & 3) == 0 { 118 } else { 132 };
        speck([band, band, band + 2], x, y, 8, 16, 255)
    });
    paint_bricks(
        &mut buf,
        T_COBBLESTONE,
        [132, 132, 136],
        [92, 92, 96],
        false,
        9,
    );
    paint_tile(&mut buf, T_DEEPSLATE, |x, y| {
        let band = if (y % 4 == 0) || (h2(x / 3, y, 10) & 3) == 0 {
            62
        } else {
            78
        };
        speck([band, band + 2, band + 8], x, y, 11, 14, 255)
    });
    paint_tile(&mut buf, T_BEDROCK, |x, y| {
        let dark = (h2(x / 2, y / 2, 12) & 1) == 0;
        speck(
            if dark { [38, 38, 42] } else { [78, 78, 84] },
            x,
            y,
            13,
            18,
            255,
        )
    });
    paint_tile(&mut buf, T_SAND, |x, y| {
        speck([224, 212, 162], x, y, 14, 16, 255)
    });
    paint_tile(&mut buf, T_RED_SAND, |x, y| {
        speck([196, 106, 52], x, y, 15, 16, 255)
    });
    paint_tile(&mut buf, T_GRAVEL, |x, y| {
        let g = 104 + ((h2(x, y, 16) & 3) as i32) * 16;
        speck([g, g - 2, g - 2], x, y, 17, 12, 255)
    });
    paint_tile(&mut buf, T_SANDSTONE_TOP, |x, y| {
        speck([222, 208, 158], x, y, 18, 12, 255)
    });
    paint_tile(&mut buf, T_SANDSTONE_SIDE, |x, y| {
        let col = if y < 3 {
            [224, 210, 160]
        } else if y == 3 || y == 11 {
            [192, 176, 128]
        } else {
            [214, 198, 148]
        };
        speck(col, x, y, 19, 12, 255)
    });
    paint_tile(&mut buf, T_RED_SANDSTONE, |x, y| {
        let col = if y == 3 || y == 11 {
            [156, 78, 34]
        } else {
            [186, 98, 46]
        };
        speck(col, x, y, 20, 12, 255)
    });
    paint_tile(&mut buf, T_CLAY, |x, y| {
        speck([162, 168, 180], x, y, 21, 14, 255)
    });
    paint_tile(&mut buf, T_PODZOL_TOP, |x, y| {
        let needle = (h2(x, y, 22) & 7) == 0;
        speck(
            if needle {
                [156, 114, 54]
            } else {
                [116, 82, 48]
            },
            x,
            y,
            23,
            18,
            255,
        )
    });
    paint_tile(&mut buf, T_PODZOL_SIDE, |x, y| {
        if y < 4 {
            speck([116, 82, 48], x, y, 24, 16, 255)
        } else {
            speck([134, 96, 67], x, y, 25, 18, 255)
        }
    });
    paint_tile(&mut buf, T_MYCELIUM_TOP, |x, y| {
        speck([136, 116, 134], x, y, 26, 18, 255)
    });
    paint_tile(&mut buf, T_MYCELIUM_SIDE, |x, y| {
        if y < 4 {
            speck([136, 116, 134], x, y, 27, 16, 255)
        } else {
            speck([134, 96, 67], x, y, 28, 18, 255)
        }
    });
    paint_tile(&mut buf, T_MUD, |x, y| {
        speck([66, 60, 64], x, y, 29, 12, 255)
    });
    paint_tile(&mut buf, T_SNOW, |x, y| {
        speck([244, 250, 254], x, y, 30, 8, 255)
    });
    paint_tile(&mut buf, T_GRASS_SNOW_SIDE, |x, y| {
        let fringe = 4 + (h2(x, 0, 31) % 3) as usize;
        if y < fringe {
            speck([242, 248, 252], x, y, 32, 8, 255)
        } else {
            speck([134, 96, 67], x, y, 33, 18, 255)
        }
    });
    paint_tile(&mut buf, T_ICE, |x, y| {
        let streak = (x + y) % 7 == 0;
        speck(
            if streak {
                [176, 212, 252]
            } else {
                [140, 186, 244]
            },
            x,
            y,
            34,
            10,
            255,
        )
    });
    paint_tile(&mut buf, T_PACKED_ICE, |x, y| {
        let streak = (x + y * 2) % 9 == 0;
        speck(
            if streak {
                [164, 198, 246]
            } else {
                [132, 174, 236]
            },
            x,
            y,
            35,
            12,
            255,
        )
    });
    paint_tile(&mut buf, T_CALCITE, |x, y| {
        speck([228, 228, 222], x, y, 36, 12, 255)
    });
    paint_tile(&mut buf, T_TERRACOTTA_WHITE, |x, y| {
        speck([212, 178, 162], x, y, 37, 10, 255)
    });
    paint_tile(&mut buf, T_TERRACOTTA_ORANGE, |x, y| {
        speck([168, 88, 42], x, y, 38, 10, 255)
    });
    paint_tile(&mut buf, T_TERRACOTTA_YELLOW, |x, y| {
        speck([192, 138, 46], x, y, 39, 10, 255)
    });
    paint_tile(&mut buf, T_TERRACOTTA_RED, |x, y| {
        speck([148, 62, 48], x, y, 40, 10, 255)
    });
    paint_tile(&mut buf, T_TERRACOTTA_BROWN, |x, y| {
        speck([84, 54, 40], x, y, 41, 10, 255)
    });
    paint_tile(&mut buf, T_TERRACOTTA_LGRAY, |x, y| {
        speck([140, 112, 102], x, y, 42, 10, 255)
    });

    // Water (grayscale ripple -> biome tinted & translucent!)
    paint_tile(&mut buf, T_WATER, |x, y| {
        let w = if (x + y * 2) % 6 == 0 { 22 } else { -8 };
        [c8(210 + w), c8(216 + w), c8(228 + w), 178]
    });
    // Lava (molten bright orange-yellow cells)
    paint_tile(&mut buf, T_LAVA, |x, y| {
        let hot = (h2(x / 2, y / 2, 44) & 3) == 0;
        speck(
            if hot { [254, 204, 62] } else { [238, 96, 20] },
            x,
            y,
            45,
            22,
            255,
        )
    });

    // Logs (bark sides + concentric ring tops)
    paint_bark(&mut buf, T_OAK_LOG_SIDE, [108, 84, 52], [78, 58, 34], 50);
    paint_log_top(&mut buf, T_OAK_LOG_TOP, [100, 78, 48], [166, 136, 88], 51);
    paint_tile(&mut buf, T_BIRCH_LOG_SIDE, |x, y| {
        let knot = (y == 3 || y == 9 || y == 13) && (h2(x / 3, y, 52) & 3) == 0;
        speck(
            if knot { [54, 52, 48] } else { [226, 224, 216] },
            x,
            y,
            53,
            12,
            255,
        )
    });
    paint_log_top(
        &mut buf,
        T_BIRCH_LOG_TOP,
        [214, 210, 202],
        [202, 186, 138],
        54,
    );
    paint_bark(&mut buf, T_SPRUCE_LOG_SIDE, [64, 46, 28], [44, 30, 18], 55);
    paint_log_top(&mut buf, T_SPRUCE_LOG_TOP, [58, 42, 26], [116, 88, 56], 56);
    paint_bark(
        &mut buf,
        T_DARK_OAK_LOG_SIDE,
        [58, 42, 26],
        [38, 28, 16],
        57,
    );
    paint_log_top(&mut buf, T_DARK_OAK_LOG_TOP, [52, 38, 22], [88, 66, 40], 58);
    paint_bark(
        &mut buf,
        T_PALE_OAK_LOG_SIDE,
        [104, 100, 98],
        [76, 72, 72],
        59,
    );
    paint_log_top(
        &mut buf,
        T_PALE_OAK_LOG_TOP,
        [96, 92, 90],
        [174, 168, 162],
        60,
    );
    paint_bark(
        &mut buf,
        T_ACACIA_LOG_SIDE,
        [108, 102, 94],
        [78, 74, 68],
        61,
    );
    paint_log_top(&mut buf, T_ACACIA_LOG_TOP, [98, 92, 84], [170, 98, 58], 62);
    paint_bark(&mut buf, T_JUNGLE_LOG_SIDE, [92, 74, 42], [68, 58, 30], 63);
    paint_log_top(&mut buf, T_JUNGLE_LOG_TOP, [84, 68, 38], [158, 120, 76], 64);
    paint_bark(&mut buf, T_CHERRY_LOG_SIDE, [64, 42, 50], [44, 28, 36], 65);
    paint_log_top(
        &mut buf,
        T_CHERRY_LOG_TOP,
        [58, 38, 46],
        [220, 174, 168],
        66,
    );
    paint_bark(
        &mut buf,
        T_MANGROVE_LOG_SIDE,
        [86, 68, 52],
        [62, 48, 36],
        67,
    );
    paint_log_top(
        &mut buf,
        T_MANGROVE_LOG_TOP,
        [80, 62, 48],
        [122, 64, 56],
        68,
    );

    // Leaves (grayscale for biome-tinted types, pink for cherry, silver-sage for pale oak)
    paint_leaves(&mut buf, T_OAK_LEAVES, [196, 196, 196], 70);
    paint_leaves(&mut buf, T_BIRCH_LEAVES, [198, 198, 198], 71);
    paint_leaves(&mut buf, T_SPRUCE_LEAVES, [186, 186, 186], 72);
    paint_leaves(&mut buf, T_DARK_OAK_LEAVES, [188, 188, 188], 73);
    paint_leaves(&mut buf, T_PALE_OAK_LEAVES, [126, 136, 124], 74);
    paint_leaves(&mut buf, T_ACACIA_LEAVES, [196, 196, 196], 75);
    paint_leaves(&mut buf, T_JUNGLE_LEAVES, [194, 194, 194], 76);
    paint_leaves(&mut buf, T_CHERRY_LEAVES, [242, 172, 204], 77);
    paint_leaves(&mut buf, T_MANGROVE_LEAVES, [192, 192, 192], 78);

    // Mushrooms & Cactus
    paint_tile(&mut buf, T_MUSHROOM_STEM, |x, y| {
        speck([210, 202, 186], x, y, 79, 14, 255)
    });
    paint_tile(&mut buf, T_RED_MUSHROOM_CAP, |x, y| {
        let spot = (h2(x / 3, y / 3, 80) & 7) == 0;
        speck(
            if spot { [236, 232, 224] } else { [196, 46, 40] },
            x,
            y,
            81,
            14,
            255,
        )
    });
    paint_tile(&mut buf, T_BROWN_MUSHROOM_CAP, |x, y| {
        speck([152, 114, 82], x, y, 82, 16, 255)
    });
    paint_tile(&mut buf, T_CACTUS_SIDE, |x, y| {
        let rib = x % 4 == 0;
        speck(
            if rib { [56, 98, 40] } else { [82, 138, 56] },
            x,
            y,
            83,
            12,
            255,
        )
    });
    paint_tile(&mut buf, T_CACTUS_TOP, |x, y| {
        speck([86, 142, 60], x, y, 84, 14, 255)
    });

    // Planks, structures & cave dressings
    paint_tile(&mut buf, T_OAK_PLANKS, |x, y| {
        let seam = (y % 4 == 0) || (x == ((y / 4) * 5) % 16);
        speck(
            if seam { [132, 102, 60] } else { [172, 138, 86] },
            x,
            y,
            85,
            10,
            255,
        )
    });
    paint_tile(&mut buf, T_SPRUCE_PLANKS, |x, y| {
        let seam = (y % 4 == 0) || (x == ((y / 4) * 5) % 16);
        speck(
            if seam { [82, 58, 34] } else { [116, 86, 52] },
            x,
            y,
            86,
            10,
            255,
        )
    });
    paint_bricks(
        &mut buf,
        T_STONE_BRICKS,
        [126, 128, 132],
        [88, 90, 94],
        false,
        87,
    );
    paint_bricks(
        &mut buf,
        T_MOSSY_STONE_BRICKS,
        [122, 126, 122],
        [84, 88, 82],
        true,
        88,
    );
    paint_tile(&mut buf, T_OBSIDIAN, |x, y| {
        let fleck = (h2(x, y, 89) & 7) == 0;
        speck(
            if fleck { [62, 34, 96] } else { [22, 16, 36] },
            x,
            y,
            90,
            12,
            255,
        )
    });
    paint_tile(&mut buf, T_NETHERRACK, |x, y| {
        speck([110, 44, 44], x, y, 91, 20, 255)
    });
    paint_tile(&mut buf, T_PORTAL, |x, y| {
        let swirl = (x + y * 2) % 5 == 0;
        speck(
            if swirl {
                [196, 98, 254]
            } else {
                [132, 38, 218]
            },
            x,
            y,
            92,
            18,
            235,
        )
    });
    paint_tile(&mut buf, T_GOLD_BLOCK, |x, y| {
        let rim = x == 0 || y == 0 || x == 15 || y == 15;
        speck(
            if rim { [214, 166, 36] } else { [248, 214, 68] },
            x,
            y,
            93,
            12,
            255,
        )
    });
    paint_bricks(
        &mut buf,
        T_PRISMARINE,
        [96, 166, 154],
        [64, 118, 114],
        false,
        94,
    );
    paint_tile(&mut buf, T_SEA_LANTERN, |x, y| {
        let core = (3..=12).contains(&x) && (3..=12).contains(&y);
        speck(
            if core {
                [224, 250, 246]
            } else {
                [146, 206, 198]
            },
            x,
            y,
            95,
            10,
            255,
        )
    });
    paint_tile(&mut buf, T_LANTERN, |x, y| {
        let core = (2..=13).contains(&x) && (2..=13).contains(&y);
        speck(
            if core {
                [254, 218, 108]
            } else {
                [164, 116, 48]
            },
            x,
            y,
            96,
            14,
            255,
        )
    });
    paint_tile(&mut buf, T_MOSS, |x, y| {
        speck([104, 142, 58], x, y, 97, 20, 255)
    });
    paint_tile(&mut buf, T_DRIPSTONE, |x, y| {
        speck([138, 114, 96], x, y, 98, 16, 255)
    });
    paint_tile(&mut buf, T_SCULK, |x, y| {
        let glow = (h2(x, y, 99) & 15) == 0;
        speck(
            if glow { [32, 186, 194] } else { [14, 34, 44] },
            x,
            y,
            100,
            12,
            255,
        )
    });

    // Ores (stone & deepslate variants!)
    paint_ore(
        &mut buf,
        T_DIAMOND_ORE,
        [128, 130, 134],
        [74, 232, 236],
        101,
    );
    paint_ore(&mut buf, T_GOLD_ORE, [128, 130, 134], [244, 206, 62], 102);
    paint_ore(&mut buf, T_IRON_ORE, [128, 130, 134], [210, 182, 158], 103);
    paint_ore(&mut buf, T_COAL_ORE, [128, 130, 134], [42, 42, 46], 104);
    paint_ore(
        &mut buf,
        T_DEEPSLATE_DIAMOND_ORE,
        [72, 74, 82],
        [74, 232, 236],
        105,
    );
    paint_ore(
        &mut buf,
        T_DEEPSLATE_GOLD_ORE,
        [72, 74, 82],
        [244, 206, 62],
        106,
    );
    paint_ore(
        &mut buf,
        T_DEEPSLATE_IRON_ORE,
        [72, 74, 82],
        [210, 182, 158],
        107,
    );
    paint_ore(
        &mut buf,
        T_DEEPSLATE_COAL_ORE,
        [72, 74, 82],
        [36, 36, 40],
        108,
    );
    paint_ore(&mut buf, T_EMERALD_ORE, [128, 130, 134], [42, 196, 92], 180);
    paint_ore_dual(
        &mut buf,
        T_LAPIS_ORE,
        [128, 130, 134],
        [44, 84, 214],
        [86, 134, 238],
        182,
    );
    paint_ore_dual(
        &mut buf,
        T_COPPER_ORE,
        [128, 130, 134],
        [226, 120, 52],
        [72, 168, 144],
        184,
    );
    paint_ore(
        &mut buf,
        T_REDSTONE_ORE,
        [128, 130, 134],
        [218, 36, 42],
        186,
    );
    paint_ore(
        &mut buf,
        T_DEEPSLATE_EMERALD_ORE,
        [72, 74, 82],
        [42, 196, 92],
        188,
    );
    paint_ore_dual(
        &mut buf,
        T_DEEPSLATE_LAPIS_ORE,
        [72, 74, 82],
        [44, 84, 214],
        [86, 134, 238],
        190,
    );
    paint_ore_dual(
        &mut buf,
        T_DEEPSLATE_COPPER_ORE,
        [72, 74, 82],
        [226, 120, 52],
        [72, 168, 144],
        192,
    );
    paint_ore(
        &mut buf,
        T_DEEPSLATE_REDSTONE_ORE,
        [72, 74, 82],
        [218, 36, 42],
        194,
    );
    paint_raw_metal(
        &mut buf,
        T_RAW_IRON_BLOCK,
        [196, 168, 148],
        [224, 202, 184],
        [138, 112, 96],
        None,
        196,
    );
    paint_raw_metal(
        &mut buf,
        T_RAW_COPPER_BLOCK,
        [202, 112, 68],
        [236, 154, 96],
        [132, 68, 42],
        Some([66, 148, 126]),
        198,
    );
    paint_raw_metal(
        &mut buf,
        T_RAW_GOLD_BLOCK,
        [228, 190, 66],
        [252, 226, 112],
        [158, 118, 32],
        None,
        200,
    );

    // Extended architecture & geology fallbacks (`86..=113`)
    paint_planks(&mut buf, T_ACACIA_PLANKS, [172, 92, 52], 111);
    paint_planks(&mut buf, T_DARK_OAK_PLANKS, [72, 48, 28], 112);
    paint_planks(&mut buf, T_BIRCH_PLANKS, [196, 178, 126], 113);
    paint_speckled(&mut buf, T_DIRT_PATH_TOP, [154, 126, 74], 16, 114);
    paint_tile(&mut buf, T_DIRT_PATH_SIDE, |x, y| {
        if y <= 2 {
            add_jitter([154, 126, 74], h2(x, y, 115), 14)
        } else {
            add_jitter([136, 98, 66], h2(x, y, 116), 20)
        }
    });
    paint_tile(&mut buf, T_FARMLAND_MOIST, |x, y| {
        let furrow = if (y % 4) == 0 {
            [66, 38, 22]
        } else {
            [92, 56, 32]
        };
        add_jitter(furrow, h2(x, y, 117), 12)
    });
    paint_tile(&mut buf, T_HAY_SIDE, |x, y| {
        if y == 4 || y == 11 {
            [184, 52, 42, 255]
        } else {
            add_jitter([206, 174, 56], h2(x, y / 2, 118), 18)
        }
    });
    paint_speckled(&mut buf, T_HAY_TOP, [202, 168, 52], 18, 119);
    paint_tile(&mut buf, T_GLASS, |x, y| {
        if x == 0 || x == 15 || y == 0 || y == 15 || (x + y == 7 && x >= 2 && x <= 5) {
            [212, 236, 246, 255]
        } else {
            [180, 220, 236, 68]
        }
    });
    paint_planks(&mut buf, T_OAK_DOOR_BOT, [156, 118, 68], 120);
    paint_tile(&mut buf, T_OAK_DOOR_TOP, |x, y| {
        let win = (x >= 3 && x <= 6 || x >= 9 && x <= 12) && y >= 3 && y <= 8;
        if win {
            [170, 210, 228, 110]
        } else {
            add_jitter([156, 118, 68], h2(x, y, 121), 14)
        }
    });
    paint_planks(&mut buf, T_SPRUCE_DOOR_BOT, [110, 78, 48], 122);
    paint_planks(&mut buf, T_SPRUCE_DOOR_TOP, [110, 78, 48], 123);
    paint_tile(&mut buf, T_BOOKSHELF, |x, y| {
        if y <= 1 || y == 7 || y == 8 || y >= 14 {
            add_jitter([168, 134, 84], h2(x, y, 124), 12)
        } else {
            let book = match (x + (y / 8) * 3) % 4 {
                0 => [156, 48, 44],
                1 => [48, 108, 152],
                2 => [64, 136, 68],
                _ => [186, 148, 64],
            };
            add_jitter(book, h2(x, y, 125), 14)
        }
    });
    paint_tile(&mut buf, T_FURNACE_FRONT, |x, y| {
        let mouth = x >= 4 && x <= 11 && ((y >= 3 && y <= 6) || (y >= 10 && y <= 13));
        if mouth {
            [44, 44, 48, 255]
        } else {
            add_jitter([126, 128, 132], h2(x, y, 126), 16)
        }
    });
    paint_planks(&mut buf, T_CRAFTING_TOP, [156, 106, 64], 127);
    paint_speckled(&mut buf, T_CUT_SANDSTONE, [224, 212, 166], 10, 128);
    paint_speckled(&mut buf, T_CHISELED_SANDSTONE, [220, 206, 158], 14, 129);
    paint_tile(&mut buf, T_MOSSY_COBBLESTONE, |x, y| {
        let moss = (h2(x / 2, y / 2, 130) & 3) == 0;
        if moss {
            add_jitter([88, 126, 62], h2(x, y, 131), 16)
        } else {
            add_jitter([124, 126, 130], h2(x, y, 132), 20)
        }
    });
    paint_speckled(&mut buf, T_GRANITE, [156, 110, 92], 22, 133);
    paint_speckled(&mut buf, T_DIORITE, [196, 198, 202], 24, 134);
    paint_speckled(&mut buf, T_ANDESITE, [136, 138, 142], 18, 135);
    paint_speckled(&mut buf, T_TUFF, [108, 110, 104], 18, 136);
    paint_speckled(&mut buf, T_COARSE_DIRT, [118, 86, 58], 26, 137);
    paint_ore(
        &mut buf,
        T_CRYING_OBSIDIAN,
        [26, 18, 38],
        [156, 64, 236],
        138,
    );
    paint_tile(&mut buf, T_PUMPKIN_SIDE, |x, y| {
        let rib = if (x % 4) == 0 {
            [186, 102, 24]
        } else {
            [218, 124, 30]
        };
        add_jitter(rib, h2(x, y, 139), 12)
    });
    paint_speckled(&mut buf, T_PUMPKIN_TOP, [206, 118, 28], 14, 140);
    paint_ore(&mut buf, T_MAGMA, [72, 34, 26], [244, 146, 36], 141);

    // Cross-mesh flora fallbacks (`114..=134`) with crisp alpha cutout!
    let paint_blades = |buf: &mut [u8], tile: u8, col: [i32; 3], tall: bool, seed: u32| {
        paint_tile(buf, tile, |x, y| {
            let y_min = if tall { 1 } else { 5 };
            if y < y_min {
                return [0, 0, 0, 0];
            }
            let bx =
                (x as i32 + ((15 - y as i32) / 4) * if (x & 2) == 0 { 1 } else { -1 }) as usize;
            let on_blade = (bx % 3 == 1 && x >= 1 && x <= 14)
                || (y >= 12 && x >= 2 && x <= 13 && ((x + y) & 1) == 0);
            if on_blade {
                add_jitter(col, h2(x, y, seed), 18)
            } else {
                [0, 0, 0, 0]
            }
        });
    };
    paint_blades(&mut buf, T_SHORT_GRASS, [182, 182, 182], false, 150);
    paint_blades(&mut buf, T_TALL_GRASS_BOT, [182, 182, 182], true, 151);
    paint_blades(&mut buf, T_TALL_GRASS_TOP, [188, 188, 188], false, 152);
    paint_blades(&mut buf, T_FERN, [170, 170, 170], false, 153);
    let paint_flower = |buf: &mut [u8], tile: u8, petal: [u8; 3], center: [u8; 3]| {
        paint_tile(buf, tile, |x, y| {
            let dx = x as i32 - 8;
            let dy = y as i32 - 6;
            if dx * dx + dy * dy <= 2 {
                [center[0], center[1], center[2], 255]
            } else if dx * dx + dy * dy <= 9 {
                [petal[0], petal[1], petal[2], 255]
            } else if (x == 8 || (x == 7 && y > 11)) && y >= 9 {
                [64, 138, 48, 255]
            } else {
                [0, 0, 0, 0]
            }
        });
    };
    paint_flower(&mut buf, T_DANDELION, [246, 224, 52], [255, 240, 120]);
    paint_flower(&mut buf, T_POPPY, [224, 42, 42], [68, 24, 24]);
    paint_flower(&mut buf, T_OXEYE_DAISY, [242, 244, 248], [240, 206, 62]);
    paint_flower(&mut buf, T_CORNFLOWER, [78, 126, 232], [44, 72, 168]);
    paint_flower(&mut buf, T_AZURE_BLUET, [224, 234, 246], [232, 206, 94]);
    paint_flower(&mut buf, T_SUNFLOWER_FRONT, [248, 208, 36], [108, 66, 26]);
    paint_tile(&mut buf, T_PINK_PETALS, |x, y| {
        if (h2(x / 2, y / 2, 154) & 7) == 0 {
            [244, 178, 208, 255]
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_tile(&mut buf, T_LEAF_LITTER, |x, y| {
        let v = h2(x / 4, y / 4, 268);
        if v & 3 == 0 || !matches!((x % 4, y % 4), (1, 0..=2) | (2, 1..=3)) {
            return [0; 4];
        }
        let color = if v & 8 == 0 {
            [142, 83, 40]
        } else {
            [183, 119, 56]
        };
        add_jitter(color, h2(x, y, 269), 16)
    });
    paint_tile(&mut buf, T_WILDFLOWERS, |x, y| {
        let v = h2(x / 4, y / 4, 270);
        match (v & 3, x % 4, y % 4) {
            (0, _, _) => [0; 4],
            (_, 1, 1) => [238, 160, 40, 255],
            (_, 1, 0 | 2) | (_, 0 | 2, 1) => [255, 226, 116, 255],
            _ => [0; 4],
        }
    });
    paint_tile(&mut buf, T_SUGAR_CANE, |x, y| {
        if x == 4 || x == 5 || x == 10 || x == 11 {
            add_jitter([154, 212, 108], h2(x, y, 155), 16)
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_tile(&mut buf, T_BAMBOO_STALK, |x, y| {
        if x >= 6 && x <= 9 {
            let joint = (y % 6) == 0;
            if joint {
                [134, 172, 66, 255]
            } else {
                add_jitter([104, 156, 48], h2(x, y, 156), 12)
            }
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_blades(&mut buf, T_DEAD_BUSH, [134, 96, 54], false, 157);
    paint_tile(&mut buf, T_LILY_PAD, |x, y| {
        let dx = x as i32 - 8;
        let dy = y as i32 - 8;
        if dx * dx + dy * dy <= 38 && !(dx > 0 && dy.abs() <= 1) {
            add_jitter([128, 172, 92], h2(x, y, 158), 14)
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_flower(&mut buf, T_RED_MUSHROOM, [212, 46, 44], [244, 240, 232]);
    paint_flower(&mut buf, T_BROWN_MUSHROOM, [148, 112, 82], [164, 126, 94]);
    paint_tile(&mut buf, T_SWEET_BERRY_BUSH, |x, y| {
        if y >= 4 && x >= 2 && x <= 13 && (h2(x, y, 159) & 3) != 0 {
            if (h2(x, y, 160) & 7) == 0 {
                [214, 34, 48, 255]
            } else {
                add_jitter([52, 110, 56], h2(x, y, 161), 14)
            }
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_blades(&mut buf, T_WHEAT_MATURE, [224, 188, 62], true, 162);
    paint_tile(&mut buf, T_TORCH, |x, y| {
        if x >= 7 && x <= 8 && y >= 5 && y <= 15 {
            if y <= 7 {
                [255, 224, 92, 255]
            } else {
                [134, 96, 58, 255]
            }
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_blades(&mut buf, T_SEAGRASS, [58, 148, 72], false, 163);
    // Wavy kelp tip (`T_KELP`) — tapers toward top with organic swaying olive-emerald fronds.
    paint_tile(&mut buf, T_KELP, |x, y| {
        if y < 3 {
            return [0, 0, 0, 0];
        }
        let sway = ((y as f32 * 0.55).sin() * 2.2) as i32;
        let cx = 8 + sway;
        let dx = (x as i32 - cx).abs();
        let width = if y < 6 { 2 } else { 3 + ((y + x) % 2) as i32 };
        if dx <= width {
            let base = if dx <= 1 {
                [54, 134, 48]
            } else {
                [76, 164, 58]
            };
            add_jitter(base, h2(x, y, 164), 14)
        } else {
            [0, 0, 0, 0]
        }
    });
    // Continuous kelp plant stalk (`T_KELP_PLANT`) — full height 0..16 so stacked blocks connect seamlessly.
    paint_tile(&mut buf, T_KELP_PLANT, |x, y| {
        let sway = ((y as f32 * 0.62).sin() * 2.1) as i32;
        let cx = 8 + sway;
        let dx = (x as i32 - cx).abs();
        let leaf = (y % 4 == 1 && dx <= 4) || dx <= 2;
        if leaf {
            let base = if dx <= 1 {
                [46, 122, 44]
            } else {
                [70, 152, 54]
            };
            add_jitter(base, h2(x, y, 165), 14)
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_blades(&mut buf, T_TALL_SEAGRASS_BOT, [46, 134, 62], true, 166);
    paint_blades(&mut buf, T_TALL_SEAGRASS_TOP, [66, 162, 78], false, 167);
    paint_tile(&mut buf, T_GLOW_LICHEN, |x, y| {
        let h = h2(x, y, 168);
        if (h & 3) == 0 && x >= 1 && x <= 14 && y >= 1 && y <= 14 {
            add_jitter([136, 178, 158], h, 16)
        } else {
            [0, 0, 0, 0]
        }
    });

    // 26.4 cave materials: sulfur, cinnabar, brittle ice, ice crystal & icicle.
    paint_tile(&mut buf, T_SULFUR, |x, y| {
        let vein = (h2(x / 2, y, 202) & 7) < 2 || ((x + y * 2) % 9) == 0;
        let col = if vein { [176, 142, 28] } else { [232, 208, 48] };
        speck(col, x, y, 203, 14, 255)
    });
    paint_tile(&mut buf, T_POTENT_SULFUR, |x, y| {
        let bubble = (h2(x / 2, y / 2, 204) & 7) == 0;
        let streak = (x + y * 2) % 7 == 0;
        let col = if bubble {
            [250, 236, 82]
        } else if streak {
            [124, 200, 100]
        } else {
            [192, 150, 26]
        };
        speck(col, x, y, 205, 12, 255)
    });
    paint_tile(&mut buf, T_SULFUR_SPIKE, |x, y| {
        let dx = (x as i32 - 8).abs();
        let half = if (3..=12).contains(&y) {
            1 + ((12 - y) / 3) as i32
        } else {
            0
        };
        if half > 0 && dx <= half {
            let edge = dx == half;
            let base = if edge {
                [170, 138, 26]
            } else if x == 8 {
                [250, 228, 84]
            } else {
                [222, 190, 44]
            };
            add_jitter(base, h2(x, y, 206), 10)
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_tile(&mut buf, T_CINNABAR, |x, y| {
        let vein = (h2(x / 3, y, 207) & 3) == 0 || (x + y) % 11 == 0;
        let col = if vein {
            [96, 20, 28]
        } else if (h2(x, y, 208) & 15) == 0 {
            [204, 74, 62]
        } else {
            [156, 38, 46]
        };
        speck(col, x, y, 209, 12, 255)
    });
    paint_tile(&mut buf, T_BRITTLE_ICE, |x, y| {
        let crack = (x + y * 2) % 9 == 0
            || (x * 3 + y) % 11 == 0
            || ((x as i32 - y as i32).abs() == 5 && y % 3 != 0);
        let base = if crack {
            [104, 158, 196]
        } else if y < 4 {
            [208, 242, 252]
        } else {
            [174, 226, 244]
        };
        speck(base, x, y, 210, 8, 255)
    });
    paint_tile(&mut buf, T_ICE_CRYSTAL, |x, y| {
        let dx = (x as i32 - 8).abs();
        let half = match y {
            0..=2 => 1,
            3..=6 => 2,
            7..=10 => 3,
            _ => 4,
        };
        if dx <= half && !(y < 2 && dx > 0) {
            let edge = dx == half || y == 15;
            let base = if edge {
                [108, 184, 228]
            } else if (x + y) % 5 == 0 {
                [238, 252, 255]
            } else {
                [162, 224, 248]
            };
            add_jitter(base, h2(x, y, 211), 8)
        } else {
            [0, 0, 0, 0]
        }
    });
    paint_tile(&mut buf, T_ICICLE, |x, y| {
        let dx = (x as i32 - 8).abs();
        let half = ((15 - y) / 4) as i32;
        if dx <= half {
            let edge = dx == half;
            let base = if edge {
                [110, 174, 218]
            } else if dx == 0 && y < 8 {
                [240, 252, 255]
            } else {
                [180, 228, 248]
            };
            add_jitter(base, h2(x, y, 212), 8)
        } else {
            [0, 0, 0, 0]
        }
    });

    paint_tile(&mut buf, T_SOLID_WHITE, |_, _| [255, 255, 255, 255]);
    buf
}

/// Build 4-level per-tile mipmap pyramid (`16→8→4→2→1` strictly inside each tile boundary
/// so neighbor tiles never bleed across seams!).
pub fn build_mipmapped_levels(base_rgba: &[u8]) -> Vec<(usize, usize, Vec<u8>)> {
    let mut levels = Vec::with_capacity(5);
    levels.push((ATLAS_W, ATLAS_H, base_rgba.to_vec()));
    let mut cw = ATLAS_W;
    let mut ch = ATLAS_H;
    for _ in 1..=4 {
        let nw = cw >> 1;
        let nh = ch >> 1;
        let prev = &levels.last().unwrap().2;
        let mut next = vec![0u8; nw * nh * 4];
        for y in 0..nh {
            for x in 0..nw {
                let mut r = 0u32;
                let mut g = 0u32;
                let mut b = 0u32;
                let mut a_sum = 0u32;
                let mut w_sum = 0u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let o = ((y * 2 + dy) * cw + (x * 2 + dx)) * 4;
                        let a = prev[o + 3] as u32;
                        a_sum += a;
                        if a > 0 {
                            r += prev[o] as u32 * a;
                            g += prev[o + 1] as u32 * a;
                            b += prev[o + 2] as u32 * a;
                            w_sum += a;
                        }
                    }
                }
                let dst = (y * nw + x) * 4;
                if w_sum > 0 {
                    next[dst] = (r / w_sum) as u8;
                    next[dst + 1] = (g / w_sum) as u8;
                    next[dst + 2] = (b / w_sum) as u8;
                    next[dst + 3] = (a_sum / 4) as u8;
                }
            }
        }
        levels.push((nw, nh, next));
        cw = nw;
        ch = nh;
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile_row_range(tile: u8, y: usize) -> std::ops::Range<usize> {
        let tx = (tile as usize % ATLAS_COLS) * TILE_PX;
        let ty = (tile as usize / ATLAS_COLS) * TILE_PX;
        let row = ((ty + y) * ATLAS_W + tx) * 4;
        row..row + TILE_PX * 4
    }

    fn legacy_placeholder_atlas() -> Vec<u8> {
        let mut buf = build_procedural_atlas_rgba();
        for tile in CACHED_UPGRADE_TILE_START..=CACHED_UPGRADE_TILE_END {
            paint_tile(&mut buf, tile, |x, y| {
                speck([200, 200, 200], x, y, tile as u32 + 11, 16, 255)
            });
        }
        buf
    }

    #[test]
    fn new_ore_and_cave_tiles_are_distinct_fallbacks() {
        let atlas = build_procedural_atlas_rgba();
        let new_tiles = [
            T_EMERALD_ORE,
            T_DEEPSLATE_EMERALD_ORE,
            T_LAPIS_ORE,
            T_DEEPSLATE_LAPIS_ORE,
            T_COPPER_ORE,
            T_DEEPSLATE_COPPER_ORE,
            T_REDSTONE_ORE,
            T_DEEPSLATE_REDSTONE_ORE,
            T_RAW_IRON_BLOCK,
            T_RAW_COPPER_BLOCK,
            T_RAW_GOLD_BLOCK,
            T_SULFUR,
            T_POTENT_SULFUR,
            T_SULFUR_SPIKE,
            T_CINNABAR,
            T_BRITTLE_ICE,
            T_ICE_CRYSTAL,
            T_ICICLE,
            T_LEAF_LITTER,
            T_WILDFLOWERS,
        ];
        for &tile in &new_tiles {
            assert!(
                tile >= CACHED_UPGRADE_TILE_START && tile <= CACHED_UPGRADE_TILE_END,
                "tile {tile} outside upgraded range"
            );
            assert!(
                !is_legacy_placeholder_tile(&atlas, tile),
                "tile {tile} still has the legacy placeholder art"
            );
        }
        for i in 0..new_tiles.len() {
            for j in (i + 1)..new_tiles.len() {
                let a = new_tiles[i];
                let b = new_tiles[j];
                let identical = (0..TILE_PX)
                    .all(|y| &atlas[tile_row_range(a, y)] == &atlas[tile_row_range(b, y)]);
                assert!(!identical, "new tiles {a} and {b} must look distinct");
            }
        }
    }

    #[test]
    fn cached_atlas_upgrade_preserves_old_tiles_and_fills_new_range() {
        let procedural = build_procedural_atlas_rgba();
        let mut cached = legacy_placeholder_atlas();
        for tile in [T_DEEPSLATE_REDSTONE_ORE, T_LEAF_LITTER, T_WILDFLOWERS] {
            paint_tile(&mut cached, tile, |_, _| [255; 4]);
        }
        paint_tile(&mut cached, T_GRASS_TOP, |_, _| [11, 22, 33, 255]);
        paint_tile(&mut cached, T_DIAMOND_ORE, |_, _| [44, 55, 66, 255]);
        let mut upgraded = cached.clone();
        assert!(upgrade_cached_atlas_rgba(&mut upgraded));

        assert_eq!(
            &upgraded[tile_row_range(T_GRASS_TOP, 0).start..][..4],
            &[11u8, 22, 33, 255][..]
        );
        assert_eq!(
            &upgraded[tile_row_range(T_DIAMOND_ORE, 0).start..][..4],
            &[44u8, 55, 66, 255][..]
        );
        for tile in CACHED_UPGRADE_TILE_START..=CACHED_UPGRADE_TILE_END {
            for y in 0..TILE_PX {
                let r = tile_row_range(tile, y);
                assert_eq!(&upgraded[r.clone()], &procedural[r]);
            }
        }
        let snapshot = upgraded.clone();
        assert!(!upgrade_cached_atlas_rgba(&mut upgraded));
        assert_eq!(upgraded, snapshot);

        // A cache built with new official tiles keeps those tiles untouched.
        let mut new_cache = procedural.clone();
        paint_tile(&mut new_cache, T_BRITTLE_ICE, |x, y| {
            if x == 15 && y == 15 {
                [7, 8, 9, 255]
            } else {
                [255; 4]
            }
        });
        let before = new_cache.clone();
        assert!(!upgrade_cached_atlas_rgba(&mut new_cache));
        assert_eq!(new_cache, before);
    }
}
