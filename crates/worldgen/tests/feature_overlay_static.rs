//! A datapack feature overlay must load every valid entry without skipping:
//! a skipped entry falls back to the vanilla registry, which would leave
//! overridden features active (e.g. a spring feature using 26.3 `{id, properties}`
//! state syntax).

use mc_worldgen::worldgen_data::WorldgenData;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn synthetic_feature_overlay_loads_every_entry() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pack = std::env::temp_dir().join(format!(
        "beichen-feature-overlay-static-{}-{uniq}",
        std::process::id()
    ));
    let feat_dir = pack.join("data/minecraft/worldgen/configured_feature");
    fs::create_dir_all(&feat_dir).expect("create temp overlay dir");
    fs::write(
        pack.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"synthetic feature overlay test"}}"#,
    )
    .expect("write pack.mcmeta");
    fs::write(
        feat_dir.join("spring_lava_overworld.json"),
        r#"{"type":"minecraft:no_op","config":{}}"#,
    )
    .expect("write no_op override");
    fs::write(
        feat_dir.join("beichen_test_spring.json"),
        r#"{
            "type": "minecraft:spring_feature",
            "config": {
                "state": {"id": "minecraft:lava", "properties": {"falling": "false"}},
                "requires_block_below": true,
                "rock_count": 4,
                "hole_count": 1,
                "valid_blocks": ["minecraft:stone"]
            }
        }"#,
    )
    .expect("write spring override");

    let result = WorldgenData::load(&[pack.clone()]);
    let _ = fs::remove_dir_all(&pack);

    let data = result.expect("overlay loads");
    let skipped = data.feature_registry().skipped();
    assert!(skipped.is_empty(), "skipped overlay entries: {skipped:#?}");
}

#[test]
fn pack_only_biome_unique_placed_feature_is_scheduled_in_step_data() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pack = std::env::temp_dir().join(format!(
        "beichen-pack-biome-deco-{}-{uniq}",
        std::process::id()
    ));
    let cf_dir = pack.join("data/packtest/worldgen/feature");
    let pf_dir = pack.join("data/packtest/worldgen/placed_feature");
    let biome_dir = pack.join("data/packtest/worldgen/biome");
    let param_dir = pack.join("data/minecraft/worldgen/multi_noise_biome_source_parameter_list");
    for d in [&cf_dir, &pf_dir, &biome_dir, &param_dir] {
        fs::create_dir_all(d).expect("mkdir");
    }
    fs::write(
        pack.join("pack.mcmeta"),
        r#"{"pack":{"min_format":1,"max_format":200,"description":"pack biome deco test"}}"#,
    )
    .expect("pack.mcmeta");
    fs::write(
        cf_dir.join("unique_noop.json"),
        r#"{"type":"minecraft:no_op","config":{}}"#,
    )
    .expect("configured feature");
    fs::write(
        pf_dir.join("unique_placed.json"),
        r#"{"feature":"packtest:unique_noop","placement":[]}"#,
    )
    .expect("placed feature");
    fs::write(
        biome_dir.join("crystal_hollow.json"),
        r##"{
            "has_precipitation": true,
            "temperature": 0.5,
            "downfall": 0.5,
            "effects": {"water_color": "#3f76e4"},
            "carvers": [],
            "features": [[], [], [], [], [], [], [], [], [], ["packtest:unique_placed"]],
            "spawners": {},
            "spawn_costs": {}
        }"##,
    )
    .expect("pack biome");
    fs::write(
        param_dir.join("overworld.json"),
        r#"{
            "preset": "minecraft:overworld",
            "biomes": [
                {
                    "biome": "packtest:crystal_hollow",
                    "parameters": {
                        "temperature": 0.0,
                        "humidity": 0.0,
                        "continentalness": 0.0,
                        "erosion": 0.0,
                        "weirdness": 0.0,
                        "depth": 0.0,
                        "offset": 0.0
                    }
                }
            ]
        }"#,
    )
    .expect("overworld parameter list");

    let data = WorldgenData::load(&[pack.clone()]).expect("overlay loads");
    let _ = fs::remove_dir_all(&pack);

    let biome_id = data
        .biome_id_checked("packtest:crystal_hollow")
        .expect("pack biome id registered");
    let reg = data.feature_registry();
    let steps = reg.step_features("overworld");
    let step9 = &steps[9];
    let has_unique = step9
        .features
        .iter()
        .any(|&idx| reg.placed_id(idx) == "packtest:unique_placed");
    assert!(
        has_unique,
        "pack-only placed feature must appear in overworld step 9 features"
    );
    assert!(
        step9
            .biome_positions
            .get(biome_id as usize)
            .is_some_and(|v| !v.is_empty()),
        "pack-only biome must have non-empty step 9 biome_positions"
    );
}
