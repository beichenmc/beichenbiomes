//! Oracle for `BlendingData.calculateData` (26.3) on real old chunks: the pregen12 world (DataVersion
//! 4790) is the old side of a seam; the 26.3 server, running the trace build of `BlendingData`
//! (tools/worldgen-probe/trace/build-blending.sh), generated the chunks at z 14..17 and dumped the
//! columns it calculated for the old chunks at z 13 (fixture: blending-seam-26_3.json, extracted with
//! tools/worldgen-probe/blending/extract_seam_fixture.py).
//!
//! The port reads the same chunks from the region files and calculates the same sides. Heights,
//! densities and biome names must match the server's values bit for bit.
//!
//! Run: `cargo test -p beichen-world --test blending_seam -- --ignored`
//! (needs run/worlds/pregen12-20260930).

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::HeightRange;
use mc_world::{Chunk, ChunkStore};
use mc_worldgen::blending::{column_x, column_z, BlendingData, OldChunk, Side};
use serde_json::Value;

/// The port's view of a loaded old chunk: blocks, biomes (a section missing from the NBT reads as
/// PLAINS, the vanilla default), and no primed WORLD_SURFACE_WG (a chunk read from disk carries only the
/// final heightmaps, so vanilla's `hasPrimedHeightmap` is false).
struct OldView<'a>(&'a Chunk);

impl OldChunk for OldView<'_> {
    fn block_state(&self, x: i32, y: i32, z: i32) -> BlockState {
        self.0.get_block(BlockPos::new(x, y, z))
    }

    fn primed_world_surface(&self, _x: i32, _z: i32) -> Option<i32> {
        None
    }

    fn noise_biome(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        // `ChunkAccess.getNoiseBiome`: quart y -> section y is floor(quartY / 4).
        let section_y = quart_y.div_euclid(4);
        let index = (section_y - self.0.range.min_section()) as usize;
        match self.0.sections.get(index).and_then(|s| s.as_ref()) {
            Some(section) => section.biomes.get(
                ((quart_x & 3) * 4) as usize,
                ((quart_y & 3) * 4) as usize,
                ((quart_z & 3) * 4) as usize,
            ),
            // A section absent from the NBT is built with the default biome (`SerializableChunkData.parse`
            // creates it from `containerFactory`, whose default biome is PLAINS).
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

#[test]
#[ignore = "needs run/worlds/pregen12-20260930 (DataVersion 4790 region files)"]
fn calculate_matches_the_26_3_seam_columns() {
    let world = concat!(env!("CARGO_MANIFEST_DIR"), "/../../run/worlds/pregen12-20260930");
    let mut store = ChunkStore::open(world, HeightRange::OVERWORLD).expect("open pregen12 regions");
    let fixture: Value = serde_json::from_str(include_str!("fixtures/blending-seam-26_3.json")).expect("fixture");
    let mut checked = 0usize;
    for entry in fixture["chunks"].as_array().expect("chunks") {
        let chunk_pos = entry["chunk"].as_array().expect("chunk pos");
        let pos = ChunkPos::new(chunk_pos[0].as_i64().unwrap() as i32, chunk_pos[1].as_i64().unwrap() as i32);
        let chunk = store.load(pos).expect("read").unwrap_or_else(|| panic!("old chunk {pos:?} present"));
        let sides: Vec<Side> = entry["sides"].as_array().unwrap().iter().map(|s| side(s.as_str().unwrap())).collect();
        let min = entry["minSection"].as_i64().unwrap() as i32;
        let max = entry["maxSection"].as_i64().unwrap() as i32;
        let mut data = BlendingData::from_packed(min, max, None);
        data.calculate(&OldView(&chunk), &sides);

        for col in entry["columns"].as_array().unwrap() {
            let index = col["index"].as_u64().unwrap() as usize;
            // The column's cell coordinates map back to its index (`getHeight`'s inside/outside rule).
            let (cx, cz) = (column_x(index), column_z(index));
            let want_height = f32::from_bits(col["height"].as_i64().unwrap() as u32);
            let got_height = data.get_height(cx, cz);
            assert_eq!(got_height.to_bits(), want_height.to_bits(), "{pos:?} column {index}: height {got_height} != {want_height}");

            let want_densities: Vec<u32> = col["densities"].as_array().unwrap().iter().map(|b| b.as_i64().unwrap() as u32).collect();
            let got_densities = data.column_densities(index).expect("column calculated");
            assert_eq!(got_densities.len(), want_densities.len(), "{pos:?} column {index}: density count");
            for (j, (g, w)) in got_densities.iter().zip(&want_densities).enumerate() {
                assert_eq!(g.to_bits(), *w, "{pos:?} column {index} cell {j}: density {g} != {}", f32::from_bits(*w));
            }

            let want_biomes: Vec<&str> = col["biomes"].as_array().unwrap().iter().map(|b| b.as_str().unwrap()).collect();
            let got_biomes = data.column_biomes(index).expect("column calculated");
            assert_eq!(got_biomes.len(), want_biomes.len(), "{pos:?} column {index}: biome count");
            for (q, (g, w)) in got_biomes.iter().zip(&want_biomes).enumerate() {
                let name = mc_worldgen::biome_source::biome_name(*g);
                assert_eq!(name, *w, "{pos:?} column {index} quart {q}: biome {name} != {w}");
            }
            checked += 1;
        }
    }
    assert!(checked > 0, "the fixture has columns");
    println!("checked {checked} columns of {} old chunks", fixture["chunks"].as_array().unwrap().len());
}
