//! Worldgen block-entity payloads: features that place a block-entity block
//! must leave the compound the live chunk loads (`ProtoChunk.blockEntities`).
//! * sculk patches (deep dark / ancient city) give every shrieker and
//!   catalyst its block entity, so the live world registers the shrieker's
//!   vibration listener;
//! * `DesertWellFeature` suspicious sand carries its archaeology loot table;
//! * `BonusChestFeature` carries `chests/spawn_bonus_chest`;
//! * `EndGatewayFeature` writes the configured exit;
//! * a structure template placed through the feature-level adapter merges its
//!   full block-entity data.

use std::collections::HashMap;
use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, List, Tag};
use mc_random::RandomSource;
use mc_worldgen::chunk::ProtoChunkSections;
use mc_worldgen::climate::Sampler;
use mc_worldgen::feature::blocks::{block, block_name};
use mc_worldgen::feature::config::ConfiguredFeature;
use mc_worldgen::feature::region::{FeatureChunk, FeatureRegion, RegionChunks};
use mc_worldgen::feature::registry;
use mc_worldgen::feature::{FeatureLevel, WorldgenContext};
use mc_worldgen::RandomState;

const MIN_Y: i32 = -64;
const HEIGHT: i32 = 384;
const SURFACE: i32 = 64;

/// A flat world: `fill` up to `SURFACE - 1`, `top` at `SURFACE`, air above.
struct FlatChunks {
    chunks: HashMap<(i32, i32), FeatureChunk>,
}

impl FlatChunks {
    fn new(radius: i32, fill: &str, top: &str) -> Self {
        let (fill, top) = (block(fill), block(top));
        let mut chunks = HashMap::new();
        for cz in -radius..=radius {
            for cx in -radius..=radius {
                let mut sections = ProtoChunkSections::new(MIN_Y, HEIGHT, cx, cz);
                for x in 0..16 {
                    for z in 0..16 {
                        for y in MIN_Y..SURFACE {
                            sections.set_surface_block(x, y, z, fill);
                        }
                        sections.set_surface_block(x, SURFACE, z, top);
                    }
                }
                chunks.insert((cx, cz), FeatureChunk::new(sections));
            }
        }
        Self { chunks }
    }

    /// Every stored block entity across the region, with the block under it.
    fn block_entities(&self) -> Vec<(BlockPos, BlockState, Compound)> {
        let mut out = Vec::new();
        for chunk in self.chunks.values() {
            for (pos, tag) in &chunk.block_entities {
                let state = chunk.sections.get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize);
                out.push((*pos, state, tag.clone()));
            }
        }
        out
    }

    fn state(&self, pos: BlockPos) -> BlockState {
        self.chunks[&(pos.x >> 4, pos.z >> 4)]
            .sections
            .get((pos.x & 15) as usize, pos.y, (pos.z & 15) as usize)
    }

    fn positions_of_in_y(&self, name: &str, y_min: i32, y_max_excl: i32) -> Vec<BlockPos> {
        let mut out = Vec::new();
        for (&(cx, cz), chunk) in &self.chunks {
            for y in y_min..y_max_excl {
                for x in 0..16usize {
                    for z in 0..16usize {
                        if block_name(chunk.sections.get(x, y, z)) == name {
                            out.push(BlockPos::new(cx * 16 + x as i32, y, cz * 16 + z as i32));
                        }
                    }
                }
            }
        }
        out
    }
}

impl RegionChunks for FlatChunks {
    fn has_chunk(&self, chunk_x: i32, chunk_z: i32) -> bool {
        self.chunks.contains_key(&(chunk_x, chunk_z))
    }

    fn chunk(&self, chunk_x: i32, chunk_z: i32) -> &FeatureChunk {
        self.chunks.get(&(chunk_x, chunk_z)).expect("chunk present")
    }

    fn chunk_mut(&mut self, chunk_x: i32, chunk_z: i32) -> &mut FeatureChunk {
        self.chunks.get_mut(&(chunk_x, chunk_z)).expect("chunk present")
    }
}

fn fixture_sampler() -> &'static Sampler {
    static SAMPLER: LazyLock<Sampler> = LazyLock::new(|| {
        let rs = RandomState::create("minecraft:overworld", 20260930);
        Sampler::from_router(rs.router())
    });
    &SAMPLER
}

fn gen_context() -> WorldgenContext {
    WorldgenContext {
        min_y: MIN_Y,
        gen_depth: HEIGHT,
        sea_level: 63,
        seed: 20260930,
        use_legacy_random: false,
        climates: std::sync::Arc::from(mc_worldgen::biome_source::biome_climates()),
    }
}

/// Run `feature` once at `origin` on `chunks` (region centred on chunk 0,0).
fn place(chunks: &mut FlatChunks, feature: &ConfiguredFeature, seed: i64, origin: BlockPos) -> bool {
    let worldgen = gen_context();
    let registry = registry::registry();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let mut level = FeatureRegion::new(chunks, (0, 0), worldgen.clone(), &biome_source, fixture_sampler());
    let mut random = RandomSource::create(seed);
    feature.place_configured(&mut level, &worldgen, registry, &mut random, origin)
}

fn block_pos_as_long(p: BlockPos) -> i64 {
    ((p.x as i64 & 0x3FF_FFFF) << 38) | ((p.z as i64 & 0x3FF_FFFF) << 12) | (p.y as i64 & 0xFFF)
}

/// A sculk shrieker written by `FeatureRegion::set_block` gets its
/// `{id, x, y, z}` compound in the same write (`WorldGenRegion.setBlock`'s
/// `hasBlockEntity` arm), which is what the live chunk scans on load.
#[test]
fn a_placed_shrieker_gets_its_block_entity() {
    let mut chunks = FlatChunks::new(1, "minecraft:deepslate", "minecraft:deepslate");
    let worldgen = gen_context();
    let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
    let pos = BlockPos::new(5, SURFACE + 1, 6);
    {
        let mut level = FeatureRegion::new(&mut chunks, (0, 0), worldgen, &biome_source, fixture_sampler());
        let shrieker = mc_worldgen::feature::blocks::set_prop(block("minecraft:sculk_shrieker"), "can_summon", "true");
        assert!(level.set_block(pos, shrieker, 3));
    }
    let be = chunks.chunks[&(0, 0)].block_entity(pos).expect("shrieker block entity").clone();
    assert_eq!(be.get_str("id"), Some("minecraft:sculk_shrieker"));
    assert_eq!((be.get_int("x"), be.get_int("y"), be.get_int("z")), (Some(5), Some(SURFACE + 1), Some(6)));
}

/// `minecraft:sculk_patch_ancient_city`: the 1\u20133 `can_summon=true` shriekers and the catalyst it places all carry
/// block entities (warden warnings need the shrieker's listener).
#[test]
fn ancient_city_sculk_patch_shriekers_carry_block_entities() {
    let registry = registry::registry();
    let feature = registry
        .configured_by_id("minecraft:sculk_patch_ancient_city")
        .expect("sculk_patch_ancient_city configured feature");
    let origin = BlockPos::new(8, SURFACE + 1, 8);
    let mut shriekers_seen = 0;
    for seed in 0..8 {
        let mut chunks = FlatChunks::new(1, "minecraft:deepslate", "minecraft:deepslate");
        place(&mut chunks, feature, seed, origin);
        let bes: HashMap<BlockPos, Compound> =
            chunks.block_entities().into_iter().map(|(p, _, t)| (p, t)).collect();
        for name in ["minecraft:sculk_shrieker", "minecraft:sculk_catalyst", "minecraft:sculk_sensor"] {
            for pos in chunks.positions_of_in_y(name, SURFACE - 8, SURFACE + 12) {
                let be = bes.get(&pos).unwrap_or_else(|| panic!("seed {seed}: {name} at {pos:?} has no block entity"));
                assert_eq!(be.get_str("id"), Some(name), "seed {seed}: {pos:?}");
                if name == "minecraft:sculk_shrieker" {
                    shriekers_seen += 1;
                    assert_eq!(
                        chunks.state(pos).property("can_summon"),
                        Some("true"),
                        "seed {seed}: natural ancient-city shrieker can summon"
                    );
                }
            }
        }
    }
    assert!(shriekers_seen > 0, "no seed placed a shrieker");
}

/// Natural `sculk_patch` growth rounds (`sculk_block_random_growth_state` in
/// `feature/patch.rs`) set `can_summon=true` and materialise a
/// `minecraft:sculk_shrieker` block entity on every placed shrieker.
#[test]
fn natural_sculk_patch_growth_shriekers_carry_block_entities() {
    let feature = ConfiguredFeature::parse(&serde_json::json!({
        "type": "minecraft:sculk_patch",
        "charge_count": 10,
        "amount_per_charge": 32,
        "spread_attempts": 64,
        "growth_rounds": 1,
        "spread_rounds": 1
    }));
    let origin = BlockPos::new(8, SURFACE + 1, 8);
    let mut shriekers_seen = 0;
    for seed in 0..8 {
        let mut chunks = FlatChunks::new(1, "minecraft:deepslate", "minecraft:deepslate");
        assert!(place(&mut chunks, &feature, seed, origin));
        let bes: HashMap<BlockPos, Compound> =
            chunks.block_entities().into_iter().map(|(p, _, t)| (p, t)).collect();
        for pos in chunks.positions_of_in_y("minecraft:sculk_shrieker", SURFACE - 8, SURFACE + 12) {
            shriekers_seen += 1;
            assert_eq!(chunks.state(pos).property("can_summon"), Some("true"));
            let be = bes.get(&pos).unwrap_or_else(|| panic!("seed {seed}: shrieker at {pos:?} missing BE"));
            assert_eq!(be.get_str("id"), Some("minecraft:sculk_shrieker"));
        }
        if shriekers_seen > 0 {
            break;
        }
    }
    assert!(shriekers_seen > 0, "growth_rounds placed at least one shrieker");
}

/// `DesertWellFeature.placeSusSand`: `setLootTable(DESERT_WELL_ARCHAEOLOGY, pos.asLong())`.
#[test]
fn desert_well_suspicious_sand_has_its_loot_table() {
    let mut chunks = FlatChunks::new(1, "minecraft:sandstone", "minecraft:sand");
    assert!(place(&mut chunks, &ConfiguredFeature::DesertWell, 3, BlockPos::new(8, SURFACE + 1, 8)), "well placed");
    let sus: Vec<_> = chunks
        .block_entities()
        .into_iter()
        .filter(|(_, s, _)| block_name(*s) == "minecraft:suspicious_sand")
        .collect();
    assert!(!sus.is_empty(), "the well has suspicious sand block entities");
    for (pos, _, tag) in sus {
        assert_eq!(tag.get_str("id"), Some("minecraft:brushable_block"));
        assert_eq!(tag.get_str("LootTable"), Some("minecraft:archaeology/desert_well"));
        assert_eq!(tag.get_long("LootTableSeed"), Some(block_pos_as_long(pos)), "{pos:?}");
    }
}

/// `BonusChestFeature`: the chest's `setBlockEntityLootTable(SPAWN_BONUS_CHEST)` with its drawn seed.
#[test]
fn bonus_chest_has_its_loot_table_and_seed() {
    let mut chunks = FlatChunks::new(1, "minecraft:stone", "minecraft:grass_block");
    assert!(place(&mut chunks, &ConfiguredFeature::BonusChest, 9, BlockPos::new(8, SURFACE + 1, 8)), "chest placed");
    let chests: Vec<_> = chunks
        .block_entities()
        .into_iter()
        .filter(|(_, s, _)| block_name(*s) == "minecraft:chest")
        .collect();
    assert_eq!(chests.len(), 1, "one bonus chest");
    let (_, _, tag) = &chests[0];
    assert_eq!(tag.get_str("LootTable"), Some("minecraft:chests/spawn_bonus_chest"));
    assert!(tag.get_long("LootTableSeed").is_some(), "seed stored");

    // Same seed, same chest seed (the `nextLong` is the feature's own draw).
    let mut again = FlatChunks::new(1, "minecraft:stone", "minecraft:grass_block");
    place(&mut again, &ConfiguredFeature::BonusChest, 9, BlockPos::new(8, SURFACE + 1, 8));
    let seed_again = again
        .block_entities()
        .into_iter()
        .find(|(_, s, _)| block_name(*s) == "minecraft:chest")
        .and_then(|(_, _, t)| t.get_long("LootTableSeed"));
    assert_eq!(seed_again, tag.get_long("LootTableSeed"));
}

/// `EndGatewayFeature`: `setExitPosition(exit, exact)` lands on the gateway compound as `exit_portal` +
/// `ExactTeleport`; no exit configured leaves the bare compound.
#[test]
fn end_gateway_feature_writes_its_exit() {
    let exact = ConfiguredFeature::parse(&serde_json::json!({
        "type": "minecraft:end_gateway",
        "config": {"exit": [100, 50, 200], "exact": true}
    }));
    let origin = BlockPos::new(8, 80, 8);
    let mut chunks = FlatChunks::new(1, "minecraft:end_stone", "minecraft:end_stone");
    assert!(place(&mut chunks, &exact, 1, origin));
    let be = chunks.chunks[&(0, 0)].block_entity(origin).expect("gateway block entity").clone();
    assert_eq!(be.get_str("id"), Some("minecraft:end_gateway"));
    assert_eq!(be.get_int_array("exit_portal"), Some([100, 50, 200].as_slice()));
    assert_eq!(be.get("ExactTeleport").and_then(|t| t.as_f64()), Some(1.0));

    let inexact = ConfiguredFeature::parse(&serde_json::json!({
        "type": "minecraft:end_gateway",
        "config": {"exit": [1, 2, 3], "exact": false}
    }));
    let mut chunks = FlatChunks::new(1, "minecraft:end_stone", "minecraft:end_stone");
    place(&mut chunks, &inexact, 1, origin);
    let be = chunks.chunks[&(0, 0)].block_entity(origin).expect("gateway block entity").clone();
    assert_eq!(be.get_int_array("exit_portal"), Some([1, 2, 3].as_slice()));
    assert!(be.get("ExactTeleport").is_none());

    let none = ConfiguredFeature::parse(&serde_json::json!({
        "type": "minecraft:end_gateway",
        "config": {"exact": false}
    }));
    let mut chunks = FlatChunks::new(1, "minecraft:end_stone", "minecraft:end_stone");
    place(&mut chunks, &none, 1, origin);
    let be = chunks.chunks[&(0, 0)].block_entity(origin).expect("gateway block entity").clone();
    assert!(be.get("exit_portal").is_none());
}

/// `StructureTemplate.placeInWorld` through the feature-level adapter (`/place template`, fossils): the
/// template's whole BE compound merges into the cell's block entity, keeping the cell's own `id/x/y/z`.
#[test]
fn template_block_entity_data_merges_through_the_feature_adapter() {
    let mut palette_entry = Compound::new();
    palette_entry.put_str("Name", "minecraft:chest");
    let mut nbt = Compound::new();
    nbt.put_str("id", "minecraft:chest");
    nbt.put_str("LootTable", "minecraft:chests/simple_dungeon");
    nbt.put_int("marker", 7);
    let mut entry = Compound::new();
    entry.insert("pos", Tag::List(List(vec![Tag::Int(0), Tag::Int(0), Tag::Int(0)])));
    entry.put_int("state", 0);
    entry.insert("nbt", Tag::Compound(nbt));
    let mut root = Compound::new();
    root.insert("size", Tag::List(List(vec![Tag::Int(1), Tag::Int(1), Tag::Int(1)])));
    root.insert("palette", Tag::List(List(vec![Tag::Compound(palette_entry)])));
    root.insert("blocks", Tag::List(List(vec![Tag::Compound(entry)])));
    root.insert("entities", Tag::List(List(Vec::new())));
    let template =
        mc_worldgen::structure::template::StructureTemplate::load_nbt("test:chest", &root).expect("template loads");

    let mut chunks = FlatChunks::new(1, "minecraft:stone", "minecraft:stone");
    let pos = BlockPos::new(3, SURFACE + 1, 4);
    {
        let worldgen = gen_context();
        let biome_source = mc_worldgen::BiomeSource::from_preset("overworld");
        let mut level = FeatureRegion::new(&mut chunks, (0, 0), worldgen, &biome_source, fixture_sampler());
        let mut settings = mc_worldgen::structure::template::StructurePlaceSettings::default();
        let mut random = RandomSource::create(5);
        assert!(mc_worldgen::feature::fossil::place_template_in_level(
            &template,
            &mut level,
            pos,
            &mut settings,
            &mut random,
            2,
        ));
    }
    assert_eq!(block_name(chunks.state(pos)), "minecraft:chest");
    let be = chunks.chunks[&(0, 0)].block_entity(pos).expect("chest block entity").clone();
    assert_eq!(be.get_str("id"), Some("minecraft:chest"));
    assert_eq!((be.get_int("x"), be.get_int("y"), be.get_int("z")), (Some(3), Some(SURFACE + 1), Some(4)));
    assert_eq!(be.get_str("LootTable"), Some("minecraft:chests/simple_dungeon"));
    assert!(be.get_long("LootTableSeed").is_some(), "RandomizableContainer seed drawn");
    assert_eq!(be.get_int("marker"), Some(7), "the template's full BE data merged");
}
