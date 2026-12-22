//! A datapack that carries no `worldgen/noise` document must still expose the
//! vanilla noise layer. `RegistrySet::load` used to merge the vanilla base only
//! for layers a pack touched, so a structure-only overlay had no noise table and
//! the density compiler panicked with `unknown noise minecraft:aquifer_barrier`.

use mc_data::registry_set::RegistrySet;

#[test]
fn untouched_layers_keep_their_vanilla_base() {
    let dir = std::env::temp_dir().join(format!("mc-data-pack-base-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let doc_dir = dir.join("data/minecraft/worldgen/structure_set");
    std::fs::create_dir_all(&doc_dir).expect("create pack dir");
    std::fs::write(
        doc_dir.join("only.json"),
        r#"{"structures":[],"placement":{"type":"minecraft:random_spread","spacing":34,"separation":8,"salt":1}}"#,
    )
    .expect("write structure_set");

    let base = |layer: &str| -> Vec<(String, String)> {
        if layer == "worldgen/noise" {
            vec![("minecraft:aquifer_barrier".to_string(), "{}".to_string())]
        } else {
            Vec::new()
        }
    };
    let set = RegistrySet::load(std::slice::from_ref(&dir), base).expect("load pack");
    assert!(
        set.layer_ids("worldgen/noise")
            .iter()
            .any(|id| id == "minecraft:aquifer_barrier"),
        "the vanilla noise base must survive a pack that does not touch worldgen/noise"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
