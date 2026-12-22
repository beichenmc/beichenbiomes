//! Reverse index of the first, mask-only pass. A source's RNG is reset from
//! (world seed + list index, source x, source z), never from its destination.
//! Grouping replays by page is safe only for non-traced masks: their writes
//! are bitwise OR. Aquifer queries, top material and block writes still happen
//! once, in the original order, in `apply_carving_mask`.

use super::*;
use crate::biome_source::{MultiNoiseBiomeSource, biome_carver_ids, biome_name};
use parking_lot::Mutex;
use std::sync::OnceLock;

const RADIUS: i32 = 8;
const SIDE: i32 = 4;
const SPAN: usize = (SIDE + 2 * RADIUS) as usize;

/// The proof concerns the ordered registry keys, not a hash, probability,
/// biome category, or a sample of the biomes seen so far. The immutable
/// registry resolves each key to the same configuration in every row.
pub(super) fn uniform_source<'a>(
    source: &'a BiomeSource,
    table: &[Vec<ConfiguredCarver>],
) -> Option<(&'a MultiNoiseBiomeSource, u16)> {
    let BiomeSource::MultiNoise(multi) = source else {
        return None;
    };
    if !std::ptr::eq(table, embedded_carver_table()) {
        return None;
    }
    let row = *multi.embedded_carver_row.get_or_init(|| {
        let values = multi.parameters().values();
        let first = values.first()?.1;
        let carvers = table.get(first as usize)?;
        // Destination bins hold one bit per possible plan in a page.
        if carvers.is_empty() || carvers.len() * (SIDE * SIDE) as usize > u64::BITS as usize {
            return None;
        }
        let names = biome_carver_ids(biome_name(first));
        let mut seen = vec![false; table.len()];
        seen[first as usize] = true;
        for &(_, id) in values {
            let known = seen.get_mut(id as usize)?;
            if !*known {
                if biome_carver_ids(biome_name(id)) != names {
                    return None;
                }
                *known = true;
            }
        }
        Some(first)
    });
    Some((multi, row?))
}

/// Even when all the lists agree, the last lookup is observable through
/// subsequent R-tree tie breaks. A unique minimum is a history-independent
/// checkpoint. Try the end of the last column first and replay its suffix;
/// for ambiguous runs use the full ordered traversal, with no speculation
/// left in the tree. Memoized climate samples themselves are pure.
pub(super) fn prime_biomes(
    source: &MultiNoiseBiomeSource,
    sampler: &Sampler,
    cache: &mut BiomePaletteCache,
    (x, z): (i32, i32),
) -> usize {
    let last_x = (x + RADIUS) * 4;
    let last_z = z + RADIUS;
    for i in 0..4 {
        let target = cache.source_target(sampler, (last_x, 0, (last_z - i) * 4));
        if source.parameters().prime_if_unique(target) {
            for j in (0..i).rev() {
                let target = cache.source_target(sampler, (last_x, 0, (last_z - j) * 4));
                source.get_noise_biome_target(target);
            }
            return (2 * i + 1) as usize;
        }
    }
    for sx in x - RADIUS..=x + RADIUS {
        for sz in z - RADIUS..=last_z {
            source.get_noise_biome_target(cache.source_target(sampler, (sx * 4, 0, sz * 4)));
        }
    }
    4 + (2 * RADIUS + 1).pow(2) as usize
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    seed: i64,
    row: u16,
    min_y: i32,
    depth: i32,
    sea_level: i32,
    px: i32,
    pz: i32,
}

struct Page {
    plans: Vec<CarverPlan>,
    bins: Option<Box<[u64; SPAN * SPAN]>>,
}

impl Page {
    fn build(key: Key) -> Self {
        let mut page = Self {
            plans: Vec::new(),
            bins: None,
        };
        let ctx = WorldGenerationContext {
            min_gen_y: key.min_y,
            gen_depth: key.depth,
            sea_level: key.sea_level,
        };
        let configs = &embedded_carver_table()[key.row as usize];
        let mut rng = WorldgenRandom::new(RandomSource::create(0));
        let (x0, z0) = (key.px * SIDE, key.pz * SIDE);
        for x in x0..x0 + SIDE {
            for z in z0..z0 + SIDE {
                for (i, config) in configs.iter().enumerate() {
                    rng.set_large_feature_seed(key.seed.wrapping_add(i as i64), x, z);
                    if !config.is_start_chunk(&mut rng) {
                        continue;
                    }
                    let plan = build_carver_plan(config, ctx, &mut rng, (x, z));
                    let a = plan.aabb;
                    // Clip each source separately. Padding the *page* by 8 is not
                    // enough: a long tunnel must not reach a 9th destination.
                    let left = a.min_cx.max(x - RADIUS);
                    let right = a.max_cx.min(x + RADIUS);
                    let near = a.min_cz.max(z - RADIUS);
                    let far = a.max_cz.min(z + RADIUS);
                    if left > right || near > far {
                        continue;
                    }
                    let bins = page.bins.get_or_insert_with(|| Box::new([0; SPAN * SPAN]));
                    let bit = 1u64 << page.plans.len();
                    for tz in near..=far {
                        let offset = (tz - z0 + RADIUS) as usize * SPAN;
                        for tx in left..=right {
                            bins[offset + (tx - x0 + RADIUS) as usize] |= bit;
                        }
                    }
                    page.plans.push(plan);
                }
            }
        }
        page
    }

    #[inline]
    fn replay(&self, key: Key, (x, z): (i32, i32), mask: &mut CarvingMask) {
        let Some(bins) = &self.bins else { return };
        let col = (x - key.px * SIDE + RADIUS) as usize;
        let row = (z - key.pz * SIDE + RADIUS) as usize;
        let mut bits = bins[row * SPAN + col];
        while bits != 0 {
            let plan = &self.plans[bits.trailing_zeros() as usize];
            bits &= bits - 1;
            plan.replay((x, z), mask);
        }
    }
}

type Cell = Arc<OnceLock<Page>>;
type Shard = Mutex<GenerationalMemo<Key, Cell>>;
const GENERATION: usize = 16;

/// Low coordinate bits spread a contiguous working set evenly over the shards.
/// Install the cell under the lock, then let one worker build it outside.
#[derive(Default)]
pub(super) struct Pages {
    shards: OnceLock<Box<[Shard; 16]>>,
    #[cfg(test)]
    builds: AtomicU64,
}

impl Pages {
    fn get(&self, key: Key) -> Cell {
        let shards = self.shards.get_or_init(|| {
            Box::new(std::array::from_fn(|_| {
                Mutex::new(GenerationalMemo::new(GENERATION))
            }))
        });
        let slot = (key.px & 3) | ((key.pz & 3) << 2);
        let start = crate::chunkgen::cache::timing_enabled().then(Instant::now);
        let cell = {
            let mut memo = shards[slot as usize].lock();
            let waited = start.map(|t| t.elapsed().as_nanos() as u64);
            let hit = memo.get(&key);
            if let Some(ns) = waited {
                crate::chunkgen::cache::record_carver_shared(hit.is_some(), ns);
            }
            if let Some(cell) = hit {
                cell.clone()
            } else {
                let cell = Arc::new(OnceLock::new());
                memo.insert(key, cell.clone());
                cell
            }
        };
        cell.get_or_init(|| {
            #[cfg(test)]
            self.builds.fetch_add(1, Ordering::Relaxed);
            if start.is_some() {
                crate::chunkgen::cache::record_source_page(SIDE * SIDE);
            }
            Page::build(key)
        });
        cell
    }

    pub(super) fn len(&self) -> usize {
        self.shards
            .get()
            .map_or(0, |s| s.iter().map(|m| m.lock().len()).sum())
    }

    pub(super) fn clear(&self) -> usize {
        let Some(shards) = self.shards.get() else {
            return 0;
        };
        let mut dropped = 0;
        for shard in shards.iter() {
            let mut memo = shard.lock();
            dropped += memo.len();
            *memo = GenerationalMemo::new(GENERATION);
        }
        dropped
    }
}

#[derive(Default)]
pub(super) struct LocalPages {
    owner: (u64, u64),
    slots: Box<[Option<(Key, Cell)>]>,
}

impl LocalPages {
    pub(super) fn len(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    pub(super) fn replay(
        &mut self,
        cache: &CarverCache,
        seed: i64,
        row: u16,
        ctx: WorldGenerationContext,
        pos: (i32, i32),
        mask: &mut CarvingMask,
    ) {
        let owner = (cache.cache_id(), cache.epoch());
        if self.owner != owner || self.slots.is_empty() {
            self.owner = owner;
            self.slots = vec![None; 64].into_boxed_slice();
        }
        let timed = crate::chunkgen::cache::timing_enabled();
        // A 17×17 source square always intersects exactly 5×5 pages.
        for px in (pos.0 - RADIUS).div_euclid(SIDE)..=(pos.0 + RADIUS).div_euclid(SIDE) {
            for pz in (pos.1 - RADIUS).div_euclid(SIDE)..=(pos.1 + RADIUS).div_euclid(SIDE) {
                let key = Key {
                    seed,
                    row,
                    min_y: ctx.min_gen_y,
                    depth: ctx.gen_depth,
                    sea_level: ctx.sea_level,
                    px,
                    pz,
                };
                let slot = &mut self.slots[((px & 7) | ((pz & 7) << 3)) as usize];
                let hit = slot.as_ref().is_some_and(|(tag, _)| *tag == key);
                if timed {
                    crate::chunkgen::cache::record_carver_local(hit);
                }
                let cell = if hit {
                    &slot.as_ref().unwrap().1
                } else {
                    &slot.insert((key, cache.pages.get(key))).1
                };
                cell.get().expect("published page").replay(key, pos, mask);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::climate::{Parameter, ParameterList, ParameterPoint, TargetPoint};

    const OVERWORLD: WorldGenerationContext = WorldGenerationContext {
        min_gen_y: -64,
        gen_depth: 384,
        sea_level: 63,
    };

    #[test]
    fn ambiguous_checkpoint_preserves_the_previous_tie_winner() {
        let mut a = ParameterPoint::parameters_f(0., 0., 0., 0., 0., 0., 0.);
        a.temperature = Parameter { min: -50, max: 0 };
        let mut b = a;
        b.temperature = Parameter { min: 1, max: 50 };
        let list = ParameterList::new(vec![(a, 4), (b, 9)]);
        let tie = TargetPoint::target(0., 0., 0., 0., 0., 0.);
        for (t, id) in [(-40, 4), (40, 9)] {
            assert!(list.prime_if_unique(TargetPoint {
                temperature: t,
                ..tie
            }));
            assert!(!list.prime_if_unique(tie));
            assert_eq!(list.find_value(tie), id);
        }
    }

    #[test]
    fn mixed_lists_and_overlays_do_not_use_the_index() {
        let table = embedded_carver_table();
        let vanilla = BiomeSource::from_preset("overworld");
        let mut overlay = table.to_vec();
        let (source, row) = uniform_source(&vanilla, table).unwrap();
        overlay[row as usize].reverse();
        assert!(uniform_source(&vanilla, &overlay).is_none());
        let (point, id) = source.parameters().values()[0];
        let nether = crate::biome_source::biome_id_for("minecraft:nether_wastes");
        let mixed = BiomeSource::MultiNoise(MultiNoiseBiomeSource::create_from_list(
            ParameterList::new(vec![(point, id), (point, nether)]),
        ));
        assert!(uniform_source(&mixed, table).is_none());
        assert!(uniform_source(&BiomeSource::from_preset("end"), table).is_none());
    }

    #[test]
    fn indexed_masks_equal_direct_carves_across_page_and_seed_boundaries() {
        let table = embedded_carver_table();
        let mut local = LocalPages::default();
        for (preset, seed, ctx) in [
            ("overworld", 20260930, OVERWORLD),
            ("overworld", i64::MAX, OVERWORLD),
            (
                "nether",
                -917,
                WorldGenerationContext {
                    min_gen_y: 0,
                    gen_depth: 128,
                    sea_level: 32,
                },
            ),
        ] {
            let mut rs = RandomState::create(preset, seed);
            let sampler = Sampler::from_router(rs.router());
            let reference = BiomeSource::from_preset(preset);
            let candidate = BiomeSource::from_preset(preset);
            let (source, row) = uniform_source(&candidate, table).unwrap();
            let mut original = BiomePaletteCache::new();
            let mut indexed = BiomePaletteCache::new();
            for pos in [
                (-9, 8),
                (-4, -4),
                (-1, 0),
                (0, 0),
                (3, -1),
                (4, 4),
                (77, -95),
            ] {
                let mut expected =
                    CarvingMask::new(ctx.min_gen_y + 1, ctx.min_gen_y + ctx.gen_depth - 8);
                let mut actual = expected.clone();
                let mut trace = Vec::new();
                // Tracing calls ConfiguredCarver::carve directly, not the plan builder.
                scan_sources(
                    &mut rs,
                    seed,
                    ctx,
                    pos,
                    &reference,
                    &sampler,
                    &mut original,
                    table,
                    Some(&mut trace),
                    &mut expected,
                );
                prime_biomes(source, &sampler, &mut indexed, pos);
                local.replay(&rs.carver_cache, seed, row, ctx, pos, &mut actual);
                assert_eq!(
                    actual.words(),
                    expected.words(),
                    "{preset} seed={seed} {pos:?}"
                );
                let BiomeSource::MultiNoise(direct) = &reference else {
                    unreachable!()
                };
                assert_eq!(
                    source.parameters().warm_leaf(),
                    direct.parameters().warm_leaf()
                );
                if pos == (0, 0) {
                    assert!(rs.carver_cache.clear_and_shrink() > 0);
                    assert!(rs.carver_cache.is_empty());
                }
            }
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "dense comparison: run with --release")]
    fn dense_tile_masks_and_lookup_budget() {
        let seed = 20260930;
        let table = embedded_carver_table();
        let mut rs = RandomState::create("overworld", seed);
        let sampler = Sampler::from_router(rs.router());
        let original = BiomeSource::from_preset("overworld");
        let indexed = BiomeSource::from_preset("overworld");
        let (direct, _) = uniform_source(&original, table).unwrap();
        let (multi, row) = uniform_source(&indexed, table).unwrap();
        let mut a = BiomePaletteCache::new();
        let mut b = BiomePaletteCache::new();
        let mut local = LocalPages::default();
        let cache = CarverCache::new();
        let area = (-18..18).flat_map(|z| (-18..18).map(move |x| (x, z)));
        let start = Instant::now();
        let reference: Vec<_> = area
            .clone()
            .map(|pos| {
                let mut mask = CarvingMask::new(-63, 312);
                scan_sources(
                    &mut rs, seed, OVERWORLD, pos, &original, &sampler, &mut a, table, None,
                    &mut mask,
                );
                (mask, direct.parameters().warm_leaf())
            })
            .collect();
        let before = start.elapsed();
        let mut queries = 0;
        let start = Instant::now();
        let result: Vec<_> = area
            .map(|pos| {
                let mut mask = CarvingMask::new(-63, 312);
                queries += prime_biomes(multi, &sampler, &mut b, pos);
                local.replay(&cache, seed, row, OVERWORLD, pos, &mut mask);
                (mask, multi.parameters().warm_leaf())
            })
            .collect();
        let after = start.elapsed();
        let lookups = cache.pages.builds.load(Ordering::Relaxed) as usize * (SIDE * SIDE) as usize;
        let previous = reference.len() * 289;
        eprintln!(
            "mask-only 36×36, ordered scan {before:?} vs indexed {after:?}; \
            source rolls {lookups}/{previous} per carver; biome queries {queries}/{previous}"
        );
        assert_eq!(reference.len(), result.len());
        for (i, ((a, old), (b, new))) in reference.iter().zip(&result).enumerate() {
            assert_eq!(a.words(), b.words(), "mask {i}");
            assert_eq!(old, new, "warm leaf {i}");
        }
        assert!(lookups * 100 <= previous);
        assert!(queries * 100 <= previous);
    }
}
