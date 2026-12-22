//! Smoke checks for W3 NoiseChunk fill. Bit-exact vs vanilla is
//! `cargo xtask worldgen-diff --stage noise`.

use mc_worldgen::{fill_from_noise, BiomeSource, RandomState};

#[test]
fn fill_overworld_chunk_00_does_not_panic() {
    let rs = RandomState::create("minecraft:overworld", 20260930);
    let proto = fill_from_noise(&rs, 0, 0, &BiomeSource::from_preset("minecraft:overworld"), -64, 384);
    assert_eq!(proto.min_y, -64);
    assert_eq!(proto.height, 384);
    assert_eq!(proto.section_count(), 24);
    let mut any_solid = false;
    for y in -64..320 {
        for z in 0..16 {
            for x in 0..16 {
                if !proto.get(x, y, z).is_air() {
                    any_solid = true;
                    break;
                }
            }
        }
    }
    assert!(any_solid, "chunk 0,0 seed 20260930 produced only air");
}
