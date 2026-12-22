//! `Climate.SpawnFinder` (`Climate`) against vanilla's own
//! choice: `.vanilla/oracle/world` was created by vanilla 26.2 with seed
//! 20260930 (its `world_gen_settings.dat`), and its `level.dat` spawn is
//! `(-16, 66, 16)`. `MinecraftServer.setInitialSpawn` takes the chunk of the
//! climate position (`MinecraftServer`) and the first candidate
//! `getSpawnPosInChunk` scans is that chunk's minimum corner, so the column
//! (-16, 16) is chunk (-1, 1)'s first column: the climate position lies in
//! chunk (-1, 1).

use mc_worldgen::climate::{find_spawn_position, Sampler};
use mc_worldgen::random_state::RandomState;

#[test]
fn the_overworld_spawn_target_has_vanillas_two_points() {
    let rs = RandomState::create("minecraft:overworld", 20260930);
    // `OverworldBiomeBuilder.spawnTarget` (`OverworldBiomeBuilder`).
    assert_eq!(rs.spawn_target().len(), 2);
}

#[test]
fn the_climate_spawn_of_the_oracle_seed_is_in_vanillas_spawn_chunk() {
    let rs = RandomState::create("minecraft:overworld", 20260930);
    let sampler = Sampler::from_router(rs.router());
    let (x, z) = find_spawn_position(&rs.spawn_target(), &sampler);
    assert_eq!((x >> 4, z >> 4), (-1, 1), "climate spawn ({x}, {z}) is in vanilla's spawn chunk");
}

#[test]
fn an_empty_spawn_target_is_the_origin() {
    let rs = RandomState::create("minecraft:overworld", 1);
    let sampler = Sampler::from_router(rs.router());
    assert_eq!(find_spawn_position(&[], &sampler), (0, 0), "Sampler.findSpawnPosition: BlockPos.ZERO");
}

/// `level.dat` `Data.spawn.pos` (x, z) of 26.3 vanilla worlds, from the
/// `carvers-<seed>` references generated against `server-26.3.jar`.
/// `setInitialSpawn` takes the chunk of the climate position and the spawn lies
/// in that chunk, so the chunks must match.
#[test]
fn the_climate_spawn_matches_vanillas_26_3_spawn_chunk_for_several_seeds() {
    let cases: [(i64, (i32, i32)); 4] = [
        (20260930, (-16, 16)),
        (0, (-32, 0)),
        (-1, (496, 384)),
        (123456789, (64, -48)),
    ];
    for (seed, (spawn_x, spawn_z)) in cases {
        let rs = RandomState::create("minecraft:overworld", seed);
        let sampler = Sampler::from_router(rs.router());
        let (x, z) = find_spawn_position(&rs.spawn_target(), &sampler);
        assert_eq!(
            (x >> 4, z >> 4),
            (spawn_x >> 4, spawn_z >> 4),
            "seed {seed}: climate spawn ({x}, {z}) vs vanilla spawn ({spawn_x}, {spawn_z})"
        );
    }
}
