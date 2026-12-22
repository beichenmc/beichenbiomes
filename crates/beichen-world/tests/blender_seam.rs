//! Oracle for `Blender` (26.3) on real old chunks: the pregen12 world (DataVersion 4790) is the old side
//! of a seam, and the 26.3 server, running the trace build (tools/worldgen-probe/trace/build-blending.sh),
//! generated the new chunks at z 14..17. The trace dumped, for three of them, the NoiseChunk blend
//! buffer (`OUT`, `ALPHA`, `OFFSET`) and the `blendDensity` samples taken while that NoiseChunk lived
//! (`BD`). The fixture is blender-seam-26_3.json (tools/worldgen-probe/blending/extract_blender_fixture.py).
//!
//! The port rebuilds each chunk's Blender from the same old chunks (the sides the server calculated, and
//! the NBT heights of the others), then must reproduce every buffered alpha and offset and every blended
//! density bit for bit.
//!
//! Run: `cargo test -p beichen-world --test blender_seam -- --ignored`
//! (needs run/worlds/pregen12-20260930).

use std::collections::HashMap;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::{Chunk, ChunkStore};
use mc_worldgen::blender::Blender;
use mc_worldgen::blending::{BlendingData, OldChunk, Side};
use serde_json::Value;

/// The port's view of an old chunk, as in `blending_seam.rs`: blocks, biomes (a missing section reads as
/// PLAINS), and no primed WORLD_SURFACE_WG (a chunk read from disk carries only the final heightmaps).
struct OldView<'a>(&'a Chunk);

impl OldChunk for OldView<'_> {
    fn block_state(&self, x: i32, y: i32, z: i32) -> BlockState {
        self.0.get_block(BlockPos::new(x, y, z))
    }

    fn primed_world_surface(&self, _x: i32, _z: i32) -> Option<i32> {
        None
    }

    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        let section_y = quart_y.div_euclid(4);
        let index = (section_y - self.0.range.min_section()) as usize;
        match self.0.sections.get(index).and_then(|s| s.as_ref()) {
            Some(section) => section.biomes.get(
                ((quart_x & 3) * 4) as usize,
                ((quart_y & 3) * 4) as usize,
                ((quart_z & 3) * 4) as usize,
            ),
            None => mc_world::biome_plains(),
        }
    }
}

fn side(name: &str) -> Side {
    match name {
        "NORTH" => Side::North,
        "SOUTH" => Side::South,
        "EAST" => Side::East,
        "WEST" => Side::West,
        "NORTH_EAST" => Side::NorthEast,
        "NORTH_WEST" => Side::NorthWest,
        "SOUTH_EAST" => Side::SouthEast,
        "SOUTH_WEST" => Side::SouthWest,
        other => panic!("unknown side {other}"),
    }
}

/// A raw float bit pattern from the trace (signed decimal), as `f32`.
fn bits_f32(v: &Value) -> f32 {
    f32::from_bits(v.as_i64().expect("bits") as i32 as u32)
}

#[test]
#[ignore = "needs run/worlds/pregen12-20260930 (DataVersion 4790 region files)"]
fn blender_matches_the_26_3_seam_buffers_and_density_samples() {
    let world = concat!(env!("CARGO_MANIFEST_DIR"), "/../../run/worlds/pregen12-20260930");
    let mut store = ChunkStore::open(world, HeightRange::OVERWORLD).expect("open pregen12 regions");
    let fixture: Value = serde_json::from_str(include_str!("fixtures/blender-seam-26_3.json")).expect("fixture");

    // The old chunks the server calculated, with the sides it calculated them for.
    let mut calculated: HashMap<(i32, i32), BlendingData> = HashMap::new();
    for entry in fixture["calculated"].as_array().expect("calculated") {
        let c = entry["chunk"].as_array().unwrap();
        let (x, z) = (c[0].as_i64().unwrap() as i32, c[1].as_i64().unwrap() as i32);
        let chunk = store.load(ChunkPos::new(x, z)).expect("read").expect("old chunk present");
        let packed = chunk.blending.as_ref().expect("blending data in NBT");
        let sides: Vec<Side> = entry["sides"].as_array().unwrap().iter().map(|s| side(s.as_str().unwrap())).collect();
        let mut data = BlendingData::from_packed(packed.min_section, packed.max_section, packed.heights.as_deref());
        data.calculate(&OldView(&chunk), &sides);
        calculated.insert((x, z), data);
    }

    // `getOrUpdateBlendingData`: a chunk with blending data contributes; the calculated ones carry their
    // columns, the others their NBT heights.
    let mut data_at = |cx: i32, cz: i32| -> Option<BlendingData> {
        if let Some(data) = calculated.get(&(cx, cz)) {
            return Some(data.clone());
        }
        let chunk = store.load(ChunkPos::new(cx, cz)).ok().flatten()?;
        let packed = chunk.blending.as_ref()?;
        Some(BlendingData::from_packed(packed.min_section, packed.max_section, packed.heights.as_deref()))
    };

    let mut checked_cells = 0usize;
    let mut checked_density = 0usize;
    for target in fixture["targets"].as_array().expect("targets") {
        let v: Vec<i64> = target["volume"].as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect();
        let (min_x, min_z, max_x, max_z) = (v[0] as i32, v[1] as i32, v[2] as i32, v[3] as i32);
        let center = (min_x >> 4, min_z >> 4);
        let blender = Blender::of(center.0, center.1, true, &mut data_at);
        let out = blender.blend_offset_and_factor_volume(min_x, max_x, min_z, max_z);

        let count_x = target["countX"].as_i64().unwrap() as i32;
        let count_z = target["countZ"].as_i64().unwrap() as i32;
        let min_cell_x = target["minCellX"].as_i64().unwrap() as i32;
        let min_cell_z = target["minCellZ"].as_i64().unwrap() as i32;
        assert_eq!(out.cell_counts(), (count_x, count_z), "buffer size at chunk {center:?}");
        assert_eq!(out.min_cells(), (min_cell_x, min_cell_z), "buffer origin at chunk {center:?}");
        let alphas = target["alphas"].as_array().unwrap();
        let offsets = target["offsets"].as_array().unwrap();
        for (i, (a, o)) in alphas.iter().zip(offsets).enumerate() {
            let (want_a, want_o) = (bits_f32(a), bits_f32(o));
            let (got_a, got_o) = (out.alphas()[i], out.offsets()[i]);
            assert_eq!(got_a.to_bits(), want_a.to_bits(), "alpha {i} at chunk {center:?}: {got_a} vs {want_a}");
            assert_eq!(got_o.to_bits(), want_o.to_bits(), "offset {i} at chunk {center:?}: {got_o} vs {want_o}");
            checked_cells += 1;
        }

        for sample in target["density"].as_array().unwrap() {
            let s: Vec<i64> = sample.as_array().unwrap().iter().map(|x| x.as_i64().unwrap()).collect();
            let input = f32::from_bits(s[3] as i32 as u32);
            let want = f32::from_bits(s[4] as i32 as u32);
            let got = blender.blend_density(s[0] as i32, s[1] as i32, s[2] as i32, input);
            assert_eq!(got.to_bits(), want.to_bits(), "blendDensity at {:?}: {got} vs {want}", (s[0], s[1], s[2]));
            checked_density += 1;
        }
    }
    println!("checked {checked_cells} buffered cells and {checked_density} blended densities");
    assert!(checked_cells > 0 && checked_density > 0);
}
