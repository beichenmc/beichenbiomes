//! `NaturalSpawner.mobsAt` (`NaturalSpawner`) — the list the
//! natural spawner picks from — which is either
//! `NetherFortressStructure.FORTRESS_ENEMIES` or
//! `ChunkGenerator.getMobsAt` (`ChunkGenerator`) with its
//! `StructureManager` lookups.
//!
//! Vanilla keeps the structure starts on the loaded chunks, so the whole
//! answer lives in the generation cache's published `GenShell`s and the
//! `structuresRefences` maps — no driver, no `RandomState`, and no chunk
//! generation is involved:
//!
//! - `StructureManager.getAllStructuresAt(pos)` (`StructureManager`)
//!   reads the `STRUCTURE_REFERENCES` chunk at `pos`.
//! - `StructureManager.fillStartsForStructure` (`StructureManager`)
//!   turns each referenced chunk key into the start it holds, keeping the
//!   valid ones.
//! - `getMobsAt` returns the first structure's `spawn_overrides` entry for the
//!   category whose bounding-box test passes, else `Biome.getMobSettings()`
//!   (`ChunkGenerator`). The test is `structureHasPieceAt`
//!   (`StructureManager`) for `BoundingBoxType.PIECE` and
//!   `start.getBoundingBox().isInside(pos)` for `STRUCTURE` (`"full"`).
//!
//! Iteration order: vanilla walks the chunk's reference map, a hash map whose
//! order is unspecified. The port sorts the candidate structure ids ascending,
//! the deterministic order every other cross-chunk structure lookup in this
//! crate uses (`GenDriver::entry_refs`). Only a position inside two structures
//! that both override the same category can tell the two orders apart.
//!
//! The nether-fortress branch needs `level.getBlockState(pos.below())`, which
//! this crate cannot read; the caller (the spawner) computes it and passes
//! `in_nether_fortress` (see [`is_in_nether_fortress_bounds`] for the halves).

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::LegacyRandomSource;

use crate::chunkgen::cache::{unpack, GenCache};
use crate::mob_spawns::{mob_spawns_for_biome, weighted_random, MobCategory, SpawnerData};
use crate::structure::registry::StructureRegistry;
use crate::structure::{BoundingType, StructureSpawnOverride};
use crate::worldgen_data::WorldgenData;

/// `NaturalSpawner.mobsAt` (`NaturalSpawner`): the fortress list
/// when `isInNetherFortressBounds`, else `generator.getMobsAt`.
///
/// `in_nether_fortress` is `NaturalSpawner.isInNetherFortressBounds(pos, level,
/// mobCategory, structureManager)` (`NaturalSpawner`) — the caller
/// owns the `level.getBlockState(pos.below())` half; this module answers the
/// `structureManager.getStructureAt(pos, FORTRESS).isValid()` half in
/// [`structure_at`].
pub fn mobs_at<'a>(
    cache: &GenCache,
    data: Option<&'a WorldgenData>,
    biome: u16,
    category: MobCategory,
    pos: BlockPos,
    in_nether_fortress: bool,
) -> &'a [SpawnerData] {
    if in_nether_fortress {
        // `? NetherFortressStructure.FORTRESS_ENEMIES`
        // (`NaturalSpawner`).
        return crate::structure::structures::nether_fortress::fortress_enemies();
    }
    get_mobs_at(cache, data, biome, category, pos)
}

/// `ChunkGenerator.getMobsAt` (`ChunkGenerator`): the weighted
/// spawn list for `category` at `pos` — a structure's `spawn_overrides` entry
/// when `pos` is inside a structure that has one, else the biome's list.
///
/// `biome` is the caller's `Level.getBiome(pos)` (`SpawnerData` lists are keyed
/// by synced biome id, see [`crate::mob_spawns`]). `data` selects the structure
/// registry: the world's datapack overlay, or the embedded vanilla tables.
pub fn get_mobs_at<'a>(
    cache: &GenCache,
    data: Option<&'a WorldgenData>,
    biome: u16,
    category: MobCategory,
    pos: BlockPos,
) -> &'a [SpawnerData] {
    let registry: &'a StructureRegistry = match data {
        Some(data) => data.structure_registry(),
        None => crate::structure::registry::global(),
    };
    // `StructureManager.getAllStructuresAt(pos)`: this chunk's references, the
    // structures whose starts can reach `pos`. The candidate list borrows only
    // the registry (lifetime `'a`), and the keys are copied out: the start
    // lookups below take other entries' locks and must not nest inside this
    // chunk's. A chunk with no structure that overrides `category` — the
    // overwhelming majority — allocates nothing.
    let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    let candidates = cache.with_references(chunk, |refs| {
        let mut out: Vec<(&'a str, &'a StructureSpawnOverride, Vec<i64>)> = Vec::new();
        for (id, keys) in refs {
            let Some(entry) = registry.structure(id) else {
                continue;
            };
            let Some(over) = entry.settings.spawn_override(category) else {
                continue;
            };
            out.push((entry.id.as_str(), over, keys.clone()));
        }
        // Vanilla walks a hash map; an id-sorted scan keeps the port
        // deterministic (see the module docs).
        out.sort_by(|a, b| a.0.cmp(b.0));
        out
    });

    if let Some(candidates) = candidates {
        for (id, over, keys) in candidates {
            if start_override_covers(cache, id, over.bounding_box, &keys, pos) {
                // `return override.spawns()` (`ChunkGenerator`).
                return &over.spawns;
            }
        }
    }

    // `biome.value().getMobSettings().getMobs(mobCategory)` (`ChunkGenerator`).
    mob_spawns_for_biome(biome).mobs(category)
}

/// The `structureManager.fillStartsForStructure` + bounding-box test of one
/// `getMobsAt` candidate (`ChunkGenerator`).
fn start_override_covers(
    cache: &GenCache,
    structure_id: &str,
    bounding_box: BoundingType,
    keys: &[i64],
    pos: BlockPos,
) -> bool {
    for key in keys {
        let Some(shell) = cache.shell(unpack(*key)) else {
            continue;
        };
        let Some(start) = shell.starts.get(structure_id) else {
            continue;
        };
        let start = start.lock();
        if !start.is_valid() {
            continue;
        }
        // `override.boundingBox() == PIECE
        //   ? structureManager.structureHasPieceAt(pos, start)
        //   : start.getBoundingBox().isInside(pos)`
        // (`ChunkGenerator`). `structureHasPieceAt` reads `piece.getBoundingBox()`
        // (`StructureManager`), the box after `postProcess`: a scattered piece moves
        // it (`ScatteredFeaturePiece`), so the port reads `live_bounding_box`.
        let inside = match bounding_box {
            BoundingType::Piece => start
                .piece_container
                .pieces()
                .iter()
                .any(|piece| piece.live_bounding_box().is_inside_pos(pos)),
            BoundingType::Structure => start.get_bounding_box().is_inside_pos(pos),
        };
        if inside {
            return true;
        }
    }
    false
}

/// [`mobs_at`] + `WeightedList.getRandom(random)` (`WeightedList`):
/// exactly one `nextInt(totalWeight)` draw when the list has weight, none when
/// it is empty (`selector == null` → `Optional.empty`).
pub fn random_mob_at(
    cache: &GenCache,
    data: Option<&WorldgenData>,
    biome: u16,
    category: MobCategory,
    pos: BlockPos,
    in_nether_fortress: bool,
    random: &mut LegacyRandomSource,
) -> Option<SpawnerData> {
    weighted_random(
        mobs_at(cache, data, biome, category, pos, in_nether_fortress),
        random,
    )
    .copied()
}

/// [`mobs_at`] + `WeightedList.contains` (`WeightedList`), the
/// `NaturalSpawner.canSpawnMobAt` test (`NaturalSpawner`). No
/// random draw.
pub fn mob_list_contains(
    cache: &GenCache,
    data: Option<&WorldgenData>,
    biome: u16,
    category: MobCategory,
    pos: BlockPos,
    in_nether_fortress: bool,
    data_entry: &SpawnerData,
) -> bool {
    mobs_at(cache, data, biome, category, pos, in_nether_fortress)
        .iter()
        .any(|entry| entry == data_entry)
}

/// `StructureManager.getStructureAt(pos, structure)`'s `isValid()` result
/// (`StructureManager`): whether a valid start of `structure_id`
/// that `pos`'s chunk references has a bounding box containing `pos`. This is
/// the `StructureManager` half of `isInNetherFortressBounds`
/// (`NaturalSpawner`).
pub fn structure_at(cache: &GenCache, pos: BlockPos, structure_id: &str) -> bool {
    let chunk = ChunkPos::new(pos.x >> 4, pos.z >> 4);
    let Some(keys) = cache.with_references(chunk, |refs| refs.get(structure_id).cloned()) else {
        return false;
    };
    let Some(keys) = keys else {
        return false;
    };
    for key in keys {
        let Some(shell) = cache.shell(unpack(key)) else {
            continue;
        };
        let Some(start) = shell.starts.get(structure_id) else {
            continue;
        };
        let start = start.lock();
        if start.is_valid() && start.get_bounding_box().is_inside_pos(pos) {
            return true;
        }
    }
    false
}
