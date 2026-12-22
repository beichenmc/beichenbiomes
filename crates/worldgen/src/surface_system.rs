//! `SurfaceSystem` (`SurfaceSystem`).
//!
//! Runs the SURFACE chunk-status stage over a filled proto-chunk: the
//! per-column rule pass, the rule-independent `erodedBadlandsExtension`
//! (`SurfaceSystem`) and `frozenOceanExtension`
//! (`SurfaceSystem`) writes, clay band generation
//! (`generateBands`, `SurfaceSystem`) and `topMaterial` for the
//! carvers (`SurfaceSystem`).
//!
//! Biome lookups go through `biomeManager.getBiome` (`SurfaceSystem`)
//! over the chunk biome palette, and biome climate (`coldEnoughToSnow`,
//! `shouldMeltFrozenOceanIcebergSlightly`) through `Biome`.

use std::sync::{Arc, LazyLock};

use mc_data::block::{Block, BlockState};
use mc_random::{PositionalRandomFactory, RandomSource};

use crate::biome_source::{BiomeClimate, BiomeSource};
use crate::chunk::ProtoChunkSections;
use crate::climate::Sampler;
use crate::mth;
use crate::noise_chunk::NoiseChunk;
use crate::random_state::RandomState;
use crate::surface_rules::{CompiledSurfaceRule, Context};
use crate::synth::PerlinSimplexNoise;
use crate::synth263::NoiseStack;

/// `Biome.TEMPERATURE_NOISE` (`Biome`): `PerlinSimplexNoise(new
/// WorldgenRandom(new LegacyRandomSource(1234L)), [0])`.
static TEMPERATURE_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut RandomSource::create(1234), &[0]));
/// `Biome.FROZEN_TEMPERATURE_NOISE` (`Biome`).
static FROZEN_TEMPERATURE_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut RandomSource::create(3456), &[-2, -1, 0]));
/// `Biome.BIOME_INFO_NOISE` (`Biome`).
static BIOME_INFO_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut RandomSource::create(2345), &[0]));

fn block_by_name(name: &str) -> Block {
    Block::from_name(name).unwrap_or_else(|| panic!("unknown block {name}"))
}

/// Blocks the per-column extensions compare against, resolved once
/// (`Blocks.WATER`/`SNOW_BLOCK`/`PACKED_ICE`): `Block::from_name` is a binary
/// search and these paths run once per column.
static WATER_BLOCK: LazyLock<Block> =
    LazyLock::new(|| block_by_name("minecraft:water"));
static SNOW_BLOCK_STATE: LazyLock<BlockState> =
    LazyLock::new(|| block_by_name("minecraft:snow_block").default_state());
static PACKED_ICE_STATE: LazyLock<BlockState> =
    LazyLock::new(|| block_by_name("minecraft:packed_ice").default_state());

/// `SurfaceSystem.isStone` (`SurfaceSystem`): not air and no
/// fluid state.
pub fn is_stone(state: BlockState) -> bool {
    !state.is_air() && !state.physics().has_fluid
}

#[inline]
fn column_index(xz: usize, y: i32) -> usize {
    xz | ((y as usize & 15) << 8)
}

pub(crate) fn stone_run_bottom(chunk: &ProtoChunkSections, xz: usize, mut y: i32) -> i32 {
    let min_y = chunk.min_y;
    while y >= min_y {
        let section_y = (y - min_y) >> 4;
        let bottom = min_y + (section_y << 4);
        let section = chunk.section(section_y as usize);
        while y >= bottom {
            if !is_stone(BlockState(section[column_index(xz, y)])) {
                return y + 1;
            }
            y -= 1;
        }
    }
    // The first out-of-build-height sample at minY - 1 was air.
    min_y
}

/// `SurfaceSystem` (`SurfaceSystem`).
pub struct SurfaceSystem {
    default_block: BlockState,
    clear_unmatched_to_air: bool,
    turbo_mode: bool,
    sea_level: i32,
    /// Per-biome `Biome.ClimateSettings`, indexed by the (overlaid) synced
    /// biome id (W11: the overlay's table when the world has datapacks).
    climates: Arc<[BiomeClimate]>,
    /// `minecraft:eroded_badlands`'s (overlaid) synced id.
    eroded_badlands: u16,
    /// `minecraft:frozen_ocean`'s (overlaid) synced id.
    frozen_ocean: u16,
    /// `minecraft:deep_frozen_ocean`'s (overlaid) synced id.
    deep_frozen_ocean: u16,
    clay_bands: Vec<BlockState>,
    clay_bands_offset_noise: NoiseStack,
    badlands_pillar_noise: NoiseStack,
    badlands_pillar_roof_noise: NoiseStack,
    badlands_surface_noise: NoiseStack,
    iceberg_pillar_noise: NoiseStack,
    iceberg_pillar_roof_noise: NoiseStack,
    iceberg_surface_noise: NoiseStack,
    noise_random: PositionalRandomFactory,
    surface_noise: NoiseStack,
    surface_secondary_noise: NoiseStack,
}

impl SurfaceSystem {
    /// `SurfaceSystem` constructor (`SurfaceSystem`).
    pub fn new(rs: &mut RandomState, default_block: BlockState, sea_level: i32) -> Self {
        Self::new_with(&crate::worldgen_data::WorldgenData::vanilla(), rs, default_block, sea_level)
    }

    /// [`Self::new`] under the runtime worldgen data (W11): the overlay's
    /// climate table and biome ids.
    pub fn new_with(
        data: &crate::worldgen_data::WorldgenData,
        rs: &mut RandomState,
        default_block: BlockState,
        sea_level: i32,
    ) -> Self {
        let clay_bands_offset_noise = rs.get_or_create_noise263("minecraft:clay_bands_offset").clone();
        let mut bands_random = rs.positional.from_hash_of_id("minecraft:clay_bands");
        let clay_bands = generate_bands(&mut bands_random);
        Self {
            default_block,
            clear_unmatched_to_air: false,
            turbo_mode: false,
            sea_level,
            climates: Arc::from(data.climates()),
            eroded_badlands: data.biome_id("minecraft:eroded_badlands"),
            frozen_ocean: data.biome_id("minecraft:frozen_ocean"),
            deep_frozen_ocean: data.biome_id("minecraft:deep_frozen_ocean"),
            clay_bands,
            clay_bands_offset_noise,
            badlands_pillar_noise: rs.get_or_create_noise263("minecraft:badlands_pillar").clone(),
            badlands_pillar_roof_noise: rs
                .get_or_create_noise263("minecraft:badlands_pillar_roof")
                .clone(),
            badlands_surface_noise: rs.get_or_create_noise263("minecraft:badlands_surface").clone(),
            iceberg_pillar_noise: rs.get_or_create_noise263("minecraft:iceberg_pillar").clone(),
            iceberg_pillar_roof_noise: rs
                .get_or_create_noise263("minecraft:iceberg_pillar_roof")
                .clone(),
            iceberg_surface_noise: rs.get_or_create_noise263("minecraft:iceberg_surface").clone(),
            noise_random: rs.positional,
            surface_noise: rs.get_or_create_noise263("minecraft:surface").clone(),
            surface_secondary_noise: rs.get_or_create_noise263("minecraft:surface_secondary").clone(),
        }
    }

    pub fn get_sea_level(&self) -> i32 {
        self.sea_level
    }

    /// Enable 26.4 behavior where solid noise cells unmatched by `material_rule`
    /// clear to `BlockState::AIR` (since `noise_settings.default_block` was removed).
    pub fn with_clear_unmatched_to_air(mut self, clear: bool) -> Self {
        self.clear_unmatched_to_air = clear;
        self
    }

    /// Enable `beichen:vanilla_turbo` surface fast paths: direct quart biome reads
    /// (skipping 3D Voronoi neighbor chunk lookups) and dropping copper noodle veins
    /// while keeping giant iron noodle veins and all surface/biome visuals intact.
    pub fn with_turbo(mut self, turbo: bool) -> Self {
        self.turbo_mode = turbo;
        self
    }

    #[inline(always)]
    pub fn is_turbo(&self) -> bool {
        self.turbo_mode
    }

    /// `SurfaceSystem.buildSurface` (`SurfaceSystem`).
    ///
    /// `biome_source` + `sampler` + the world seed stand in for vanilla's
    /// `BiomeManager` (see [`Context::biome_at`]).
    pub fn build_surface(
        &self,
        seed: i64,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        use_legacy_random: bool,
        chunk: &mut ProtoChunkSections,
        noise_chunk: &mut NoiseChunk,
        compiled: &mut CompiledSurfaceRule,
        biome_cache: &mut crate::chunk::BiomePaletteCache,
    ) {
        let min_block_x = chunk.chunk_x << 4;
        let min_block_z = chunk.chunk_z << 4;
        let end_y = chunk.min_y;
        let last_y = end_y + (chunk.section_count() as i32 * 16) - 1;
        // `WorldGenerationContext(generator, heightAccessor)`: `minY =
        // max(level.getMinY(), generator.getMinY())`, `height =
        // min(level.getHeight(), generator.getGenDepth())`
        // (`WorldGenerationContext`) — for the nether/end the noise
        // settings cap it at 0..128 under a 0..256 level.
        let gen_min_y = chunk.gen_min_y;
        let gen_height = chunk.gen_depth;
        let zoom_seed = crate::biome_manager::obfuscate_seed(seed);
        let eroded_badlands = self.eroded_badlands;
        let frozen_ocean = self.frozen_ocean;
        let deep_frozen_ocean = self.deep_frozen_ocean;

        let (rule, samples, uniform_cells_buf) = compiled.start_pass_with_buf(chunk);
        let mut ctx = Context::new(
            self,
            chunk,
            noise_chunk,
            biome_source,
            sampler,
            zoom_seed,
            gen_min_y,
            gen_height,
            biome_cache,
            samples,
        );
        ctx.install_uniform_cells_buf(std::mem::take(uniform_cells_buf));
        let (present_biomes, single_biome) = ctx.enable_uniform_biomes();
        rule.specialize_for_biomes(present_biomes, single_biome);

        // `EG7`: batch-evaluate all 256 (16×16) columns of `surface_noise` (and
        // `surface_secondary_noise` when referenced by any live surface rule in this chunk)
        // via 16-wide AVX-512 / 8-wide AVX2 `get_xz_batch`, indexed by `col = (z << 4) | x`.
        let mut xs_256 = [0.0f64; 256];
        let mut zs_256 = [0.0f64; 256];
        let mut surf_noise_256 = [0.0f32; 256];
        for z in 0..16usize {
            let bz = (min_block_z + z as i32) as f64;
            let row = z << 4;
            for x in 0..16usize {
                let idx = row | x;
                xs_256[idx] = (min_block_x + x as i32) as f64;
                zs_256[idx] = bz;
            }
        }
        self.surface_noise
            .get_xz_batch(&xs_256, 0.0, &zs_256, &mut surf_noise_256);

        let batch_sec = rule.uses_surface_secondary();
        let mut surf_sec_256 = [0.0f32; 256];
        if batch_sec {
            self.surface_secondary_noise
                .get_xz_batch(&xs_256, 0.0, &zs_256, &mut surf_sec_256);
        }
        let surface_2d_slot = rule.surface_2d_noise_slot();

        let biome_present = |id: u16| -> bool {
            let Some(mask) = present_biomes else {
                return true;
            };
            let bi = id as usize;
            bi >= 256 || (mask[bi >> 6] & (1u64 << (bi & 63))) != 0
        };
        let chunk_has_eroded_badlands = biome_present(eroded_badlands);
        let chunk_has_frozen_ocean =
            biome_present(frozen_ocean) || biome_present(deep_frozen_ocean);
        let need_surface_biome = chunk_has_eroded_badlands || chunk_has_frozen_ocean;

        let default_block = self.default_block;
        let default_raw = default_block.0;
        let default_is_stone = is_stone(default_block);
        let clear_unmatched = self.clear_unmatched_to_air;
        let ow_fast = rule.has_overworld_underground_fast();
        let turbo_mode = self.turbo_mode;
        // Pre-query chunk-wide vein presence once per chunk (100% bit-exact):
        // in `VanillaTurbo`, copper noodle veins are disabled while iron noodle veins remain intact.
        let (chunk_has_copper, chunk_has_iron) = if ow_fast && default_is_stone {
            rule.overworld_chunk_vein_presence(turbo_mode)
        } else {
            (true, true)
        };
        let deep_stone_extra = if ow_fast && default_is_stone {
            rule.overworld_deep_stone_skip_extra(clear_unmatched, default_block)
        } else {
            None
        };
        let deep_stone_y_floor = if deep_stone_extra.is_some() {
            rule.overworld_deep_stone_y_floor(chunk_has_copper)
        } else {
            i32::MAX
        };

        // Precompute `surface_depth[col]` and (when Overworld fast-path applies) `col_msl[col]`.
        // On vein-free non-eroded-badlands chunks (~85% of Overworld), bulk-process every section
        // strictly below `min_msl` in contiguous `&mut [u16]` slice order (AVX2 16×u16/cycle).
        let mut depth_256 = [0i32; 256];
        for z in 0..16i32 {
            let bz = min_block_z + z;
            let row = (z as usize) << 4;
            for x in 0..16i32 {
                let col = row | (x as usize);
                let bx = min_block_x + x;
                let depth_noise = surf_noise_256[col] as f64;
                let mut depth_rng = self.noise_random.at(bx, 0, bz);
                depth_256[col] = (depth_noise * 2.75 + 3.0 + depth_rng.next_double() * 0.25) as i32;
            }
        }
        let mut col_msl_256 = [i32::MIN; 256];
        let mut bulk_stop_y = end_y;
        let mut bulk_covers_all_underground = false;
        if ow_fast && default_is_stone {
            let mut min_msl = i32::MAX;
            for z in 0..16i32 {
                let bz = min_block_z + z;
                let row = (z as usize) << 4;
                for x in 0..16i32 {
                    let col = row | (x as usize);
                    let prelim = ctx.noise_chunk.chunk_surface_level(min_block_x + x, bz);
                    let msl = mth::floor_f32(prelim) + depth_256[col] - 8;
                    col_msl_256[col] = msl;
                    if msl < min_msl {
                        min_msl = msl;
                    }
                }
            }
            if !chunk_has_copper && !chunk_has_iron && !chunk_has_eroded_badlands {
                let (done_y, all_done) = rule.apply_overworld_underground_bulk(
                    ctx.chunk,
                    min_msl,
                    end_y,
                    default_block,
                    clear_unmatched,
                );
                bulk_stop_y = done_y;
                bulk_covers_all_underground = all_done;
            }
        }

        for x in 0..16i32 {
            let block_x = min_block_x + x;
            for z in 0..16i32 {
                let block_z = min_block_z + z;
                let col = (x + z * 16) as usize;
                // `ChunkAccess.getHeight` = `getFirstAvailable - 1`
                // (`ChunkAccess`), so `getHeight + 1` equals our
                // stored `world_surface_wg` exactly — no extra `+1`.
                let starting_height = ctx.chunk.world_surface_wg[col];
                let (surface_biome, is_eroded_badlands) = if need_surface_biome {
                    let biome_y = if use_legacy_random { 0 } else { starting_height };
                    let sb = ctx.biome_at(block_x, biome_y, block_z);
                    let eb = sb == eroded_badlands;
                    if eb {
                        ctx.system.eroded_badlands_extension(
                            ctx.chunk,
                            block_x,
                            block_z,
                            starting_height,
                        );
                    }
                    (sb, eb)
                } else {
                    (u16::MAX, false)
                };

                let height = if is_eroded_badlands {
                    ctx.chunk.world_surface_wg[col]
                } else {
                    starting_height
                };
                let surface_depth = depth_256[col];
                ctx.update_xz_with_precomputed(
                    block_x,
                    block_z,
                    surface_depth,
                    surf_noise_256[col] as f64,
                    surface_2d_slot,
                    batch_sec.then(|| surf_sec_256[col] as f64),
                );
                ctx.reset_ceiling_run(col);
                let col_msl = col_msl_256[col];
                let deep_stone_limit = if !is_eroded_badlands {
                    deep_stone_extra.map(|extra| 1 + surface_depth.max(0) + extra)
                } else {
                    None
                };
                let mut stone_above_depth = 0;
                let mut water_height = i32::MIN;
                // Only the initial out-of-bounds air (if firstAvailable is
                // above the top section) is skipped; both counters start empty.
                let mut y = height.min(last_y);
                let mut section_y = (y - end_y) >> 4;
                'col_y: while y >= end_y {
                    let bottom = end_y + (section_y << 4);
                    while y >= bottom {
                        // Once strictly below `min_surface_level`, `y` decreases monotonically
                        // to `end_y` and `OverworldUndergroundFast` takes over the entire column tail (`EG6`).
                        if ow_fast && default_is_stone && y < col_msl {
                            if !bulk_covers_all_underground {
                                rule.apply_overworld_underground_column_tail(
                                    &mut ctx,
                                    col,
                                    y,
                                    end_y,
                                    bulk_stop_y,
                                    default_block,
                                    clear_unmatched,
                                    !is_eroded_badlands,
                                    chunk_has_copper,
                                    chunk_has_iron,
                                );
                            }
                            break 'col_y;
                        }
                        // Don't hold the section borrow across a rule: it
                        // may read the chunk and update this block in place.
                        let old = BlockState(ctx.chunk.section(section_y as usize)[column_index(col, y)]);
                        if default_is_stone && old == default_block {
                            stone_above_depth += 1;
                            // Sound deep-stone skip above `min_surface_level`: once deeper than every
                            // reachable `StoneDepth` surface rule in this chunk and strictly above
                            // deepslate/veins, solid `default_block` is a guaranteed no-op until the
                            // next air/fluid block (cave) or `y < col_msl` / `deep_stone_y_floor`.
                            if let Some(limit) = deep_stone_limit {
                                if stone_above_depth > limit && y >= deep_stone_y_floor {
                                    let sec = ctx.chunk.section(section_y as usize);
                                    let stop_y = bottom.max(col_msl).max(deep_stone_y_floor);
                                    y -= 1;
                                    while y >= stop_y && sec[column_index(col, y)] == default_raw {
                                        stone_above_depth += 1;
                                        y -= 1;
                                    }
                                    continue;
                                }
                            }
                            ctx.update_y_lazy(stone_above_depth, water_height, y);
                            let applied = if ow_fast {
                                rule.try_apply_overworld_above_msl(
                                    &mut ctx,
                                    chunk_has_copper,
                                    chunk_has_iron,
                                )
                            } else {
                                rule.try_apply(&mut ctx)
                            };
                            if let Some(state) = applied {
                                if state != old {
                                    ctx.chunk.set_column_block(block_x, y, block_z, state);
                                }
                            } else if clear_unmatched {
                                ctx.chunk.set_column_block(block_x, y, block_z, BlockState::AIR);
                            }
                        } else if old.is_air() {
                            stone_above_depth = 0;
                            water_height = i32::MIN;
                            ctx.invalidate_ceiling_run();
                        } else if old.physics().has_fluid {
                            if water_height == i32::MIN {
                                water_height = y + 1;
                            }
                            ctx.invalidate_ceiling_run();
                        } else {
                            stone_above_depth += 1;
                            ctx.update_y_lazy(stone_above_depth, water_height, y);
                            let applied = if ow_fast && default_is_stone {
                                rule.try_apply_overworld_above_msl(
                                    &mut ctx,
                                    chunk_has_copper,
                                    chunk_has_iron,
                                )
                            } else {
                                rule.try_apply(&mut ctx)
                            };
                            if let Some(state) = applied {
                                if state != old {
                                    ctx.chunk.set_column_block(block_x, y, block_z, state);
                                }
                            } else if clear_unmatched {
                                ctx.chunk.set_column_block(block_x, y, block_z, BlockState::AIR);
                            }
                        }
                        y -= 1;
                    }
                    section_y -= 1;
                }

                if chunk_has_frozen_ocean
                    && (surface_biome == frozen_ocean || surface_biome == deep_frozen_ocean)
                {
                    let min_surface_level = ctx.get_min_surface_level();
                    ctx.system.frozen_ocean_extension(
                        min_surface_level,
                        surface_biome,
                        ctx.chunk,
                        block_x,
                        block_z,
                        starting_height,
                    );
                }
            }
        }
        *uniform_cells_buf = ctx.take_uniform_cells_buf();
    }

    /// `SurfaceSystem.getSurfaceDepth` (`SurfaceSystem`).
    pub fn get_surface_depth(&self, block_x: i32, block_z: i32) -> i32 {
        // `Noise.get` returns float (`Noise`); `MaterialSystem` widens it to double.
        let noise_value = self.surface_noise.get(block_x as f64, 0.0, block_z as f64) as f64;
        let mut random = self.noise_random.at(block_x, 0, block_z);
        (noise_value * 2.75 + 3.0 + random.next_double() * 0.25) as i32
    }

    /// `SurfaceSystem.getSurfaceSecondary` (`SurfaceSystem`).
    pub fn get_surface_secondary(&self, block_x: i32, block_z: i32) -> f64 {
        self.surface_secondary_noise.get(block_x as f64, 0.0, block_z as f64) as f64
    }

    /// `SurfaceSystem.erodedBadlandsExtension` (`SurfaceSystem`).
    fn eroded_badlands_extension(
        &self,
        chunk: &mut ProtoChunkSections,
        block_x: i32,
        block_z: i32,
        height: i32,
    ) {
        let pillar_buffer = (self
            .badlands_surface_noise
            .get(block_x as f64, 0.0, block_z as f64) as f64
            * 8.25)
            .abs()
            .min(
                self.badlands_pillar_noise
                    .get(block_x as f64 * 0.2, 0.0, block_z as f64 * 0.2) as f64
                    * 15.0,
            );
        if pillar_buffer <= 0.0 {
            return;
        }
        let pillar_floor = (self
            .badlands_pillar_roof_noise
            .get(block_x as f64 * 0.75, 0.0, block_z as f64 * 0.75) as f64
            * 1.5)
            .abs();
        let extension_top =
            64.0 + (pillar_buffer * pillar_buffer * 2.5).min((pillar_floor * 50.0).ceil() + 24.0);
        let start_y = mth::floor(extension_top);
        if height > start_y {
            return;
        }
        let water = *WATER_BLOCK;
        let lx = (block_x & 15) as usize;
        let lz = (block_z & 15) as usize;
        let mut y = start_y;
        while y >= chunk.min_y {
            let old_state = chunk.get(lx, y, lz);
            if old_state.block() == self.default_block.block() {
                break;
            }
            if old_state.block() == water {
                return;
            }
            y -= 1;
        }

        let mut y = start_y;
        while y >= chunk.min_y && chunk.get(lx, y, lz).is_air() {
            chunk.set_column_block(block_x, y, block_z, self.default_block);
            y -= 1;
        }
    }

    /// `SurfaceSystem.frozenOceanExtension` (`SurfaceSystem`).
    fn frozen_ocean_extension(
        &self,
        min_surface_level: i32,
        surface_biome: u16,
        chunk: &mut ProtoChunkSections,
        block_x: i32,
        block_z: i32,
        height: i32,
    ) {
        let iceberg = (self
            .iceberg_surface_noise
            .get(block_x as f64, 0.0, block_z as f64) as f64
            * 8.25)
            .abs()
            .min(
                self.iceberg_pillar_noise
                    .get(block_x as f64 * 1.28, 0.0, block_z as f64 * 1.28) as f64
                    * 15.0,
            );
        if iceberg <= 1.8 {
            return;
        }
        let iceberg_roof = (self
            .iceberg_pillar_roof_noise
            .get(block_x as f64 * 1.17, 0.0, block_z as f64 * 1.17) as f64
            * 1.5)
            .abs();
        let mut top = (iceberg * iceberg * 1.2).min((iceberg_roof * 40.0).ceil() + 14.0);
        if self.should_melt_frozen_ocean_iceberg_slightly(surface_biome, block_x, block_z) {
            top -= 2.0;
        }

        let extension_bottom;
        if top > 2.0 {
            extension_bottom = self.sea_level as f64 - top - 7.0;
            top += self.sea_level as f64;
        } else {
            top = 0.0;
            extension_bottom = 0.0;
        }
        let extension_top = top;

        let mut random = self.noise_random.at(block_x, 0, block_z);
        let max_snow_depth = 2 + random.next_int_bound(4);
        let min_snow_height = self.sea_level + 18 + random.next_int_bound(10);
        let mut snow_depth = 0;

        let snow_block = *SNOW_BLOCK_STATE;
        let packed_ice = *PACKED_ICE_STATE;
        let water = *WATER_BLOCK;

        let lx = (block_x & 15) as usize;
        let lz = (block_z & 15) as usize;
        let mut y = height.max(extension_top as i32 + 1);
        while y >= min_surface_level {
            let state = chunk.get(lx, y, lz);
            let is_water = state.block() == water;
            let fill = (state.is_air() && y < extension_top as i32 && random.next_double() > 0.01)
                || (is_water
                    && y > extension_bottom as i32
                    && y < self.sea_level
                    && extension_bottom != 0.0
                    && random.next_double() > 0.15);
            if fill {
                if snow_depth <= max_snow_depth && y > min_snow_height {
                    chunk.set_column_block(block_x, y, block_z, snow_block);
                    snow_depth += 1;
                } else {
                    chunk.set_column_block(block_x, y, block_z, packed_ice);
                }
            }
            y -= 1;
        }
    }

    /// `SurfaceSystem.getBand` (`SurfaceSystem`).
    pub fn get_band(&self, world_x: i32, y: i32, world_z: i32) -> BlockState {
        // `(int)Math.round(x)` = `floor(x + 0.5)` (`Math.round`), not Rust's
        // half-away-from-zero `f64::round`.
        let offset = mth::floor(
            self.clay_bands_offset_noise
                .get(world_x as f64, 0.0, world_z as f64) as f64
                * 4.0
                + 0.5,
        );
        let index =
            (y + offset + self.clay_bands.len() as i32).rem_euclid(self.clay_bands.len() as i32);
        self.clay_bands[index as usize]
    }

    /// `SurfaceSystem.topMaterial` (`SurfaceSystem`) — used by
    /// the carvers (W6) and by `NoiseBasedChunkGenerator.getBaseColumn`.
    #[allow(clippy::too_many_arguments)]
    pub fn top_material(
        &self,
        rs: &mut RandomState,
        biome_source: &BiomeSource,
        sampler: &Sampler,
        chunk: &mut ProtoChunkSections,
        noise_chunk: &mut NoiseChunk,
        compiled: &mut CompiledSurfaceRule,
        block_x: i32,
        block_y: i32,
        block_z: i32,
        under_fluid: bool,
        biome_cache: &mut crate::chunk::BiomePaletteCache,
    ) -> Option<BlockState> {
        let zoom_seed = crate::biome_manager::obfuscate_seed(rs.seed);
        // `CarvingContext`'s `WorldGenerationContext` (`CarvingContext`)
        // is the generator's extent, i.e. the noise settings band.
        let gen_min_y = chunk.gen_min_y;
        let gen_height = chunk.gen_depth;
        // `MaterialSystem.topMaterial` (`MaterialSystem`, 26.3) compiles
        // a rule evaluator per call, so every memo in it starts cold. The caller's
        // already-compiled tree computes the same values — noise samplers are pure
        // functions of position and seed, and the sampler corner caches key on
        // positions — so reuse only needs each call to start as cold as vanilla's
        // fresh evaluator does: `start_pass` resets the condition memos, noise
        // samples and corner grids.
        let (rule, samples) = compiled.start_pass(chunk);
        let mut ctx = Context::new(
            self,
            chunk,
            noise_chunk,
            biome_source,
            sampler,
            zoom_seed,
            gen_min_y,
            gen_height,
            biome_cache,
            samples,
        );
        ctx.update_xz(block_x, block_z);
        ctx.update_y(1, 1, if under_fluid { block_y + 1 } else { i32::MIN }, block_y);
        rule.try_apply(&mut ctx)
    }

    /// `Biome.coldEnoughToSnow` (`Biome`) at the position.
    pub fn cold_enough_to_snow(&self, biome: u16, x: i32, y: i32, z: i32) -> bool {
        !(self.get_temperature(biome, x, y, z) >= 0.15)
    }

    /// `Biome.shouldMeltFrozenOceanIcebergSlightly` (`Biome`).
    pub fn should_melt_frozen_ocean_iceberg_slightly(&self, biome: u16, x: i32, z: i32) -> bool {
        self.get_temperature(biome, x, self.sea_level, z) > 0.1
    }

    /// `Biome.getTemperature` + `getHeightAdjustedTemperature`
    /// (`Biome`); the per-biome cache is a pure-function
    /// cache and is omitted.
    fn get_temperature(&self, biome: u16, x: i32, y: i32, z: i32) -> f32 {
        let adjusted_temperature = self.get_base_temperature(biome, x, y, z);
        let snow_level = self.sea_level + 17;
        if y > snow_level {
            let v = (TEMPERATURE_NOISE.get_value(
                (x as f32 / 8.0) as f64,
                (z as f32 / 8.0) as f64,
                false,
            ) * 8.0) as f32;
            adjusted_temperature - (v + (y - snow_level) as f32) * 0.05 / 40.0
        } else {
            adjusted_temperature
        }
    }

    /// `Biome.getBaseTemperature` + `TemperatureModifier.modifyTemperature`
    /// (`Biome`, `Biome`).
    fn get_base_temperature(&self, biome: u16, x: i32, y: i32, z: i32) -> f32 {
        let _ = y;
        let climate = self.climates[biome as usize];
        let base = climate.temperature;
        if !climate.frozen {
            return base;
        }
        let ground_value_large_variation =
            FROZEN_TEMPERATURE_NOISE.get_value(x as f64 * 0.05, z as f64 * 0.05, false) * 7.0;
        let ground_value_edge_variation =
            BIOME_INFO_NOISE.get_value(x as f64 * 0.2, z as f64 * 0.2, false);
        let ice_patches = ground_value_large_variation + ground_value_edge_variation;
        if ice_patches < 0.3 {
            let ground_value_small_variation =
                BIOME_INFO_NOISE.get_value(x as f64 * 0.09, z as f64 * 0.09, false);
            if ground_value_small_variation < 0.8 {
                return 0.2;
            }
        }
        base
    }
}

/// `RandomSource.nextIntBetweenInclusive` (`RandomSource`).
fn next_int_between_inclusive(random: &mut RandomSource, min: i32, max: i32) -> i32 {
    random.next_int_bound(max - min + 1) + min
}

/// `SurfaceSystem.generateBands` (`SurfaceSystem`).
fn generate_bands(random: &mut RandomSource) -> Vec<BlockState> {
    let terracotta = block_by_name("minecraft:terracotta").default_state();
    let orange_terracotta = block_by_name("minecraft:orange_terracotta").default_state();
    let yellow_terracotta = block_by_name("minecraft:yellow_terracotta").default_state();
    let brown_terracotta = block_by_name("minecraft:brown_terracotta").default_state();
    let red_terracotta = block_by_name("minecraft:red_terracotta").default_state();
    let white_terracotta = block_by_name("minecraft:white_terracotta").default_state();
    let light_gray_terracotta = block_by_name("minecraft:light_gray_terracotta").default_state();

    let mut clay_bands = vec![terracotta; 192];
    // `for (int i = 0; i < length; i++) { i += nextInt(5) + 1; ... }` — the
    // loop's own increment runs after the body.
    let mut i = 0i32;
    while (i as usize) < clay_bands.len() {
        i += random.next_int_bound(5) + 1;
        if (i as usize) < clay_bands.len() {
            clay_bands[i as usize] = orange_terracotta;
        }
        i += 1;
    }

    make_bands(random, &mut clay_bands, 1, yellow_terracotta);
    make_bands(random, &mut clay_bands, 2, brown_terracotta);
    make_bands(random, &mut clay_bands, 1, red_terracotta);
    let white_band_count = next_int_between_inclusive(random, 9, 15);
    let mut i = 0;
    let mut start = 0i32;
    while i < white_band_count && (start as usize) < clay_bands.len() {
        clay_bands[start as usize] = white_terracotta;
        if start - 1 > 0 && random.next_boolean() {
            clay_bands[(start - 1) as usize] = light_gray_terracotta;
        }
        if (start as usize) + 1 < clay_bands.len() && random.next_boolean() {
            clay_bands[(start + 1) as usize] = light_gray_terracotta;
        }
        i += 1;
        start += random.next_int_bound(16) + 4;
    }
    clay_bands
}

/// `SurfaceSystem.makeBands` (`SurfaceSystem`).
fn make_bands(
    random: &mut RandomSource,
    clay_bands: &mut [BlockState],
    base_width: i32,
    state: BlockState,
) {
    let band_count = next_int_between_inclusive(random, 6, 15);
    for _ in 0..band_count {
        let width = base_width + random.next_int_bound(3);
        let start = random.next_int_bound(clay_bands.len() as i32);
        let mut p = 0;
        while (start + p) < clay_bands.len() as i32 && p < width {
            clay_bands[(start + p) as usize] = state;
            p += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stone_run_lookahead_matches_point_reads_across_sections() {
        let stone = block_by_name("minecraft:stone").default_state();
        for min_y in [-64, -63] {
            let mut chunk = ProtoChunkSections::new(min_y, 48, -1, 1);
            for y in min_y..min_y + 48 {
                chunk.set(7, y, 10, stone);
            }
            chunk.set(7, min_y + 14, 10, WATER_BLOCK.default_state());
            chunk.set(7, min_y + 29, 10, BlockState::AIR);
            for y in min_y - 1..min_y + 48 {
                let expected = (min_y - 1..=y).rev()
                    .find(|&yy| !is_stone(chunk.get(7, yy, 10))).unwrap() + 1;
                assert_eq!(stone_run_bottom(&chunk, 10 * 16 + 7, y), expected, "{min_y} {y}");
            }
        }
    }

    /// Item-1 regression (bit-identity of the shared compiled rule):
    /// `top_material` with the driver's reused `CompiledSurfaceRule` returns
    /// exactly what a fresh `rule_source.apply` compilation returns at the
    /// same position — vanilla compiles a fresh evaluator per `topMaterial`
    /// call (`MaterialSystem`), so reuse may only drop the cloning
    /// cost, never change a result. Before the fix every call recompiled;
    /// this test pins the semantics the reuse relies on across a strip of
    /// positions spanning stone, dirt, water and air-adjacent blocks.
    #[test]
    fn top_material_reused_compiled_rule_matches_fresh_compile() {
        use crate::surface_rules::parse_rule_source_with;
        let mut rs = RandomState::create("minecraft:overworld", 20260930);
        let data = crate::worldgen_data::WorldgenData::vanilla();
        let rule_source = parse_rule_source_with(&data, &rs.settings_json()["material_rule"])
            .expect("embedded material rule parses");
        let biome_source = crate::biome_source::BiomeSource::from_preset("overworld");
        let mut biome_cache = crate::chunk::BiomePaletteCache::new();
        let mut chunk = crate::chunk::generate_to_surface(
            &mut rs, 0, 0, &biome_source, &mut biome_cache, -64, 384, &rule_source, None,
        );
        let settings = crate::chunk::noise_settings_for(&rs);
        let mut noise = crate::chunk::noise_chunk_for(&rs, &settings, 0, 0, None);
        let sampler = crate::climate::Sampler::from_router(rs.router());
        let system = SurfaceSystem::new(&mut rs, settings.default_block, settings.sea_level);

        let mut reused = rule_source.apply(chunk.gen_min_y, chunk.gen_depth, settings.sea_level, &mut rs);
        let mut positions = 0;
        let mut rewritten = 0;
        for x in 0..16 {
            for z in 0..16 {
                for y in (0..90).step_by(7) {
                    for under_fluid in [false, true] {
                        let fresh_result = {
                            let mut fresh =
                                rule_source.apply(chunk.gen_min_y, chunk.gen_depth, settings.sea_level, &mut rs);
                            system.top_material(
                                &mut rs, &biome_source, &sampler, &mut chunk, &mut noise,
                                &mut fresh, x, y, z, under_fluid, &mut biome_cache,
                            )
                        };
                        let reused_result = system.top_material(
                            &mut rs, &biome_source, &sampler, &mut chunk, &mut noise,
                            &mut reused, x, y, z, under_fluid, &mut biome_cache,
                        );
                        assert_eq!(
                            reused_result.map(|s| s.0),
                            fresh_result.map(|s| s.0),
                            "reused compiled rule diverges at ({x}, {y}, {z}) under_fluid={under_fluid}"
                        );
                        positions += 1;
                        rewritten += usize::from(fresh_result.is_some());
                    }
                }
            }
        }
        assert!(positions > 100 && rewritten > 0, "the strip must actually exercise rules: {positions} positions, {rewritten} rewrites");
    }
}
