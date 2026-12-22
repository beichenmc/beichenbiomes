//! `feature/GeodeFeature` + `configurations/GeodeConfiguration`
//! (`GeodeBlockSettings`, `GeodeLayerSettings`, `GeodeCrackSettings`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{state_from_json, BlockSet, FluidState};
use crate::feature::providers::IntProvider;
use crate::feature::states::BlockStateProvider;
use crate::feature::{Direction, FeaturePlaceContext, PosExt};
use crate::synth263::NormalNoise;

/// `GeodeBlockSettings` (`GeodeBlockSettings`).
#[derive(Clone, Debug)]
pub struct GeodeBlockSettings {
    pub filling_provider: BlockStateProvider,
    pub inner_layer_provider: BlockStateProvider,
    pub alternate_inner_layer_provider: BlockStateProvider,
    pub middle_layer_provider: BlockStateProvider,
    pub outer_layer_provider: BlockStateProvider,
    pub inner_placements: Vec<BlockState>,
    pub cannot_replace: BlockSet,
    pub invalid_blocks: BlockSet,
}

/// `GeodeLayerSettings` (`GeodeLayerSettings`).
#[derive(Clone, Debug)]
pub struct GeodeLayerSettings {
    pub filling: f64,
    pub inner_layer: f64,
    pub middle_layer: f64,
    pub outer_layer: f64,
}

/// `GeodeCrackSettings` (`GeodeCrackSettings`).
#[derive(Clone, Debug)]
pub struct GeodeCrackSettings {
    pub generate_crack_chance: f64,
    pub base_crack_size: f64,
    pub crack_point_offset: i32,
}

/// `GeodeConfiguration` (`GeodeConfiguration`).
#[derive(Clone, Debug)]
pub struct GeodeConfiguration {
    pub geode_block_settings: GeodeBlockSettings,
    pub geode_layer_settings: GeodeLayerSettings,
    pub geode_crack_settings: GeodeCrackSettings,
    pub use_potential_placements_chance: f64,
    pub use_alternate_layer0_chance: f64,
    pub placements_require_layer0_alternate: bool,
    pub outer_wall_distance: IntProvider,
    pub distribution_points: IntProvider,
    pub point_offset: IntProvider,
    pub min_gen_offset: i32,
    pub max_gen_offset: i32,
    pub noise_multiplier: f64,
    pub invalid_blocks_threshold: i32,
}

impl GeodeConfiguration {
    /// `GeodeConfiguration.CODEC` (`GeodeConfiguration`).
    pub fn parse(v: &Value) -> GeodeConfiguration {
        let blocks = &v["blocks"];
        let layers = &v["layers"];
        let crack = &v["crack"];
        GeodeConfiguration {
            geode_block_settings: GeodeBlockSettings {
                filling_provider: BlockStateProvider::parse(&blocks["filling_provider"]),
                inner_layer_provider: BlockStateProvider::parse(&blocks["inner_layer_provider"]),
                alternate_inner_layer_provider: BlockStateProvider::parse(
                    &blocks["alternate_inner_layer_provider"],
                ),
                middle_layer_provider: BlockStateProvider::parse(&blocks["middle_layer_provider"]),
                outer_layer_provider: BlockStateProvider::parse(&blocks["outer_layer_provider"]),
                inner_placements: blocks["inner_placements"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(state_from_json)
                    .collect(),
                cannot_replace: BlockSet::parse(&blocks["cannot_replace"]),
                invalid_blocks: BlockSet::parse(&blocks["invalid_blocks"]),
            },
            // `GeodeLayerSettings.CODEC` (`GeodeLayerSettings`): every layer
            // is optional; 26.2 omits defaulted values from the generated JSON.
            geode_layer_settings: GeodeLayerSettings {
                filling: layers["filling"].as_f64().unwrap_or(1.7),
                inner_layer: layers["inner_layer"].as_f64().unwrap_or(2.2),
                middle_layer: layers["middle_layer"].as_f64().unwrap_or(3.2),
                outer_layer: layers["outer_layer"].as_f64().unwrap_or(4.2),
            },
            // `GeodeCrackSettings.CODEC` (`GeodeCrackSettings`): the crack
            // fields are optional too.
            geode_crack_settings: GeodeCrackSettings {
                generate_crack_chance: crack["generate_crack_chance"].as_f64().unwrap_or(1.0),
                base_crack_size: crack["base_crack_size"].as_f64().unwrap_or(2.0),
                crack_point_offset: crack["crack_point_offset"].as_i64().unwrap_or(2) as i32,
            },
            use_potential_placements_chance: v["use_potential_placements_chance"]
                .as_f64()
                .unwrap_or(0.35),
            use_alternate_layer0_chance: v["use_alternate_layer0_chance"]
                .as_f64()
                .unwrap_or(0.0),
            placements_require_layer0_alternate: v["placements_require_layer0_alternate"]
                .as_bool()
                .unwrap_or(true),
            outer_wall_distance: v
                .get("outer_wall_distance")
                .map(IntProvider::parse)
                .unwrap_or(IntProvider::Uniform { min: 4, max: 5 }),
            distribution_points: v
                .get("distribution_points")
                .map(IntProvider::parse)
                .unwrap_or(IntProvider::Uniform { min: 3, max: 4 }),
            point_offset: v
                .get("point_offset")
                .map(IntProvider::parse)
                .unwrap_or(IntProvider::Uniform { min: 1, max: 2 }),
            min_gen_offset: v["min_gen_offset"].as_i64().unwrap_or(-16) as i32,
            max_gen_offset: v["max_gen_offset"].as_i64().unwrap_or(16) as i32,
            noise_multiplier: v["noise_multiplier"].as_f64().unwrap_or(0.05),
            invalid_blocks_threshold: v["invalid_blocks_threshold"].as_i64().unwrap() as i32,
        }
    }
}

/// Thread-local cache for the world-seed-only geode `NormalNoise` (`-4, &[1.0]`).
/// Reusing this immutable `NoiseStack` across all `place_geode` calls eliminates
/// 324+ full Perlin table builds per tile with 100% bit-exact parity.
fn with_geode_noise<R>(seed: i64, f: impl FnOnce(&crate::synth263::NoiseStack) -> R) -> R {
    thread_local! {
        static CACHE: std::cell::RefCell<Option<(i64, crate::synth263::NoiseStack)>> =
            const { std::cell::RefCell::new(None) };
    }
    CACHE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let needs_rebuild = match slot.as_ref() {
            Some((s, _)) => *s != seed,
            None => true,
        };
        if needs_rebuild {
            let mut random1 = mc_random::RandomSource::create(seed);
            let stack =
                NormalNoise::new(NormalNoise::parity_parameters(-4, &[1.0])).create(&mut random1);
            *slot = Some((seed, stack));
        }
        f(&slot.as_ref().unwrap().1)
    })
}

/// `GeodeFeature.place` (`GeodeFeature`).
pub fn place_geode(ctx: &mut FeaturePlaceContext, config: &GeodeConfiguration) -> bool {
    let origin = ctx.origin;
    let min_gen_offset = config.min_gen_offset;
    let max_gen_offset = config.max_gen_offset;
    let mut points: Vec<(BlockPos, i32)> = Vec::new();
    let num_points = config.distribution_points.sample(ctx.random);
    let mut crack_points: Vec<BlockPos> = Vec::new();
    let crack_size_adjustment = num_points as f64 / config.outer_wall_distance.max_inclusive() as f64;
    let layer_settings = &config.geode_layer_settings;
    let block_settings = &config.geode_block_settings;
    let crack_settings = &config.geode_crack_settings;
    let inner_air = 1.0 / libm::sqrt(layer_settings.filling);
    let innermost_block_layer = 1.0 / libm::sqrt(layer_settings.inner_layer + crack_size_adjustment);
    let inner_crust = 1.0 / libm::sqrt(layer_settings.middle_layer + crack_size_adjustment);
    let outer_crust = 1.0 / libm::sqrt(layer_settings.outer_layer + crack_size_adjustment);
    let crack_size = 1.0
        / libm::sqrt(
            crack_settings.base_crack_size
                + ctx.random.next_double() / 2.0
                + if num_points > 3 { crack_size_adjustment } else { 0.0 },
        );
    // `random.nextFloat() < crackSettings.generateCrackChance`
    // (`GeodeFeature`) — an f32 draw (24 bits), not `nextDouble`.
    let should_generate_crack =
        ctx.random.next_float() < crack_settings.generate_crack_chance as f32;
    let mut num_invalid_points = 0;
    for _ in 0..num_points {
        let x = config.outer_wall_distance.sample(ctx.random);
        let y = config.outer_wall_distance.sample(ctx.random);
        let z = config.outer_wall_distance.sample(ctx.random);
        let pos = origin.offset(x, y, z);
        let state = ctx.get_block_state(pos);
        if state.is_air() || block_settings.invalid_blocks.matches_state(state) {
            num_invalid_points += 1;
            if num_invalid_points > config.invalid_blocks_threshold {
                return false;
            }
        }
        points.push((pos, config.point_offset.sample(ctx.random)));
    }
    if should_generate_crack {
        let offset_index = ctx.random.next_int_bound(4);
        let crack_offset = num_points * 2 + 1;
        match offset_index {
            0 => {
                crack_points.push(origin.offset(crack_offset, 7, 0));
                crack_points.push(origin.offset(crack_offset, 5, 0));
                crack_points.push(origin.offset(crack_offset, 1, 0));
            }
            1 => {
                crack_points.push(origin.offset(0, 7, crack_offset));
                crack_points.push(origin.offset(0, 5, crack_offset));
                crack_points.push(origin.offset(0, 1, crack_offset));
            }
            2 => {
                crack_points.push(origin.offset(crack_offset, 7, crack_offset));
                crack_points.push(origin.offset(crack_offset, 5, crack_offset));
                crack_points.push(origin.offset(crack_offset, 1, crack_offset));
            }
            _ => {
                crack_points.push(origin.offset(0, 7, 0));
                crack_points.push(origin.offset(0, 5, 0));
                crack_points.push(origin.offset(0, 1, 0));
            }
        }
    }
    let mut potential_crystal_placements: Vec<BlockPos> = Vec::new();
    // `Feature.isReplaceable(cannotReplace)` (`Feature`).
    let can_replace = |state: BlockState| !block_settings.cannot_replace.matches_state(state);
    // `BlockPos.betweenClosed` walks x fastest, then y, then z
    // (`BlockPos`: x = index % width, z = slice / height). The
    // per-cell draws (alternate layer, potential placement) bind to this order.
    let seed = ctx.worldgen.seed;
    with_geode_noise(seed, |noise| {
        // Conservative upper bound on `|noise.get(x,y,z) * noise_multiplier|` across all
        // `points`: allows sound per-row `(z, y)` pruning and per-voxel noise skipping
        // with zero duplicate `inv_sqrt` calls, 100% bit-exact with vanilla.
        let max_shell_noise_boost = noise
            .tight_perlin_abs_bound()
            .map_or(f64::INFINITY, |b| {
                (b as f64 * config.noise_multiplier.abs() + 1e-5) * points.len() as f64
            });
        let n_pts = points.len();
        let mut dyz_off = vec![0i32; n_pts];
        let mut invs = vec![0.0f64; n_pts];
        for z in origin.z + min_gen_offset..=origin.z + max_gen_offset {
            for y in origin.y + min_gen_offset..=origin.y + max_gen_offset {
                // Since `(x - px)^2 >= 0`, `inv_sqrt(dyz_off[i])` upper-bounds every `x` in this row.
                let mut row_max_shell = 0.0;
                for (i, (point, offset)) in points.iter().enumerate() {
                    let dz = z - point.z;
                    let dy = y - point.y;
                    let d = dy * dy + dz * dz + *offset;
                    dyz_off[i] = d;
                    row_max_shell += inv_sqrt(d);
                }
                if row_max_shell + max_shell_noise_boost < outer_crust {
                    continue;
                }
                for x in origin.x + min_gen_offset..=origin.x + max_gen_offset {
                    let mut base_shell = 0.0;
                    for i in 0..n_pts {
                        let dx = x - points[i].0.x;
                        let inv = inv_sqrt(dx * dx + dyz_off[i]);
                        invs[i] = inv;
                        base_shell += inv;
                    }
                    if base_shell + max_shell_noise_boost < outer_crust {
                        continue;
                    }
                    let point_inside = BlockPos::new(x, y, z);
                    let noise_offset =
                        noise.get(x as f64, y as f64, z as f64) as f64 * config.noise_multiplier;
                    let mut dist_sum_shell = 0.0;
                    for &inv in &invs {
                        dist_sum_shell += inv + noise_offset;
                    }
                    if dist_sum_shell < outer_crust {
                        continue;
                    }
                    let mut dist_sum_crack = 0.0;
                    if should_generate_crack && dist_sum_shell < inner_air {
                        for point in &crack_points {
                            dist_sum_crack += inv_sqrt(
                                dist_sqr(point_inside, *point) + crack_settings.crack_point_offset,
                            ) + noise_offset;
                        }
                    }
                    if should_generate_crack && dist_sum_crack >= crack_size && dist_sum_shell < inner_air {
                        safe_set_block(ctx, point_inside, crate::feature::blocks::block("minecraft:air"), &can_replace);
                        for direction in Direction::VALUES {
                            let adjacent_pos = point_inside.relative(direction);
                            let adjacent_fluid_state: FluidState = ctx.level.get_fluid_state(adjacent_pos);
                            if !adjacent_fluid_state.is_empty() {
                                ctx.level.schedule_fluid_tick(adjacent_pos);
                            }
                        }
                    } else if dist_sum_shell >= inner_air {
                        let state =
                            block_settings
                                .filling_provider
                                .get_state(ctx.level, ctx.random, point_inside);
                        safe_set_block(ctx, point_inside, state, &can_replace);
                    } else if dist_sum_shell >= innermost_block_layer {
                        let use_alternate_layer = (ctx.random.next_float() as f64)
                            < config.use_alternate_layer0_chance;
                        let state = if use_alternate_layer {
                            block_settings
                                .alternate_inner_layer_provider
                                .get_state(ctx.level, ctx.random, point_inside)
                        } else {
                            block_settings
                                .inner_layer_provider
                                .get_state(ctx.level, ctx.random, point_inside)
                        };
                        safe_set_block(ctx, point_inside, state, &can_replace);
                        if (!config.placements_require_layer0_alternate || use_alternate_layer)
                            && (ctx.random.next_float() as f64)
                                < config.use_potential_placements_chance
                        {
                            potential_crystal_placements.push(point_inside);
                        }
                    } else if dist_sum_shell >= inner_crust {
                        let state = block_settings
                            .middle_layer_provider
                            .get_state(ctx.level, ctx.random, point_inside);
                        safe_set_block(ctx, point_inside, state, &can_replace);
                    } else if dist_sum_shell >= outer_crust {
                        let state = block_settings
                            .outer_layer_provider
                            .get_state(ctx.level, ctx.random, point_inside);
                        safe_set_block(ctx, point_inside, state, &can_replace);
                    }
                }
            }
        }
    });
    let inner_placements = block_settings.inner_placements.clone();
    for crystal_pos in potential_crystal_placements {
        let mut block_state =
            inner_placements[ctx.random.next_int_bound(inner_placements.len() as i32) as usize];
        for direction in Direction::VALUES {
            if block_state.property("facing").is_some() {
                block_state = crate::feature::blocks::set_prop(block_state, "facing", direction.name());
            }
            let place_pos = crystal_pos.relative(direction);
            let place_state = ctx.get_block_state(place_pos);
            if block_state.property("waterlogged").is_some() {
                let waterlogged = ctx.level.get_fluid_state(place_pos).is_water()
                    && place_state.physics().fluid_source;
                block_state = crate::feature::blocks::set_prop(
                    block_state,
                    "waterlogged",
                    if waterlogged { "true" } else { "false" },
                );
            }
            if can_cluster_grow_at_state(place_state) {
                safe_set_block(ctx, place_pos, block_state, &can_replace);
                break;
            }
        }
    }
    true
}

/// `BuddingAmethystBlock.canClusterGrowAtState` (`BuddingAmethystBlock`).
fn can_cluster_grow_at_state(state: BlockState) -> bool {
    state.is_air()
        || (crate::feature::blocks::is_block(state, "minecraft:water")
            && state.physics().fluid_amount == 8)
}

/// `Vec3i.distSqr` (`Vec3i`).
fn dist_sqr(a: BlockPos, b: BlockPos) -> i32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    let dz = a.z - b.z;
    dx * dx + dy * dy + dz * dz
}

/// `Mth.invSqrt` (`Mth` = `(float)(1.0 / Math.sqrt(x))`).
fn inv_sqrt(x: i32) -> f64 {
    1.0 / libm::sqrt(x as f64)
}

/// `Feature.safeSetBlock` (`Feature`).
fn safe_set_block(
    ctx: &mut FeaturePlaceContext,
    pos: BlockPos,
    state: BlockState,
    can_replace: &dyn Fn(BlockState) -> bool,
) {
    if can_replace(ctx.level.get_block_state(pos)) {
        ctx.level.set_block(pos, state, 2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `GeodeFeature`: `NormalNoise.createParity(-4, 1.0).create(new WorldgenRandom(new
    /// LegacyRandomSource(20260930)))`, evaluated on the 26.3 JVM (`Noise.get` returns float,
    /// `Noise`) at the points where the amethyst-geode fill boundary differs from the port.
    #[test]
    fn geode_noise_matches_vanilla() {
        let mut random1 = mc_random::RandomSource::create(20260930);
        let noise = NormalNoise::new(NormalNoise::parity_parameters(-4, &[1.0])).create(&mut random1);
        let cases: [((i32, i32, i32), u32); 6] = [
            ((1615, -1, 1631), 1048601435),
            ((1615, 0, 1630), 1050962852),
            ((1615, 2, 1631), 1058091099),
            ((1615, 3, 1631), 1059461858),
            ((0, 0, 0), 3191273840),
            ((-17, 5, 9), 1038970024),
        ];
        for ((x, y, z), want) in cases {
            let got = noise.get(x as f64, y as f64, z as f64);
            assert_eq!(got.to_bits(), want, "noise at {x},{y},{z}: {got}");
        }
    }
}
