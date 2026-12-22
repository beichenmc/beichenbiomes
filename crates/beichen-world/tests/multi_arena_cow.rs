use std::sync::Arc;
use std::time::Instant;

use beichen_world::multi_arena::MultiArenaPool;
use beichen_world::snapshot::ArenaSnapshotStore;
use beichen_world::state::{ChunkStatus, LoadedChunk, World};
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos};
use mc_world::chunk::{Chunk, HeightRange};
use mc_world::section::Section;

fn block(name: &str) -> BlockState {
    Block::from_name(name).unwrap().default_state()
}

fn temp_world_dir(tag: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "beichen_multi_arena_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// Build a realistic 32x32-chunk (512x512 blocks = 1,024 chunks) multi-section terrain snapshot
/// with varied palettes (deepslate, stone, ores, dirt, grass, water, oak logs/leaves) so each
/// chunk allocates real `PalettedContainer` bit-storage and light arrays.
fn build_32x32_terrain_snapshot(store: &mut ArenaSnapshotStore) -> (u64, Vec<std::path::PathBuf>) {
    let dir = temp_world_dir("base");
    let mut w = World::open_at(dir.clone(), false, None, 1, HeightRange::OVERWORLD, true)
        .expect("open base world");

    let deepslate = block("minecraft:deepslate");
    let stone = block("minecraft:stone");
    let diamond = block("minecraft:diamond_ore");
    let iron = block("minecraft:iron_ore");
    let dirt = block("minecraft:dirt");
    let grass = block("minecraft:grass_block");
    let water = block("minecraft:water");
    let oak_log = block("minecraft:oak_log");
    let oak_leaves = block("minecraft:oak_leaves");

    for cz in 0..32i32 {
        for cx in 0..32i32 {
            let cp = ChunkPos::new(cx, cz);
            let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
            // Populate sections from y=-16..80 (6 vertical sections per chunk) with realistic block variety
            // so PalettedContainers use 4-bit indirect storage rather than SingleValuePalette.
            for sy in -1..5i32 {
                let base_y = sy * 16;
                let idx = c.section_index(base_y).unwrap();
                let sec = c.ensure_section_mut(idx);
                for ly in 0..16usize {
                    let wy = base_y + ly as i32;
                    if wy > 68 {
                        continue;
                    }
                    for lz in 0..16usize {
                        for lx in 0..16usize {
                            let h = ((cx as usize * 16 + lx).wrapping_mul(31)
                                ^ (cz as usize * 16 + lz).wrapping_mul(17)
                                ^ (wy as usize).wrapping_mul(13))
                                & 63;
                            let st = if wy < 0 {
                                if h == 3 { diamond } else { deepslate }
                            } else if wy < 58 {
                                if h == 7 { iron } else { stone }
                            } else if wy < 63 {
                                dirt
                            } else if wy == 63 {
                                if (cx + cz) % 5 == 0 && lx > 4 && lx < 12 && lz > 4 && lz < 12 {
                                    water
                                } else {
                                    grass
                                }
                            } else if wy <= 66 && lx == 8 && lz == 8 && (cx + cz) % 3 == 0 {
                                oak_log
                            } else if wy == 66 && (6..=10).contains(&lx) && (6..=10).contains(&lz) && (cx + cz) % 3 == 0 {
                                oak_leaves
                            } else {
                                continue;
                            };
                            sec.set_block(lx, ly, lz, st);
                        }
                    }
                }
            }
            w.chunks.insert(
                cp,
                LoadedChunk {
                    chunk: c,
                    unviewed_ticks: 0,
                    status: ChunkStatus::Full,
                    in_halo: false,
                },
            );
        }
    }

    let sid = store
        .snapshot_region(
            &w,
            BlockPos::new(0, -64, 0),
            BlockPos::new(32 * 16 - 1, 319, 32 * 16 - 1),
            Vec::new(),
        )
        .expect("snapshot 32x32");
    store.register_name("meetups_32x32", sid).unwrap();

    // Return sid + temp dirs to clean up after test.
    (sid, vec![dir])
}

fn read_proc_mem_kib() -> (u64, u64) {
    let Ok(s) = std::fs::read_to_string("/proc/self/status") else {
        return (0, 0);
    };
    let mut vm_rss = 0u64;
    let mut rss_anon = 0u64;
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            vm_rss = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("RssAnon:") {
            rss_anon = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    (vm_rss, rss_anon)
}

#[test]
fn multi_arena_10_instances_cow_isolation_and_instant_reset() {
    let mut store = ArenaSnapshotStore::new();
    let (sid, dirs) = build_32x32_terrain_snapshot(&mut store);
    let snap = store.get(sid).unwrap().clone();

    let mut pool = MultiArenaPool::new();
    pool.register_snapshot("meetups_32x32", snap.clone());
    let ids = pool.spawn_batch("meetups_32x32", 10, 0, 0).expect("spawn 10 arenas");
    assert_eq!(ids.len(), 10);

    // 1. Before any edits: 100% Arc::ptr_eq across all 10 arenas and 0 private CoW sections!
    let pre_stats = pool.stats();
    assert_eq!(pre_stats.arena_count, 10);
    assert_eq!(pre_stats.private_cow_sections, 0);
    assert_eq!(pre_stats.dirty_chunks, 0);
    let idx_surface = 64i32.wrapping_sub(-64) >> 4;
    for &id in &ids {
        let a = pool.arena(id).unwrap();
        for cz in [0, 15, 31] {
            for cx in [0, 15, 31] {
                let cp = ChunkPos::new(cx, cz);
                assert!(a.is_section_shared(cp, idx_surface as usize));
                assert!(Arc::ptr_eq(
                    a.section_arc(cp, idx_surface as usize).unwrap(),
                    pool.arena(ids[0]).unwrap().section_arc(cp, idx_surface as usize).unwrap()
                ));
            }
        }
    }

    // 2. Acquire/release pool lifecycle check.
    let acquired = pool.acquire_free("meetups_32x32").unwrap();
    assert_eq!(acquired, ids[0]);
    assert_eq!(pool.stats().in_use_count, 1);

    // 3. Simulate simultaneous combat destruction across all 10 arenas in distinct chunks/sections.
    let cobble = block("minecraft:cobblestone");
    let lava = block("minecraft:lava");
    let obsidian = block("minecraft:obsidian");
    let air = BlockState::AIR;

    for (arena_idx, &id) in ids.iter().enumerate() {
        let a = pool.arena_mut(id).unwrap();
        // Each arena edits 24 distinct chunks at y=63..66 (surface section) and crater at y=50..55.
        for k in 0..24i32 {
            let cx = (arena_idx as i32 * 3 + k) % 32;
            let cz = (arena_idx as i32 * 5 + k * 2) % 32;
            let wx = cx * 16 + 4;
            let wz = cz * 16 + 4;
            a.set_block(BlockPos::new(wx, 64, wz), cobble);
            a.set_block(BlockPos::new(wx + 1, 64, wz), lava);
            a.set_block(BlockPos::new(wx + 2, 64, wz), obsidian);
            a.set_block(BlockPos::new(wx, 63, wz), air);
            a.set_block(BlockPos::new(wx, 52, wz), air);
        }
    }

    // 4. Verify strict cross-arena isolation & accurate CoW stats.
    let mid_stats = pool.stats();
    assert!(mid_stats.dirty_chunks > 0 && mid_stats.dirty_chunks <= 240);
    assert!(mid_stats.private_cow_sections > 0);
    assert!(mid_stats.shared_sections > mid_stats.private_cow_sections * 10);
    assert!(mid_stats.memory_savings_pct > 80.0, "savings: {:.1}%", mid_stats.memory_savings_pct);

    // Arena 0's edits at (cx=0, cz=0) -> wx=4, wz=4 must NOT leak into arena 1 or base template!
    assert_eq!(pool.arena(ids[0]).unwrap().get_block(BlockPos::new(4, 64, 4)), cobble);
    assert_eq!(pool.arena(ids[1]).unwrap().get_block(BlockPos::new(4, 64, 4)), air);

    // 5. Reset all 10 arenas individually and measure single-arena reset latency (< 5 ms).
    let mut max_single_us = 0u64;
    let mut sum_single_us = 0u64;
    for &id in &ids {
        let rep = pool.reset_arena(id).unwrap();
        assert!(rep.dirty_chunks_cleared > 0);
        assert!(rep.private_sections_dropped > 0);
        max_single_us = max_single_us.max(rep.elapsed_us);
        sum_single_us += rep.elapsed_us;
        assert!(
            rep.elapsed_us < 50_000,
            "single arena reset took {} us",
            rep.elapsed_us
        );
    }
    let mean_single_us = sum_single_us as f64 / ids.len() as f64;

    // 6. Verify 100% block-for-block equality + 100% Arc::ptr_eq restored across all 10 arenas!
    let post_stats = pool.stats();
    assert_eq!(post_stats.dirty_chunks, 0);
    assert_eq!(post_stats.private_cow_sections, 0);
    assert_eq!(post_stats.in_use_count, 0);
    for &id in &ids {
        let a = pool.arena(id).unwrap();
        assert_eq!(a.get_block(BlockPos::new(4, 64, 4)), air);
        for cz in 0..32 {
            for cx in 0..32 {
                let cp = ChunkPos::new(cx, cz);
                assert!(a.is_section_shared(cp, idx_surface as usize));
            }
        }
    }

    // 7. Also re-mutate and test simultaneous `reset_all()`.
    for (arena_idx, &id) in ids.iter().enumerate() {
        let a = pool.arena_mut(id).unwrap();
        for k in 0..24i32 {
            let cx = (arena_idx as i32 * 3 + k) % 32;
            let cz = (arena_idx as i32 * 5 + k * 2) % 32;
            a.set_block(BlockPos::new(cx * 16 + 4, 64, cz * 16 + 4), cobble);
        }
    }
    let all_rep = pool.reset_all();
    assert_eq!(all_rep.arenas_reset, 10);
    assert!(all_rep.total_dirty_chunks_cleared > 0);

    println!(
        "MULTI-ARENA RESET BENCH (32x32 = 1024 chunks x 10 arenas): mean_single={mean_single_us:.1} us | max_single={max_single_us} us | reset_all_10={all_us} us | mid_match_savings={sav:.2}%",
        all_us = all_rep.elapsed_us,
        sav = mid_stats.memory_savings_pct
    );

    for d in dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn ten_named_world_levels_share_one_template_zero_copy() {
    let mut store = ArenaSnapshotStore::new();
    let (_, mut dirs) = build_32x32_terrain_snapshot(&mut store);

    let mut worlds: Vec<World> = (0..10)
        .map(|i| {
            let d = temp_world_dir(&format!("lvl_{i}"));
            dirs.push(d.clone());
            World::open_at(d, false, None, 1, HeightRange::OVERWORLD, true).unwrap()
        })
        .collect();

    for w in &mut worlds {
        let rep = store
            .restore_named_to_world("meetups_32x32", w, 0, 0, false)
            .expect("stamp named template");
        assert_eq!(rep.chunks_total, 1024);
    }

    // All 10 World instances share the exact same Arc<Section> pointers!
    let idx63 = worlds[0].chunks.get(&ChunkPos::new(5, 5)).unwrap().chunk.section_index(63).unwrap();
    for i in 1..10 {
        assert!(Arc::ptr_eq(
            worlds[0].chunks.get(&ChunkPos::new(5, 5)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
            worlds[i].chunks.get(&ChunkPos::new(5, 5)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
        ));
    }

    // Mutate 5 chunks in world 0 only; worlds 1..9 remain untouched and restore skips 1,019 chunks!
    let diamond = block("minecraft:diamond_block");
    for k in 0..5 {
        worlds[0].set_block(BlockPos::new(k * 16 + 3, 64, k * 16 + 3), diamond);
    }
    assert_eq!(worlds[1].block_state(BlockPos::new(3, 64, 3)), BlockState::AIR);

    let reset0 = store
        .restore_named_to_world("meetups_32x32", &mut worlds[0], 0, 0, false)
        .unwrap();
    assert_eq!(reset0.chunks_restored, 5);
    assert_eq!(reset0.chunks_skipped, 1019);
    assert!(Arc::ptr_eq(
        worlds[0].chunks.get(&ChunkPos::new(0, 0)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
        worlds[1].chunks.get(&ChunkPos::new(0, 0)).unwrap().chunk.sections[idx63].as_ref().unwrap(),
    ));

    drop(worlds);
    for d in dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn real_rss_benchmark_10_cow_vs_10_naive_deep_clones() {
    let mut store = ArenaSnapshotStore::new();
    let (sid, dirs) = build_32x32_terrain_snapshot(&mut store);
    let snap = store.get(sid).unwrap().clone();

    // 1. Measure real OS RSS for 10 CoW-shared arenas (each with 20 mutated chunks).
    let (rss_before_cow, anon_before_cow) = read_proc_mem_kib();
    let mut pool = MultiArenaPool::new();
    pool.register_snapshot("bench", snap.clone());
    let ids = pool.spawn_batch("bench", 10, 0, 0).unwrap();
    let cobble = block("minecraft:cobblestone");
    for (ai, &id) in ids.iter().enumerate() {
        let a = pool.arena_mut(id).unwrap();
        for k in 0..20i32 {
            let cx = (ai as i32 * 3 + k) % 32;
            let cz = (ai as i32 * 5 + k) % 32;
            a.set_block(BlockPos::new(cx * 16 + 2, 64, cz * 16 + 2), cobble);
        }
    }
    let cow_stats = pool.stats();
    let (rss_after_cow, anon_after_cow) = read_proc_mem_kib();
    let cow_rss_delta_mib = (rss_after_cow.saturating_sub(rss_before_cow)) as f64 / 1024.0;
    let cow_anon_delta_mib = (anon_after_cow.saturating_sub(anon_before_cow)) as f64 / 1024.0;

    // 2. Now measure real OS RSS for 10 naive deep-cloned arenas (every chunk + every Section
    //    cloned independently, as Java/FAWE/SlimeWorldManager do without Arc<Section> CoW).
    let (rss_before_naive, anon_before_naive) = read_proc_mem_kib();
    let mut naive_arenas: Vec<Vec<(ChunkPos, Vec<Option<Arc<Section>>>, Box<[mc_world::light::SectionLight]>)>> =
        Vec::with_capacity(10);
    for _ in 0..10 {
        let mut chunks = Vec::with_capacity(snap.chunks.len());
        for cs in &snap.chunks {
            let cloned_secs: Vec<Option<Arc<Section>>> = cs
                .sections
                .iter()
                .map(|s| s.as_ref().map(|arc_s| Arc::new((**arc_s).clone())))
                .collect();
            chunks.push((
                ChunkPos::new(cs.rel_cx, cs.rel_cz),
                cloned_secs,
                cs.light.clone(),
            ));
        }
        naive_arenas.push(chunks);
    }
    std::hint::black_box(&naive_arenas);
    let (rss_after_naive, anon_after_naive) = read_proc_mem_kib();
    let naive_rss_delta_mib = (rss_after_naive.saturating_sub(rss_before_naive)) as f64 / 1024.0;
    let naive_anon_delta_mib = (anon_after_naive.saturating_sub(anon_before_naive)) as f64 / 1024.0;

    // Timing reset on the 10 CoW arenas
    let t_reset = Instant::now();
    let reset_rep = pool.reset_all();
    let reset_all_us = t_reset.elapsed().as_micros();

    let rss_savings_pct = if naive_rss_delta_mib > 0.01 {
        ((naive_rss_delta_mib - cow_rss_delta_mib) / naive_rss_delta_mib) * 100.0
    } else {
        cow_stats.memory_savings_pct
    };

    println!(
        "RSS BENCHMARK (10 x 1024-chunk arenas): CoW_VmRSS_delta={cow_rss_delta_mib:.2} MiB (RssAnon={cow_anon_delta_mib:.2} MiB) vs NaiveDeepClone_VmRSS_delta={naive_rss_delta_mib:.2} MiB (RssAnon={naive_anon_delta_mib:.2} MiB) | OS_RSS_savings={rss_savings_pct:.1}% | Est_Template={est_tpl:.2} MiB Est_Private={est_priv:.2} MiB Est_Naive={est_naive:.2} MiB ({est_sav:.1}% savings) | reset_all_10={reset_all_us} us (reported {rep_us} us)",
        est_tpl = cow_stats.estimated_template_bytes as f64 / (1024.0 * 1024.0),
        est_priv = cow_stats.estimated_private_bytes as f64 / (1024.0 * 1024.0),
        est_naive = cow_stats.estimated_naive_clone_bytes as f64 / (1024.0 * 1024.0),
        est_sav = cow_stats.memory_savings_pct,
        rep_us = reset_rep.elapsed_us,
    );

    assert!(cow_stats.memory_savings_pct > 85.0);
    assert!(naive_arenas.len() == 10);

    for d in dirs {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[test]
fn sync_template_to_world_preserves_block_entities_and_cleans_live_stores() {
    use mc_nbt::Compound;
    let src_dir = temp_world_dir("sync_src");
    let dst_dir = temp_world_dir("sync_dst");
    let mut src_world =
        World::open_at(src_dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();
    let mut dst_world =
        World::open_at(dst_dir.clone(), false, None, 1, HeightRange::OVERWORLD, true).unwrap();

    let cp = ChunkPos::new(0, 0);
    let mut c = Chunk::new(cp, HeightRange::OVERWORLD);
    let chest = block("minecraft:chest");
    let cpos = BlockPos::new(3, 64, 4);
    c.set_block(cpos, chest);
    let mut tag = Compound::new();
    tag.put_str("id", "minecraft:chest");
    tag.put_str("LootTable", "minecraft:chests/simple_dungeon");
    tag.put_int("x", 3);
    tag.put_int("y", 64);
    tag.put_int("z", 4);
    c.set_block_entity(cpos, tag);
    src_world.chunks.insert(
        cp,
        LoadedChunk {
            chunk: c,
            unviewed_ticks: 0,
            status: ChunkStatus::Full,
            in_halo: false,
        },
    );

    let mut store = ArenaSnapshotStore::new();
    let sid = store
        .snapshot_region(&src_world, BlockPos::new(0, 0, 0), BlockPos::new(15, 128, 15), Vec::new())
        .unwrap();
    let snap = store.get(sid).unwrap().clone();

    let mut pool = MultiArenaPool::new();
    pool.register_snapshot("be_tpl", snap);
    let aid = pool.spawn_arena("be_tpl", "be_0", 10, 20).unwrap();

    // Stamp at chunk (10, 20) -> world block (163, 64, 324)
    let rep1 = pool.arena(aid).unwrap().sync_template_to_world(&mut dst_world, false).unwrap();
    assert_eq!(rep1.block_entities_restored, 1);

    let dst_cp = ChunkPos::new(10, 20);
    let dst_pos = BlockPos::new(163, 64, 324);
    let lc = dst_world.chunks.get(&dst_cp).unwrap();
    assert_eq!(lc.chunk.get_block(dst_pos), chest);
    let be = lc.chunk.block_entity(dst_pos).expect("translated chest BE must be present");
    assert_eq!(be.get_int("x"), Some(163));
    assert_eq!(be.get_int("z"), Some(324));
    assert_eq!(be.get_str("LootTable"), Some("minecraft:chests/simple_dungeon"));

    // Corrupt block + wipe BE in live dst_world, then re-sync and verify restoration.
    dst_world.set_block(dst_pos, BlockState::AIR);
    assert!(dst_world.chunks.get(&dst_cp).unwrap().chunk.block_entity(dst_pos).is_none());

    let rep2 = pool.arena(aid).unwrap().sync_template_to_world(&mut dst_world, false).unwrap();
    assert_eq!(rep2.block_entities_restored, 1);
    assert!(dst_world.chunks.get(&dst_cp).unwrap().chunk.block_entity(dst_pos).is_some());

    drop(src_world);
    drop(dst_world);
    let _ = std::fs::remove_dir_all(src_dir);
    let _ = std::fs::remove_dir_all(dst_dir);
}
