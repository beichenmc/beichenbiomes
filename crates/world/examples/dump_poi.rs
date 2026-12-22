//! Throwaway investigation tool: dump the NBT of a POI region file.
//! Usage: cargo run -p mc-world --example dump_poi -- <file.mca> [maxChunks]
use std::path::PathBuf;

use mc_data::math::ChunkPos;
use mc_world::RegionFile;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = PathBuf::from(&args[1]);
    let max: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(2);
    let stem = path.file_stem().unwrap().to_str().unwrap().to_string();
    let mut it = stem.split('.');
    let _ = it.next();
    let rx: i32 = it.next().unwrap().parse().unwrap();
    let rz: i32 = it.next().unwrap().parse().unwrap();
    let dir = path.parent().unwrap().to_path_buf();
    let mut rf = RegionFile::open(&path, &dir, false).unwrap();
    let mut scratch = mc_world::ReadScratch::new();
    let mut count = 0;
    for dx in 0..32 {
        for dz in 0..32 {
            let pos = ChunkPos::new(rx * 32 + dx, rz * 32 + dz);
            match rf.read_chunk(pos, &mut scratch) {
                Ok(Some(bytes)) => {
                    match mc_nbt::read_named(bytes) {
                        Ok((name, tag)) => {
                            println!("chunk {} root name={name:?}", pos.x);
                            println!("{}", mc_nbt::Tag::Compound(tag).to_snbt());
                            println!("----");
                            count += 1;
                            if count >= max {
                                return;
                            }
                        }
                        Err(e) => println!("chunk {} parse error {e:?}", pos.x),
                    }
                }
                Ok(None) => {}
                Err(e) => println!("chunk {} read error {e:?}", pos.x),
            }
        }
    }
    println!("total {count}");
}
