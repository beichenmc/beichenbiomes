//! A bounded viewport owns a generation cache, not a second world generator.
//! Each mesh reads a finished 3×3. Its outside faces, tints and AO therefore
//! have the same neighbors as interior faces, even on a tile boundary.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use beichen_world::chunkgen::{GenerateSpec, collect_tile_waves};
use beichen_world::worldgen_shape::HostShapeUpdater;
use mc_data::math::ChunkPos;
use mc_worldgen::chunkgen::cache::lock_all;
use mc_worldgen::chunkgen::{ChunkStatus, GenCache, GenDriver, deco_phase};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::mesh::mesh_chunk;
use crate::vanilla_engine::VanillaWorldHandle;
use crate::voxel3d::{ChunkMesh3D, Voxel3DConfig};

/// Work done by one view update, excluding generation already resident.
#[derive(Debug, Default)]
pub struct SceneStats {
    pub terrain: usize,
    pub decorations: usize,
    pub meshes: usize,
    pub generation: Duration,
    pub meshing: Duration,
}

/// Persistent drivers and shared canonical generator state for one seed.
/// A scene is one local window: drop the entire scene on distant jumps. It
/// would be incorrect to evict a proto but retain neighboring decoration
/// claims: regrowing it would silently lose writes from those neighbors.
pub struct VoxelScene {
    pool: rayon::ThreadPool,
    cache: Arc<GenCache>,
    drivers: Vec<GenDriver>,
    terrain: FxHashSet<ChunkPos>,
    decorated: FxHashSet<ChunkPos>,
    finished: FxHashSet<ChunkPos>,
}

fn neighborhood(pos: ChunkPos) -> [ChunkPos; 9] {
    std::array::from_fn(|i| ChunkPos::new(pos.x + i as i32 % 3 - 1, pos.z + i as i32 / 3 - 1))
}

impl VoxelScene {
    pub fn new(world: &VanillaWorldHandle, threads: usize) -> Result<Self, String> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(GenerateSpec::resolve_threads(threads))
            .thread_name(|i| format!("biomes-3d-{i}"))
            .build()
            .map_err(|e| format!("3D worker pool: {e}"))?;
        let cache = Arc::new(GenCache::from_structure_state_with_config(
            world.structure_state().clone(),
            false,
            world.config,
        ));
        let drivers = pool.install(|| {
            (0..pool.current_num_threads())
                .into_par_iter()
                .map(|_| {
                    let mut driver = GenDriver::new(
                        cache.clone(),
                        "overworld",
                        Some(world.data.clone()),
                        -64,
                        384,
                    );
                    driver.set_shape_updater(Some(Arc::new(HostShapeUpdater::new(
                        "minecraft:overworld",
                        world.effective_seed,
                    ))));
                    driver
                })
                .collect()
        });
        Ok(Self {
            pool,
            cache,
            drivers,
            terrain: FxHashSet::default(),
            decorated: FxHashSet::default(),
            finished: FxHashSet::default(),
        })
    }

    /// Same center-out footprint for interactive and offline renders.
    pub fn disk(cx: i32, cz: i32, radius: i32) -> Vec<(i32, i32)> {
        let mut points = Vec::new();
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dz * dz <= radius * radius + radius {
                    points.push((cx + dx, cz + dz));
                }
            }
        }
        points.sort_unstable_by_key(|&(x, z)| ((x - cx).pow(2) + (z - cz).pow(2), z, x));
        points
    }

    /// The drivers are exclusively borrowed by their jobs. A worker that finishes
    /// a cheap chunk can claim another without blocking behind a long structure.
    fn run(
        &mut self,
        jobs: &[ChunkPos],
        task: fn(&mut GenDriver, ChunkPos) -> Result<(), String>,
    ) -> Result<(), String> {
        if jobs.is_empty() {
            return Ok(());
        }
        let next = AtomicUsize::new(0);
        let count = self.drivers.len().min(jobs.len());
        self.pool.install(|| {
            self.drivers[..count].par_iter_mut().try_for_each(|driver| {
                while let Some(&pos) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
                    task(driver, pos)?;
                }
                Ok(())
            })
        })
    }

    fn prepare(
        &mut self,
        area: &[ChunkPos],
        cancel: &impl Fn() -> bool,
        stats: &mut SceneStats,
    ) -> Result<(), String> {
        let fresh: Vec<_> = area
            .iter()
            .copied()
            .filter(|p| !self.finished.contains(p))
            .collect();
        if fresh.is_empty() {
            return Ok(());
        }
        let (mut terrain, mut deco) = collect_tile_waves(&fresh);
        terrain.retain(|p| !self.terrain.contains(p));
        deco.retain(|p| !self.decorated.contains(p));
        // Bound cancellation latency without throwing away in-flight shared
        // dependencies. Only completed waves enter the residency sets.
        for wave in terrain.chunks(self.drivers.len() * 2) {
            if cancel() {
                return Ok(());
            }
            self.run(wave, |d, p| d.ensure_complete(p, ChunkStatus::Carvers))?;
            self.terrain.extend(wave);
            stats.terrain += wave.len();
        }
        deco.sort_unstable_by_key(|&p| (deco_phase(p), p.z, p.x));
        for wave in deco.chunk_by(|&a, &b| deco_phase(a) == deco_phase(b)) {
            if cancel() {
                return Ok(());
            }
            self.run(wave, GenDriver::decorate_pass_only)?;
            self.decorated.extend(wave);
            stats.decorations += wave.len();
        }
        // Publish the engine's own FEATURES completion, including failure
        // propagation. Do not mark the chunk delivered: this is a read-only
        // view, not a transfer to an external store that can retire cores.
        self.run(&fresh, |d, p| d.ensure_complete(p, ChunkStatus::Features))?;
        self.finished.extend(fresh);
        Ok(())
    }

    /// Stream a requested list in order. `cancel` must remain true once set.
    /// A cut, water or AO change only meshes again; it never reseeds the world.
    pub fn render(
        &mut self,
        positions: &[(i32, i32)],
        config: Voxel3DConfig,
        cancel: impl Fn() -> bool,
        mut emit: impl FnMut(ChunkMesh3D),
    ) -> Result<SceneStats, String> {
        let mut stats = SceneStats::default();
        // A small first tile gives the camera a focal point before filling
        // the horizon. Bound the outstanding CPU vertex buffers thereafter.
        let first = if self.finished.is_empty() {
            positions.len().min(9)
        } else {
            0
        };
        for batch in positions[..first]
            .chunks(9)
            .chain(positions[first..].chunks(48))
        {
            if cancel() {
                break;
            }
            let start = Instant::now();
            let mut area = FxHashSet::default();
            for &(x, z) in batch {
                area.extend(neighborhood(ChunkPos::new(x, z)));
            }
            let mut area: Vec<_> = area.into_iter().collect();
            area.sort_unstable_by_key(|p| (p.z, p.x));
            self.prepare(&area, &cancel, &mut stats)?;
            stats.generation += start.elapsed();
            if cancel() {
                break;
            }
            let start = Instant::now();
            // No writer is live across this barrier. Lock each entry just
            // once in (z, x) order and share only immutable section views.
            let meshes = {
                let entries: Vec<_> = area.iter().map(|&p| self.cache.entry(p)).collect();
                let guards = lock_all(&entries);
                let mut sections = FxHashMap::default();
                for (&p, state) in area.iter().zip(&guards) {
                    let core = state
                        .core
                        .hot()
                        .ok_or_else(|| format!("missing generated chunk {p:?}"))?;
                    sections.insert(p, &core.sections);
                }
                self.pool.install(|| {
                    batch
                        .par_iter()
                        .map(|&(x, z)| {
                            let grid = neighborhood(ChunkPos::new(x, z)).map(|p| sections[&p]);
                            mesh_chunk(grid, config)
                        })
                        .collect::<Vec<_>>()
                })
            };
            stats.meshing += start.elapsed();
            for mesh in meshes {
                if cancel() {
                    break;
                }
                stats.meshes += 1;
                emit(mesh);
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_worldgen::chunkgen::{DecoBounds, DecoOrder};

    #[test]
    fn real_underground_and_frontier_reuse_match_canonical_driver() {
        let world = VanillaWorldHandle::new(20260930).unwrap();
        let t0 = Instant::now();
        let mut scene = VoxelScene::new(&world, 4).unwrap();
        let setup = t0.elapsed();
        let points = VoxelScene::disk(0, 0, 1);
        let mut min_y = f32::INFINITY;
        let mut vertices = 0;
        let cfg = Voxel3DConfig::default();
        let cold = scene
            .render(
                &points,
                cfg,
                || false,
                |mesh| {
                    vertices += mesh.opaque.len() + mesh.water.len();
                    for v in mesh.opaque.iter().chain(&mesh.water) {
                        min_y = min_y.min(v.pos[1]);
                    }
                },
            )
            .unwrap();
        assert!(
            min_y < 0.,
            "the full scene must expose real underground geometry"
        );
        assert_eq!((cold.meshes, cold.terrain, cold.decorations), (9, 81, 49));

        // Independent, serial, ordinary generator staircase. Match every block,
        // quart, carving word and post-processing mark in the whole mesh halo.
        let bounds = DecoBounds {
            x0: -3,
            z0: -3,
            x1: 3,
            z1: 3,
        };
        let reference = Arc::new(GenCache::new_with(
            world.seed,
            false,
            DecoOrder::PhaseOrdered { bounds },
        ));
        let mut driver = GenDriver::new(reference, "overworld", Some(world.data.clone()), -64, 384);
        driver.set_shape_updater(Some(Arc::new(HostShapeUpdater::new(
            "minecraft:overworld",
            world.seed,
        ))));
        for z in -2..=2 {
            for x in -2..=2 {
                let pos = ChunkPos::new(x, z);
                let expected = driver.generate(pos).unwrap().chunk.sections;
                let entry = scene.cache.entry(pos);
                let state = entry.lock.lock();
                let actual = &state.core.hot().unwrap().sections;
                for layer in 0..expected.section_count() {
                    assert_eq!(
                        expected.section(layer),
                        actual.section(layer),
                        "terrain {pos:?}:{layer}"
                    );
                    assert_eq!(
                        expected.biome_section(layer),
                        actual.biome_section(layer),
                        "biomes {pos:?}:{layer}"
                    );
                }
                assert_eq!(expected.world_surface_wg, actual.world_surface_wg);
                assert_eq!(expected.ocean_floor_wg, actual.ocean_floor_wg);
                assert_eq!(expected.post_processing, actual.post_processing);
                assert_eq!(
                    expected.carving_mask.unwrap().words(),
                    actual.carving_mask.as_ref().unwrap().words()
                );
            }
        }
        let cut = Voxel3DConfig { y_cut: -12, ..cfg };
        let recut = scene
            .render(
                &points,
                cut,
                || false,
                |m| {
                    assert!(m.opaque.iter().chain(&m.water).all(|v| v.pos[1] <= -11.));
                },
            )
            .unwrap();
        assert_eq!((recut.terrain, recut.decorations, recut.meshes), (0, 0, 9));
        let step = [(2, -1), (2, 0), (2, 1)];
        let cancelled = scene
            .render(&step, cfg, || true, |_| panic!("obsolete output"))
            .unwrap();
        assert_eq!((cancelled.terrain, cancelled.decorations), (0, 0));
        let pan = scene.render(&step, cfg, || false, |_| {}).unwrap();
        assert_eq!((pan.terrain, pan.decorations, pan.meshes), (9, 7, 3));
        eprintln!(
            "worker setup {setup:?}; 3×3 cold {cold:?}, {vertices} indexed vertices vs {} triangle-list vertices; recut {recut:?}; one step {pan:?}",
            vertices / 4 * 6
        );
    }

    #[test]
    fn salted_vanilla_and_experimental_turbo_match_canonical_driver() {
        let salt = mc_worldgen::WorldgenConfig::parse_salt("uhc-2026");
        for config in [
            mc_worldgen::WorldgenConfig::new(mc_worldgen::WorldgenProfile::Vanilla, salt),
            mc_worldgen::WorldgenConfig::new(mc_worldgen::WorldgenProfile::Turbo, 0),
        ] {
            let world = VanillaWorldHandle::new_with_config(20260930, config).unwrap();
            let mut scene = VoxelScene::new(&world, 2).unwrap();
            let points = [(0, 0)];
            scene
                .render(&points, Voxel3DConfig::default(), || false, |_| {})
                .unwrap();

            let bounds = DecoBounds { x0: -2, z0: -2, x1: 2, z1: 2 };
            let reference = Arc::new(GenCache::new_with_config(
                world.seed,
                false,
                DecoOrder::PhaseOrdered { bounds },
                config,
            ));
            let mut driver =
                GenDriver::new(reference, "overworld", Some(world.data.clone()), -64, 384);
            driver.set_shape_updater(Some(Arc::new(HostShapeUpdater::new(
                "minecraft:overworld",
                world.effective_seed,
            ))));
            let pos = ChunkPos::new(0, 0);
            let expected = driver.generate(pos).unwrap().chunk.sections;
            let entry = scene.cache.entry(pos);
            let state = entry.lock.lock();
            let actual = &state.core.hot().unwrap().sections;
            for layer in 0..expected.section_count() {
                assert_eq!(expected.section(layer), actual.section(layer), "{config:?}:{layer}");
                assert_eq!(
                    expected.biome_section(layer),
                    actual.biome_section(layer),
                    "{config:?}:biomes:{layer}"
                );
            }
        }
    }
}
