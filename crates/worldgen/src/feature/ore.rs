//! `feature/OreFeature`, `feature/ScatteredOreFeature` and
//! `configurations/OreConfiguration`.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{state_from_json, HeightmapType};
use crate::feature::rule_test::RuleTest;
use crate::feature::{FeatureLevel, FeaturePlaceContext, PosExt, Rng};

/// `OreConfiguration.TargetBlockState` (`OreConfiguration`).
#[derive(Clone, Debug)]
pub struct TargetBlockState {
    pub target: RuleTest,
    pub state: BlockState,
}

/// `OreConfiguration` (`OreConfiguration`).
#[derive(Clone, Debug)]
pub struct OreConfiguration {
    pub target_states: Vec<TargetBlockState>,
    pub size: i32,
    pub discard_chance_on_air_exposure: f32,
}

impl OreConfiguration {
    /// `OreConfiguration.CODEC` (`OreConfiguration`);
    /// `discard_chance_on_air_exposure` has no default in the codec but is
    /// always present in vanilla data.
    pub fn parse(v: &Value) -> OreConfiguration {
        OreConfiguration {
            target_states: v["targets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| TargetBlockState {
                    target: RuleTest::parse(&t["target"]),
                    state: state_from_json(&t["state"]),
                })
                .collect(),
            size: v["size"].as_i64().unwrap() as i32,
            discard_chance_on_air_exposure: v["discard_chance_on_air_exposure"]
                .as_f64()
                .unwrap_or(0.0) as f32,
        }
    }
}

/// `OreFeature.place`'s direction draw (`OreFeature`):
/// `float dir = random.nextFloat() * 3.1415927F` — both operands are `float`,
/// so the product must be computed in f32.  An f64 literal here shifted every
/// blob's centre line by an ulp (`Math.sin(dir)` then differs in its last
/// bits) and flipped boundary cells in the disc test.
pub(crate) fn ore_direction(random: &mut dyn Rng) -> f32 {
    random.next_float() * 3.1415927f32
}

/// `OreFeature.place` (`OreFeature`).
pub fn place_ore(ctx: &mut FeaturePlaceContext, config: &OreConfiguration) -> bool {
    let origin = ctx.origin;
    let dir = ore_direction(ctx.random);
    let spread_xy = config.size as f32 / 8.0;
    let max_radius = ceil_f32((config.size as f32 / 16.0 * 2.0 + 1.0) / 2.0);
    let x0 = origin.x as f64 + libm::sin(dir as f64) * spread_xy as f64;
    let x1 = origin.x as f64 - libm::sin(dir as f64) * spread_xy as f64;
    let z0 = origin.z as f64 + libm::cos(dir as f64) * spread_xy as f64;
    let z1 = origin.z as f64 - libm::cos(dir as f64) * spread_xy as f64;
    let y0 = origin.y as f64 + ctx.random.next_int_bound(3) as f64 - 2.0;
    let y1 = origin.y as f64 + ctx.random.next_int_bound(3) as f64 - 2.0;
    let x_start = origin.x - ceil_f32(spread_xy) - max_radius;
    let y_start = origin.y - 2 - max_radius;
    let z_start = origin.z - ceil_f32(spread_xy) - max_radius;
    let size_xz = 2 * (ceil_f32(spread_xy) + max_radius);
    let size_y = 2 * (2 + max_radius);
    // O(1) upper-bound reject before the up-to-27×27 probe scan (`EG3`).
    if let Some(max_of) =
        ctx.level
            .max_ocean_floor_wg_in_box(x_start, x_start + size_xz, z_start, z_start + size_xz)
    {
        if y_start > max_of {
            return false;
        }
    }
    for x_probe in x_start..=x_start + size_xz {
        for z_probe in z_start..=z_start + size_xz {
            if y_start <= ctx.level.get_height(HeightmapType::OceanFloorWg, x_probe, z_probe) {
                let level = &mut *ctx.level;
                let random = &mut *ctx.random;
                if let Some(res) = level.try_place_ore_fast(
                    random, config, x0, x1, z0, z1, y0, y1, x_start, y_start, z_start, size_xz,
                    size_y,
                ) {
                    return res;
                }
                return do_place(
                    level, random, config, x0, x1, z0, z1, y0, y1, x_start, y_start, z_start,
                    size_xz, size_y,
                );
            }
        }
    }
    false
}

/// `OreFeature.doPlace` (`OreFeature`).
#[allow(clippy::too_many_arguments)]
fn do_place(
    level: &mut dyn FeatureLevel,
    random: &mut dyn Rng,
    config: &OreConfiguration,
    x0: f64,
    x1: f64,
    z0: f64,
    z1: f64,
    y0: f64,
    y1: f64,
    x_start: i32,
    y_start: i32,
    z_start: i32,
    size_xz: i32,
    size_y: i32,
) -> bool {
    let mut placed = 0;
    let bit_count = (size_xz * size_y * size_xz) as usize;
    let word_count = (bit_count + 63) >> 6;
    let mut tested_stack = [0u64; 128];
    let mut tested_heap: Vec<u64>;
    let tested: &mut [u64] = if word_count <= tested_stack.len() {
        &mut tested_stack[..word_count]
    } else {
        tested_heap = vec![0u64; word_count];
        &mut tested_heap
    };
    let size = config.size;
    let mut data_stack = [0.0f64; 256];
    let mut data_heap: Vec<f64>;
    let data_len = (size * 4) as usize;
    let data: &mut [f64] = if data_len <= data_stack.len() {
        &mut data_stack[..data_len]
    } else {
        data_heap = vec![0.0f64; data_len];
        &mut data_heap
    };
    for i in 0..size {
        let step = i as f32 / size as f32;
        let xx = crate::mth::lerp(step as f64, x0, x1);
        let yy = crate::mth::lerp(step as f64, y0, y1);
        let zz = crate::mth::lerp(step as f64, z0, z1);
        let ss = random.next_double() * size as f64 / 16.0;
        let sin_arg = 3.1415927f32 * step;
        let sin_value = crate::mth::sin(sin_arg as f64);
        let r = ((sin_value + 1.0f32) as f64 * ss + 1.0) / 2.0;
        let base = (i * 4) as usize;
        data[base] = xx;
        data[base + 1] = yy;
        data[base + 2] = zz;
        data[base + 3] = r;
    }
    for i1 in 0..size - 1 {
        let base1 = (i1 * 4) as usize;
        let r1 = data[base1 + 3];
        if r1 <= 0.0 { continue; }
        let (x1s, y1s, z1s) = (data[base1], data[base1 + 1], data[base1 + 2]);
        for i2 in i1 + 1..size {
            let base2 = (i2 * 4) as usize;
            let r2 = data[base2 + 3];
            if r2 <= 0.0 { continue; }
            let dx = x1s - data[base2];
            let dy = y1s - data[base2 + 1];
            let dz = z1s - data[base2 + 2];
            let dr = r1 - r2;
            if dr * dr > dx * dx + dy * dy + dz * dz {
                if dr > 0.0 {
                    data[base2 + 3] = -1.0;
                } else {
                    data[base1 + 3] = -1.0;
                    break;
                }
            }
        }
    }
    let stride_z = (size_xz * size_y) as usize;
    for i in 0..size {
        let base = (i * 4) as usize;
        let r = data[base + 3];
        if r < 0.0 { continue; }
        let (xx, yy, zz) = (data[base], data[base + 1], data[base + 2]);
        let x_min = crate::mth::floor(xx - r).max(x_start);
        let y_min = crate::mth::floor(yy - r).max(y_start);
        let z_min = crate::mth::floor(zz - r).max(z_start);
        let x_max = crate::mth::floor(xx + r).max(x_min);
        let y_max = crate::mth::floor(yy + r).max(y_min);
        let z_max = crate::mth::floor(zz + r).max(z_min);
        for x in x_min..=x_max {
            let xd = (x as f64 + 0.5 - xx) / r;
            let xd2 = xd * xd;
            if xd2 >= 1.0 { continue; }
            let x_off = (x - x_start) as usize;
            for y in y_min..=y_max {
                let yd = (y as f64 + 0.5 - yy) / r;
                let xy2 = xd2 + yd * yd;
                if xy2 >= 1.0 { continue; }
                if level.is_outside_build_height(y) { continue; }
                let xy_off = x_off + ((y - y_start) * size_xz) as usize;
                let mut index = xy_off + (z_min - z_start) as usize * stride_z;
                for z in z_min..=z_max {
                    let zd = (z as f64 + 0.5 - zz) / r;
                    if xy2 + zd * zd < 1.0 {
                        let word = index >> 6;
                        let bit = 1u64 << (index & 63);
                        if (tested[word] & bit) == 0 {
                            tested[word] |= bit;
                            let ore_pos = BlockPos::new(x, y, z);
                            if level.ensure_can_write(ore_pos) {
                                let block_state = level.get_block_state(ore_pos);
                                for target_state in &config.target_states {
                                    if can_place_ore(level, block_state, random, config, target_state, ore_pos) {
                                        level.set_block(ore_pos, target_state.state, 2);
                                        placed += 1;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    index += stride_z;
                }
            }
        }
    }
    placed > 0
}

/// `OreFeature.canPlaceOre` (`OreFeature`).
#[inline]
pub fn can_place_ore(
    level: &dyn FeatureLevel,
    ore_pos_state: BlockState,
    random: &mut dyn Rng,
    config: &OreConfiguration,
    target_state: &TargetBlockState,
    ore_pos: BlockPos,
) -> bool {
    // `AbstractOreFeature.canPlaceOre` (`AbstractOreFeature`): `target().test(state, orePos, random)`.
    // The position matters: `height_match` reads `pos.getY()`.
    if !target_state.target.test_at(ore_pos_state, ore_pos, random) {
        return false;
    }
    if should_skip_air_check(random, config.discard_chance_on_air_exposure) {
        return true;
    }
    !is_adjacent_to_air(level, ore_pos)
}

/// `OreFeature.shouldSkipAirCheck` (`OreFeature`).
#[inline(always)]
pub fn should_skip_air_check(random: &mut dyn Rng, discard_chance_on_air_exposure: f32) -> bool {
    if discard_chance_on_air_exposure <= 0.0 {
        true
    } else if discard_chance_on_air_exposure >= 1.0 {
        false
    } else {
        random.next_float() >= discard_chance_on_air_exposure
    }
}

/// `Feature.isAdjacentToAir` (`Feature`).
#[inline]
fn is_adjacent_to_air(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    crate::feature::Direction::VALUES
        .iter()
        .any(|dir| level.get_block_state(pos.relative(*dir)).is_air())
}

/// `ScatteredOreFeature.place` (`ScatteredOreFeature`).
pub fn place_scattered_ore(ctx: &mut FeaturePlaceContext, config: &OreConfiguration) -> bool {
    let origin = ctx.origin;
    let number_of_tries = ctx.random.next_int_bound(config.size + 1);
    for i in 0..number_of_tries {
        let max_dist = i.min(7);
        let xd = round_half_up((ctx.random.next_float() - ctx.random.next_float()) * max_dist as f32);
        let yd = round_half_up((ctx.random.next_float() - ctx.random.next_float()) * max_dist as f32);
        let zd = round_half_up((ctx.random.next_float() - ctx.random.next_float()) * max_dist as f32);
        let target_pos = origin.offset(xd, yd, zd);
        let block_state = ctx.get_block_state(target_pos);
        for target_state in &config.target_states {
            if can_place_ore(ctx.level, block_state, ctx.random, config, target_state, target_pos) {
                ctx.level.set_block(target_pos, target_state.state, 2);
                break;
            }
        }
    }
    true
}

/// `Mth.ceil(float)` (`Mth` = `(int)Math.ceil(value)`).
/// `v as i32` truncates toward zero, saturates, NaN→0 like Java's cast, so
/// ceil is `v > i` → `i + 1` (skipped at `i32::MAX`, where `ceil(v)` casts to
/// `i32::MAX` anyway). `ceil`/`floor` are correctly-rounded IEEE ops — exempt
/// from the `libm` rule (see `mth.rs`).
fn ceil_f32(value: f32) -> i32 {
    let i = value as i32;
    if i != i32::MAX && (i as f32) < value {
        i + 1
    } else {
        i
    }
}

/// `Math.round(float)` (`Math.round(float)` = `floor(x + 0.5)`).
fn round_half_up(value: f32) -> i32 {
    crate::mth::floor_f32(value + 0.5)
}

#[cfg(test)]
mod ore_direction_tests {
    use super::*;
    use mc_random::RandomSource;

    /// `OreFeature` multiplies two floats, so the direction is an f32
    /// product; the f64 product differs and shifted every blob's centre line
    /// by an ulp (boundary cells then flipped in the disc test).
    #[test]
    fn ore_direction_is_computed_in_f32() {
        let mut random = RandomSource::create(20260930);
        let mut control = RandomSource::create(20260930);
        let raw = control.next_float();
        assert_eq!(ore_direction(&mut random), raw * 3.1415927f32);
        // The guard itself: for this draw the two precisions do differ, so a
        // lost f32 suffix cannot silently pass.
        assert_ne!(
            (raw * 3.1415927f32) as f64,
            raw as f64 * 3.1415927f64,
            "the test draw must distinguish the f32 and f64 products"
        );
    }
}

#[cfg(test)]
const ORE_Z_ELIDE_MAX_WIDTH: i64 = 8;

#[cfg(test)]
#[inline]
fn ore_z_span(zz: f64, r: f64, xy2: f64, z_min: i32, z_max: i32) -> (i32, i32) {
    if z_max as i64 - z_min as i64 <= ORE_Z_ELIDE_MAX_WIDTH {
        return (z_min, z_max);
    }
    let half_z = (1.0 - xy2).sqrt() * r + 1.0;
    (
        crate::mth::floor(zz - half_z).max(z_min),
        crate::mth::floor(zz + half_z).min(z_max),
    )
}

thread_local! {
    static ORE_TESTED_SCRATCH: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Extracts a `len`-bit (`1..=64`) bitmask of UNTESTED bits starting at `start_bit`.
/// Bit `k` (`0..len`) is `1` iff bit `start_bit + k` in `tested` is currently `0`.
#[inline(always)]
fn untested_bits_u64(tested: &[u64], start_bit: usize, len: usize) -> u64 {
    debug_assert!(len > 0 && len <= 64);
    let w = start_bit >> 6;
    let off = start_bit & 63;
    let mask = if len == 64 { u64::MAX } else { (1u64 << len) - 1 };
    let mut bits = tested[w] >> off;
    if off + len > 64 {
        bits |= tested[w + 1] << (64 - off);
    }
    (!bits) & mask
}

/// ORs a `len`-bit (`1..=64`) bitmask `set_mask` into `tested` starting at `start_bit`.
#[inline(always)]
fn set_bits_u64(tested: &mut [u64], start_bit: usize, len: usize, set_mask: u64) {
    if set_mask == 0 {
        return;
    }
    let w = start_bit >> 6;
    let off = start_bit & 63;
    tested[w] |= set_mask << off;
    if off + len > 64 {
        tested[w + 1] |= set_mask >> (64 - off);
    }
}

/// Exact conservative outer span `[outer_lo..=outer_hi]` AND guaranteed-inside core
/// `[inner_lo..=inner_hi]` for `((c + 0.5 - center) / r)^2 + rem2 < 1.0`.
/// Every integer `c` in `[lo_clamp..=hi_clamp]` satisfying the exact IEEE disc test
/// lies in `[outer_lo..=outer_hi]`, and every integer in `[inner_lo..=inner_hi]`
/// strictly satisfies it without evaluating `/ r`.
#[inline(always)]
fn ore_tight_span(
    center: f64,
    r: f64,
    rem2: f64,
    lo_clamp: i32,
    hi_clamp: i32,
) -> (i32, i32, i32, i32) {
    let root = (1.0 - rem2).sqrt() * r;
    let eps = 1e-4 * r.max(1.0);
    let outer_half = root + eps;
    let outer_lo = ((center - 0.5 - outer_half).ceil() as i32).max(lo_clamp);
    let outer_hi = (crate::mth::floor(center - 0.5 + outer_half)).min(hi_clamp);
    if root > eps {
        let inner_half = root - eps;
        let inner_lo = (center - 0.5 - inner_half).ceil() as i32;
        let inner_hi = crate::mth::floor(center - 0.5 + inner_half);
        (outer_lo, outer_hi, inner_lo, inner_hi)
    } else {
        (outer_lo, outer_hi, 1, 0)
    }
}

/// Returns `true` iff every bit in `[start_bit .. start_bit + len)` is already `1`.
#[inline(always)]
fn span_all_tested(tested: &[u64], start_bit: usize, len: usize) -> bool {
    let mut rem = len;
    let mut w = start_bit >> 6;
    let off = start_bit & 63;
    let first = rem.min(64 - off);
    let m0 = if first == 64 { u64::MAX } else { ((1u64 << first) - 1) << off };
    if (tested[w] & m0) != m0 {
        return false;
    }
    rem -= first;
    w += 1;
    while rem >= 64 {
        if tested[w] != u64::MAX {
            return false;
        }
        rem -= 64;
        w += 1;
    }
    if rem > 0 {
        let ml = (1u64 << rem) - 1;
        if (tested[w] & ml) != ml {
            return false;
        }
    }
    true
}

/// Direct-section specialization of `OreFeature.doPlace` for `FeatureRegion`:
/// eliminates per-voxel `&mut dyn FeatureLevel` vtable dispatch, pre-clamps sphere
/// bounds to the 3×3 writable region and build height, and reads raw section arrays
/// directly before falling back to `set_block` only on actual replacements.
#[allow(clippy::too_many_arguments)]
pub(crate) fn do_place_region(
    region: &mut crate::feature::region::FeatureRegion<'_, '_, '_>,
    random: &mut dyn Rng,
    config: &OreConfiguration,
    x0: f64,
    x1: f64,
    z0: f64,
    z1: f64,
    y0: f64,
    y1: f64,
    x_start: i32,
    y_start: i32,
    z_start: i32,
    size_xz: i32,
    size_y: i32,
) -> bool {
    let mut placed = 0;
    let size = config.size;
    let (min_wx, max_wx, min_wy, max_wy, min_wz, max_wz) = region.writable_block_bounds();
    let discard_chance = config.discard_chance_on_air_exposure;
    // Precompute per-target fast-write eligibility (no block entity, no post-processing, no deep trace).
    let no_trace = !crate::feature::trace::deep();
    let can_inplace = no_trace
        && config.target_states.len() <= 8
        && config.target_states.iter().all(|t| {
            !t.state.physics().has_block_entity
                && crate::feature::blocks::post_process_pos(t.state, BlockPos::new(0, 0, 0)).is_none()
        });
    let target_masks: [u8; 8] = {
        let mut m = [0u8; 8];
        for (k, t) in config.target_states.iter().take(8).enumerate() {
            m[k] = HeightmapType::opaque_mask(t.state);
        }
        m
    };
    let all_deterministic = config.target_states.iter().all(|t| t.target.is_deterministic());
    let all_y_independent =
        all_deterministic && config.target_states.iter().all(|t| t.target.is_y_independent());
    let all_reject_air = config
        .target_states
        .iter()
        .all(|t| t.target.is_deterministic_false_for_air());

    // `beichen:vanilla_turbo` fast organic 4-lobe blob path for giant decorative stone/dirt/gravel
    // blobs (`size >= 33`: granite, diorite, andesite, tuff, gravel, dirt). Never touches
    // gameplay ores (`diamond`, `iron`, `gold`, `coal`, `copper`, `redstone`, `lapis`,
    // `emerald` all have `size <= 20`). Places 4 jittered `sin(pi*t)`-bulged spheres along
    // the `(x0,y0,z0) -> (x1,y1,z1)` spine plus per-voxel hash surface roughness in ONE pass —
    // matching vanilla's lumpy organic rock shapes and volume while skipping the O(size²)
    // 64-sphere culling loop, heap `tested[]` bitset, and 64 overlapping 3D bbox scans!
    if region.is_turbo_mode() && size >= 33 && can_inplace && discard_chance <= 0.0 && all_deterministic {
        let base_scale = (size as f64 / 16.0).max(1.5);
        let mut lobes = [(0.0f64, 0.0f64, 0.0f64, 0.0f64); 4];
        let ts = [0.22f64, 0.42, 0.60, 0.78];
        let mut bx_min = f64::INFINITY;
        let mut bx_max = f64::NEG_INFINITY;
        let mut by_min = f64::INFINITY;
        let mut by_max = f64::NEG_INFINITY;
        let mut bz_min = f64::INFINITY;
        let mut bz_max = f64::NEG_INFINITY;
        for (i, &t) in ts.iter().enumerate() {
            let taper = (std::f64::consts::PI * t).sin();
            let jitter = 0.9 * base_scale * 0.45;
            let cx_l = x0 + (x1 - x0) * t + (random.next_double() - 0.5) * 2.0 * jitter;
            let cy_l = y0 + (y1 - y0) * t + (random.next_double() - 0.5) * 1.4 * jitter;
            let cz_l = z0 + (z1 - z0) * t + (random.next_double() - 0.5) * 2.0 * jitter;
            let r_l = (random.next_double() * 0.45 + 0.55) * base_scale * (0.45 + 0.55 * taper) + 0.75;
            let r_pad = r_l + 0.65;
            lobes[i] = (cx_l, cy_l, cz_l, r_l);
            bx_min = bx_min.min(cx_l - r_pad);
            bx_max = bx_max.max(cx_l + r_pad);
            by_min = by_min.min(cy_l - r_pad);
            by_max = by_max.max(cy_l + r_pad);
            bz_min = bz_min.min(cz_l - r_pad);
            bz_max = bz_max.max(cz_l + r_pad);
        }

        let x_min = crate::mth::floor(bx_min).max(x_start).max(min_wx);
        let x_max = crate::mth::floor(bx_max).min(max_wx);
        let y_min = crate::mth::floor(by_min).max(y_start).max(min_wy);
        let y_max = crate::mth::floor(by_max).min(max_wy);
        let z_min = crate::mth::floor(bz_min).max(z_start).max(min_wz);
        let z_max = crate::mth::floor(bz_max).min(max_wz);
        if x_min > x_max || y_min > y_max || z_min > z_max {
            return false;
        }
        let mut cached_raw = u16::MAX;
        let mut cached_ti = u8::MAX;
        let mut cached_inplace_ok = false;

        for x in x_min..=x_max {
            let xf = x as f64 + 0.5;
            let cx = x >> 4;
            let lx = (x & 15) as usize;
            let hx = (x as u32).wrapping_mul(0x27D4_EB2D);
            for y in y_min..=y_max {
                let yf = y as f64 + 0.5;
                let sec_idx = ((y - min_wy) >> 4) as usize;
                let ly = (y as usize) & 15;
                let yx_off = (ly << 8) | lx;
                let hxy = hx ^ (y as u32).wrapping_mul(0x1656_67B1);
                // Precompute XY squared distances for all 4 lobes outside the inner Z loop.
                let mut dxy2 = [0.0f64; 4];
                let mut r_sq_max = [0.0f64; 4];
                let mut any_lobe_y = false;
                for k in 0..4 {
                    let dx = xf - lobes[k].0;
                    let dy = yf - lobes[k].1;
                    let d = dx * dx + dy * dy;
                    let rp = lobes[k].3 + 0.55;
                    dxy2[k] = d;
                    r_sq_max[k] = rp * rp;
                    if d <= r_sq_max[k] {
                        any_lobe_y = true;
                    }
                }
                if !any_lobe_y {
                    continue;
                }

                let mut z = z_min;
                while z <= z_max {
                    let cz = z >> 4;
                    let chunk_z_end = (((cz + 1) << 4) - 1).min(z_max);
                    if all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none() {
                        z = chunk_z_end + 1;
                        continue;
                    }
                    let mut slow_write: Option<(BlockPos, BlockState)> = None;
                    {
                        let sec = region.section_in_region_mut(cx, cz, sec_idx);
                        while z <= chunk_z_end {
                            let zf = z as f64 + 0.5;
                            let mut inside = false;
                            for k in 0..4 {
                                if dxy2[k] <= r_sq_max[k] {
                                    let dz = zf - lobes[k].2;
                                    let dist2 = dxy2[k] + dz * dz;
                                    if dist2 <= r_sq_max[k] {
                                        // Deterministic ±0.55 block organic surface roughness.
                                        let h = (hxy ^ (z as u32).wrapping_mul(0x85EB_CA6B))
                                            .wrapping_mul(0xC2B2_AE35);
                                        let jitter = (((h >> 24) as f64) * (1.0 / 255.0) - 0.5) * 1.1;
                                        let r_eff = (lobes[k].3 + jitter).max(0.5);
                                        if dist2 <= r_eff * r_eff {
                                            inside = true;
                                            break;
                                        }
                                    }
                                }
                            }
                            if inside {
                                let slot = yx_off | (((z & 15) as usize) << 4);
                                let raw = sec[slot];
                                if !(all_reject_air && raw == 0) {
                                    if raw == cached_raw {
                                        if cached_ti != u8::MAX {
                                            let state = config.target_states[cached_ti as usize].state;
                                            if cached_inplace_ok {
                                                sec[slot] = state.0;
                                                placed += 1;
                                            } else {
                                                slow_write = Some((BlockPos::new(x, y, z), state));
                                                z += 1;
                                                break;
                                            }
                                        }
                                    } else {
                                        let block_state = BlockState(raw);
                                        let ore_pos = BlockPos::new(x, y, z);
                                        let mut matched_ti = u8::MAX;
                                        for (ti, target_state) in config.target_states.iter().enumerate() {
                                            if target_state.target.test_at(block_state, ore_pos, random) {
                                                matched_ti = ti as u8;
                                                break;
                                            }
                                        }
                                        let inplace_ok = if matched_ti != u8::MAX {
                                            HeightmapType::opaque_mask(block_state)
                                                == target_masks[matched_ti as usize]
                                                && !block_state.physics().has_block_entity
                                        } else {
                                            false
                                        };
                                        cached_raw = raw;
                                        cached_ti = matched_ti;
                                        cached_inplace_ok = inplace_ok;
                                        if matched_ti != u8::MAX {
                                            let state = config.target_states[matched_ti as usize].state;
                                            if inplace_ok {
                                                sec[slot] = state.0;
                                                placed += 1;
                                            } else {
                                                slow_write = Some((ore_pos, state));
                                                z += 1;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            z += 1;
                        }
                    }
                    if let Some((ore_pos, state)) = slow_write {
                        region.set_block(ore_pos, state, 2);
                        placed += 1;
                    }
                }
            }
        }
        return placed > 0;
    }

    let bit_count = (size_xz * size_y * size_xz) as usize;
    let word_count = (bit_count + 63) >> 6;
    let mut tested_vec = ORE_TESTED_SCRATCH
        .with(|cell| cell.try_borrow_mut().ok().map(|mut v| std::mem::take(&mut *v)))
        .unwrap_or_default();
    tested_vec.clear();
    tested_vec.resize(word_count, 0u64);
    let tested: &mut [u64] = &mut tested_vec;

    let mut data_stack = [0.0f64; 256];
    let mut data_heap: Vec<f64>;
    let data_len = (size * 4) as usize;
    let data: &mut [f64] = if data_len <= data_stack.len() {
        &mut data_stack[..data_len]
    } else {
        data_heap = vec![0.0f64; data_len];
        &mut data_heap
    };
    for i in 0..size {
        let step = i as f32 / size as f32;
        let xx = crate::mth::lerp(step as f64, x0, x1);
        let yy = crate::mth::lerp(step as f64, y0, y1);
        let zz = crate::mth::lerp(step as f64, z0, z1);
        let ss = random.next_double() * size as f64 / 16.0;
        let sin_arg = 3.1415927f32 * step;
        let sin_value = crate::mth::sin(sin_arg as f64);
        let r = ((sin_value + 1.0f32) as f64 * ss + 1.0) / 2.0;
        let base = (i * 4) as usize;
        data[base] = xx;
        data[base + 1] = yy;
        data[base + 2] = zz;
        data[base + 3] = r;
    }
    for i1 in 0..size - 1 {
        let base1 = (i1 * 4) as usize;
        let r1 = data[base1 + 3];
        if r1 <= 0.0 {
            continue;
        }
        let (x1s, y1s, z1s) = (data[base1], data[base1 + 1], data[base1 + 2]);
        for i2 in i1 + 1..size {
            let base2 = (i2 * 4) as usize;
            let r2 = data[base2 + 3];
            if r2 <= 0.0 {
                continue;
            }
            let dx = x1s - data[base2];
            let dy = y1s - data[base2 + 1];
            let dz = z1s - data[base2 + 2];
            let dr = r1 - r2;
            if dr * dr > dx * dx + dy * dy + dz * dz {
                if dr > 0.0 {
                    data[base2 + 3] = -1.0;
                } else {
                    data[base1 + 3] = -1.0;
                    break;
                }
            }
        }
    }

    let sx = size_xz as usize;
    let sy = size_y as usize;

    // 100% bit-exact contiguous-X fast path for deterministic, zero-discard ores & stone blobs
    // (granite, andesite, diorite, tuff, gravel, dirt, copper, iron, gold, redstone, coal_upper).
    // Because no RNG is drawn in the voxel loop and every voxel is tested at most once via `tested[]`,
    // walking `(y, z, x)` is provably order-independent while evaluating the exact IEEE-754
    // `(xd * xd + yd2) + zd2 < 1.0` parenthesization, touching `sec[]` stride-1, and skipping
    // already-tested X spans in 1 CPU instruction via `span_all_tested`.
    if can_inplace && discard_chance <= 0.0 && all_deterministic {
        let mut cached_raw = u16::MAX;
        let mut cached_ti = u8::MAX;
        let mut cached_inplace_ok = false;
        let mut cached_y = i32::MIN;

        for i in 0..size {
            let base = (i * 4) as usize;
            let r = data[base + 3];
            if r < 0.0 {
                continue;
            }
            let (xx, yy, zz) = (data[base], data[base + 1], data[base + 2]);
            let x_min_raw = crate::mth::floor(xx - r).max(x_start);
            let y_min_raw = crate::mth::floor(yy - r).max(y_start);
            let z_min_raw = crate::mth::floor(zz - r).max(z_start);
            let x_min = x_min_raw.max(min_wx);
            let y_min = y_min_raw.max(min_wy);
            let z_min = z_min_raw.max(min_wz);
            let x_max = crate::mth::floor(xx + r).max(x_min_raw).min(max_wx);
            let y_max = crate::mth::floor(yy + r).max(y_min_raw).min(max_wy);
            let z_max = crate::mth::floor(zz + r).max(z_min_raw).min(max_wz);
            if x_min > x_max || y_min > y_max || z_min > z_max {
                continue;
            }
            for y in y_min..=y_max {
                let yd = (y as f64 + 0.5 - yy) / r;
                let yd2 = yd * yd;
                if yd2 >= 1.0 {
                    continue;
                }
                if !all_y_independent && y != cached_y {
                    cached_raw = u16::MAX;
                    cached_y = y;
                }
                let y_row_base = ((y - y_start) as usize) * sx;
                let sec_idx = ((y - min_wy) >> 4) as usize;
                let ly = (y as usize) & 15;
                let y_sec_off = ly << 8;
                let (z_lo_y, z_hi_y, _, _) = ore_tight_span(zz, r, yd2, z_min, z_max);
                for z in z_lo_y..=z_hi_y {
                    let zd = (z as f64 + 0.5 - zz) / r;
                    let zd2 = zd * zd;
                    let yz2 = yd2 + zd2;
                    if yz2 >= 1.0 {
                        continue;
                    }
                    let (x_lo, x_hi, x_in_lo, x_in_hi) = ore_tight_span(xx, r, yz2, x_min, x_max);
                    if x_lo > x_hi {
                        continue;
                    }
                    let row_base = (y_row_base + (z - z_start) as usize) * sx;
                    let span_start = row_base + (x_lo - x_start) as usize;
                    let span_len = (x_hi - x_lo + 1) as usize;
                    if span_len <= 64 {
                        if untested_bits_u64(tested, span_start, span_len) == 0 {
                            continue;
                        }
                    } else if span_all_tested(tested, span_start, span_len) {
                        continue;
                    }
                    let cz = z >> 4;
                    let yz_off = y_sec_off | (((z & 15) as usize) << 4);
                    let mut x = x_lo;
                    let mut bit_idx = span_start;
                    while x <= x_hi {
                        let cx = x >> 4;
                        let chunk_x_end = (((cx + 1) << 4) - 1).min(x_hi);
                        let sub_len = (chunk_x_end - x + 1) as usize;
                        let mut todo = untested_bits_u64(tested, bit_idx, sub_len);
                        if todo == 0 {
                            x = chunk_x_end + 1;
                            bit_idx += sub_len;
                            continue;
                        }
                        if all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none() {
                            x = chunk_x_end + 1;
                            bit_idx += sub_len;
                            continue;
                        }
                        let mut slow_write: Option<(BlockPos, BlockState)> = None;
                        let mut set_mask = 0u64;
                        let base_x = x;
                        let mut next_x = chunk_x_end + 1;
                        let mut next_bit_idx = bit_idx + sub_len;
                        {
                            let sec = region.section_in_region_mut(cx, cz, sec_idx);
                            while todo != 0 {
                                let k = todo.trailing_zeros() as usize;
                                todo &= todo - 1;
                                let cur_x = base_x + k as i32;
                                let inside = if cur_x >= x_in_lo && cur_x <= x_in_hi {
                                    true
                                } else {
                                    let xd = (cur_x as f64 + 0.5 - xx) / r;
                                    // Exact vanilla parenthesization `(xd2 + yd2) + zd2 < 1.0`.
                                    (xd * xd + yd2) + zd2 < 1.0
                                };
                                if inside {
                                    set_mask |= 1u64 << k;
                                    let slot = yz_off | ((cur_x & 15) as usize);
                                    let raw = sec[slot];
                                    if all_reject_air && raw == 0 {
                                        continue;
                                    }
                                    if raw == cached_raw {
                                        if cached_ti != u8::MAX {
                                            let state =
                                                config.target_states[cached_ti as usize].state;
                                            if cached_inplace_ok {
                                                sec[slot] = state.0;
                                                placed += 1;
                                            } else {
                                                slow_write =
                                                    Some((BlockPos::new(cur_x, y, z), state));
                                                next_x = cur_x + 1;
                                                next_bit_idx = bit_idx + k + 1;
                                                break;
                                            }
                                        }
                                        continue;
                                    }
                                    let block_state = BlockState(raw);
                                    let ore_pos = BlockPos::new(cur_x, y, z);
                                    let mut matched_ti = u8::MAX;
                                    for (ti, target_state) in
                                        config.target_states.iter().enumerate()
                                    {
                                        if target_state
                                            .target
                                            .test_at(block_state, ore_pos, random)
                                        {
                                            matched_ti = ti as u8;
                                            break;
                                        }
                                    }
                                    let inplace_ok = if matched_ti != u8::MAX {
                                        HeightmapType::opaque_mask(block_state)
                                            == target_masks[matched_ti as usize]
                                            && !block_state.physics().has_block_entity
                                    } else {
                                        false
                                    };
                                    cached_raw = raw;
                                    cached_ti = matched_ti;
                                    cached_inplace_ok = inplace_ok;
                                    if matched_ti != u8::MAX {
                                        let state =
                                            config.target_states[matched_ti as usize].state;
                                        if inplace_ok {
                                            sec[slot] = state.0;
                                            placed += 1;
                                        } else {
                                            slow_write = Some((ore_pos, state));
                                            next_x = cur_x + 1;
                                            next_bit_idx = bit_idx + k + 1;
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        set_bits_u64(tested, bit_idx, sub_len, set_mask);
                        if let Some((ore_pos, state)) = slow_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        }
                        x = next_x;
                        bit_idx = next_bit_idx;
                    }
                }
            }
        }
        ORE_TESTED_SCRATCH.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut() {
                if tested_vec.capacity() <= 8192 {
                    *guard = tested_vec;
                }
            }
        });
        return placed > 0;
    }

    // General path (discard_chance > 0.0 or non-deterministic targets): preserve exact vanilla
    // `(i, x, y, z)` visit order with Z-contiguous `tested[]` layout for 1-instruction row skips.
    for i in 0..size {
        let base = (i * 4) as usize;
        let r = data[base + 3];
        if r < 0.0 {
            continue;
        }
        let (xx, yy, zz) = (data[base], data[base + 1], data[base + 2]);
        let x_min_raw = crate::mth::floor(xx - r).max(x_start);
        let y_min_raw = crate::mth::floor(yy - r).max(y_start);
        let z_min_raw = crate::mth::floor(zz - r).max(z_start);
        let x_min = x_min_raw.max(min_wx);
        let y_min = y_min_raw.max(min_wy);
        let z_min = z_min_raw.max(min_wz);
        let x_max = crate::mth::floor(xx + r).max(x_min_raw).min(max_wx);
        let y_max = crate::mth::floor(yy + r).max(y_min_raw).min(max_wy);
        let z_max = crate::mth::floor(zz + r).max(z_min_raw).min(max_wz);
        if x_min > x_max || y_min > y_max || z_min > z_max {
            continue;
        }
        for x in x_min..=x_max {
            let xd = (x as f64 + 0.5 - xx) / r;
            let xd2 = xd * xd;
            if xd2 >= 1.0 {
                continue;
            }
            let x_row_base = ((x - x_start) as usize) * sy;
            let cx = x >> 4;
            let lx = (x & 15) as usize;
            let interior_x = lx > 0 && lx < 15;
            let (y_lo_x, y_hi_x, _, _) = ore_tight_span(yy, r, xd2, y_min, y_max);
            for y in y_lo_x..=y_hi_x {
                let yd = (y as f64 + 0.5 - yy) / r;
                let xy2 = xd2 + yd * yd;
                if xy2 >= 1.0 {
                    continue;
                }
                let (z_lo, z_hi, z_in_lo, z_in_hi) = ore_tight_span(zz, r, xy2, z_min, z_max);
                if z_lo > z_hi {
                    continue;
                }
                let row_base = (x_row_base + (y - y_start) as usize) * sx;
                let span_start = row_base + (z_lo - z_start) as usize;
                let span_len = (z_hi - z_lo + 1) as usize;
                if span_len <= 64 {
                    if untested_bits_u64(tested, span_start, span_len) == 0 {
                        continue;
                    }
                } else if span_all_tested(tested, span_start, span_len) {
                    continue;
                }
                let sec_idx = ((y - min_wy) >> 4) as usize;
                let ly = (y as usize) & 15;
                let yx_off = (ly << 8) | lx;
                let interior_xy = interior_x && ly > 0 && ly < 15;
                let mut index = span_start;
                let mut z = z_lo;
                let mut cached_raw = u16::MAX;
                let mut cached_ti = u8::MAX;
                let mut cached_inplace_ok = false;

                if can_inplace && discard_chance <= 0.0 {
                    while z <= z_hi {
                        let cz = z >> 4;
                        let chunk_z_end = (((cz + 1) << 4) - 1).min(z_hi);
                        let sub_len = (chunk_z_end - z + 1) as usize;
                        if span_all_tested(tested, index, sub_len)
                            || (all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none())
                        {
                            z = chunk_z_end + 1;
                            index += sub_len;
                            continue;
                        }
                        let mut slow_write: Option<(BlockPos, BlockState)> = None;
                        {
                            let sec = region.section_in_region_mut(cx, cz, sec_idx);
                            while z <= chunk_z_end {
                                let word = index >> 6;
                                let bit = 1u64 << (index & 63);
                                if (tested[word] & bit) == 0 {
                                    let zd = (z as f64 + 0.5 - zz) / r;
                                    if xy2 + zd * zd < 1.0 {
                                        tested[word] |= bit;
                                        let slot = yx_off | (((z & 15) as usize) << 4);
                                        let raw = sec[slot];
                                        if all_reject_air && raw == 0 {
                                            z += 1;
                                            index += 1;
                                            continue;
                                        }
                                        if all_deterministic && raw == cached_raw {
                                            if cached_ti != u8::MAX {
                                                let state = config.target_states[cached_ti as usize].state;
                                                if cached_inplace_ok {
                                                    sec[slot] = state.0;
                                                    placed += 1;
                                                } else {
                                                    slow_write = Some((BlockPos::new(x, y, z), state));
                                                    z += 1;
                                                    index += 1;
                                                    break;
                                                }
                                            }
                                            z += 1;
                                            index += 1;
                                            continue;
                                        }
                                        let block_state = BlockState(raw);
                                        let ore_pos = BlockPos::new(x, y, z);
                                        let mut matched_ti = u8::MAX;
                                        for (ti, target_state) in config.target_states.iter().enumerate() {
                                            if target_state.target.test_at(block_state, ore_pos, random) {
                                                matched_ti = ti as u8;
                                                break;
                                            }
                                        }
                                        let inplace_ok = if matched_ti != u8::MAX {
                                            HeightmapType::opaque_mask(block_state) == target_masks[matched_ti as usize]
                                                && !block_state.physics().has_block_entity
                                        } else {
                                            false
                                        };
                                        if all_deterministic {
                                            cached_raw = raw;
                                            cached_ti = matched_ti;
                                            cached_inplace_ok = inplace_ok;
                                        }
                                        if matched_ti != u8::MAX {
                                            let state = config.target_states[matched_ti as usize].state;
                                            if inplace_ok {
                                                sec[slot] = state.0;
                                                placed += 1;
                                            } else {
                                                slow_write = Some((ore_pos, state));
                                                z += 1;
                                                index += 1;
                                                break;
                                            }
                                        }
                                    }
                                }
                                z += 1;
                                index += 1;
                            }
                        }
                        if let Some((ore_pos, state)) = slow_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        }
                    }
                } else if can_inplace {
                    while z <= z_hi {
                        let cz = z >> 4;
                        let chunk_z_end = (((cz + 1) << 4) - 1).min(z_hi);
                        let sub_len = (chunk_z_end - z + 1) as usize;
                        let mut todo = untested_bits_u64(tested, index, sub_len);
                        if todo == 0
                            || (all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none())
                        {
                            z = chunk_z_end + 1;
                            index += sub_len;
                            continue;
                        }
                        let mut boundary_check: Option<(BlockPos, usize, BlockState, usize, bool)> = None;
                        let mut slow_write: Option<(BlockPos, BlockState)> = None;
                        let mut set_mask = 0u64;
                        let base_z = z;
                        let mut next_z = chunk_z_end + 1;
                        let mut next_index = index + sub_len;
                        {
                            let sec = region.section_in_region_mut(cx, cz, sec_idx);
                            while todo != 0 {
                                let k = todo.trailing_zeros() as usize;
                                todo &= todo - 1;
                                let cur_z = base_z + k as i32;
                                let inside = if cur_z >= z_in_lo && cur_z <= z_in_hi {
                                    true
                                } else {
                                    let zd = (cur_z as f64 + 0.5 - zz) / r;
                                    xy2 + zd * zd < 1.0
                                };
                                if inside {
                                    set_mask |= 1u64 << k;
                                    let lz = (cur_z & 15) as usize;
                                    let slot = yx_off | (lz << 4);
                                    let raw = sec[slot];
                                    if all_reject_air && raw == 0 {
                                        continue;
                                    }
                                    let block_state = BlockState(raw);
                                    let ore_pos = BlockPos::new(x, y, cur_z);
                                    let interior = interior_xy && lz > 0 && lz < 15;
                                    for (ti, target_state) in config.target_states.iter().enumerate() {
                                        if target_state.target.test_at(block_state, ore_pos, random) {
                                            if should_skip_air_check(random, discard_chance) {
                                                if HeightmapType::opaque_mask(block_state) == target_masks[ti]
                                                    && !block_state.physics().has_block_entity
                                                {
                                                    sec[slot] = target_state.state.0;
                                                    placed += 1;
                                                } else {
                                                    slow_write = Some((ore_pos, target_state.state));
                                                }
                                                break;
                                            } else if interior {
                                                let adj_air = BlockState(sec[slot - 256]).is_air()
                                                    || BlockState(sec[slot + 256]).is_air()
                                                    || BlockState(sec[slot - 16]).is_air()
                                                    || BlockState(sec[slot + 16]).is_air()
                                                    || BlockState(sec[slot - 1]).is_air()
                                                    || BlockState(sec[slot + 1]).is_air();
                                                if !adj_air {
                                                    if HeightmapType::opaque_mask(block_state) == target_masks[ti]
                                                        && !block_state.physics().has_block_entity
                                                    {
                                                        sec[slot] = target_state.state.0;
                                                        placed += 1;
                                                    } else {
                                                        slow_write = Some((ore_pos, target_state.state));
                                                    }
                                                    break;
                                                }
                                            } else {
                                                let inplace_ok = HeightmapType::opaque_mask(block_state)
                                                    == target_masks[ti]
                                                    && !block_state.physics().has_block_entity;
                                                boundary_check = Some((ore_pos, ti, block_state, slot, inplace_ok));
                                                break;
                                            }
                                        }
                                    }
                                    if slow_write.is_some() || boundary_check.is_some() {
                                        next_z = cur_z + 1;
                                        next_index = index + k + 1;
                                        break;
                                    }
                                }
                            }
                        }
                        set_bits_u64(tested, index, sub_len, set_mask);
                        if let Some((ore_pos, state)) = slow_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        } else if let Some((ore_pos, start_ti, block_state, slot, inplace_ok)) = boundary_check {
                            if !region.is_adjacent_to_air_direct(ore_pos) {
                                let state = config.target_states[start_ti].state;
                                if inplace_ok {
                                    region.section_in_region_mut(cx, cz, sec_idx)[slot] = state.0;
                                } else {
                                    region.set_block(ore_pos, state, 2);
                                }
                                placed += 1;
                            } else {
                                for target_state in &config.target_states[start_ti + 1..] {
                                    if target_state.target.test_at(block_state, ore_pos, random)
                                        && (should_skip_air_check(random, discard_chance)
                                            || !region.is_adjacent_to_air_direct(ore_pos))
                                    {
                                        region.set_block(ore_pos, target_state.state, 2);
                                        placed += 1;
                                        break;
                                    }
                                }
                            }
                        }
                        z = next_z;
                        index = next_index;
                    }
                } else {
                    while z <= z_hi {
                        let cz = z >> 4;
                        let chunk_z_end = (((cz + 1) << 4) - 1).min(z_hi);
                        let sub_len = (chunk_z_end - z + 1) as usize;
                        if span_all_tested(tested, index, sub_len)
                            || (all_reject_air && region.section_in_region_opt(cx, cz, sec_idx).is_none())
                        {
                            z = chunk_z_end + 1;
                            index += sub_len;
                            continue;
                        }
                        let mut pending_write: Option<(BlockPos, BlockState)> = None;
                        {
                            let sec = region.section_in_region(cx, cz, sec_idx);
                            while z <= chunk_z_end {
                                let word = index >> 6;
                                let bit = 1u64 << (index & 63);
                                if (tested[word] & bit) == 0 {
                                    let zd = (z as f64 + 0.5 - zz) / r;
                                    if xy2 + zd * zd < 1.0 {
                                        tested[word] |= bit;
                                        let lz = (z & 15) as usize;
                                        let raw = sec[yx_off | (lz << 4)];
                                        if all_reject_air && raw == 0 {
                                            z += 1;
                                            index += 1;
                                            continue;
                                        }
                                        let block_state = BlockState(raw);
                                        let ore_pos = BlockPos::new(x, y, z);
                                        for target_state in &config.target_states {
                                            if target_state.target.test_at(block_state, ore_pos, random) {
                                                if should_skip_air_check(random, discard_chance)
                                                    || !region.is_adjacent_to_air_direct(ore_pos)
                                                {
                                                    pending_write = Some((ore_pos, target_state.state));
                                                    break;
                                                }
                                            }
                                        }
                                        if pending_write.is_some() {
                                            z += 1;
                                            index += 1;
                                            break;
                                        }
                                    }
                                }
                                z += 1;
                                index += 1;
                            }
                        }
                        if let Some((ore_pos, state)) = pending_write {
                            region.set_block(ore_pos, state, 2);
                            placed += 1;
                        }
                    }
                }
            }
        }
    }
    ORE_TESTED_SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if tested_vec.capacity() <= 8192 {
                *guard = tested_vec;
            }
        }
    });
    placed > 0
}

#[cfg(test)]
mod ore_z_span_tests {
    use super::*;
    use mc_random::RandomSource;

    /// Reference span: the pre-elision exact f64-sqrt computation.
    fn orig_span(zz: f64, r: f64, xy2: f64, z_min: i32, z_max: i32) -> (i32, i32) {
        let half_z = (1.0 - xy2).sqrt() * r + 1.0;
        (
            crate::mth::floor(zz - half_z).max(z_min),
            crate::mth::floor(zz + half_z).min(z_max),
        )
    }

    /// Alternative: never tighten.
    fn full_span(_zz: f64, _r: f64, _xy2: f64, z_min: i32, z_max: i32) -> (i32, i32) {
        (z_min, z_max)
    }

    /// Alternative: polynomial upper bound for `sqrt(1 - t)` on `[0, 1]`.
    /// The Taylor coefficients of `sqrt(1 - t)` past the constant term are
    /// all negative, so every truncation is an upper bound; this quartic
    /// truncation is additionally padded by the caller's `+1.0` widening.
    fn poly_span(zz: f64, r: f64, xy2: f64, z_min: i32, z_max: i32) -> (i32, i32) {
        let t = xy2;
        let s = 1.0 - t * (0.5 + t * (0.125 + t * (0.0625 + t * 0.0390625)));
        let half_z = s * r + 1.0;
        (
            crate::mth::floor(zz - half_z).max(z_min),
            crate::mth::floor(zz + half_z).min(z_max),
        )
    }

    /// Alternative: f32 sqrt (subtraction in f64 first, so the cast keeps
    /// relative accuracy) with doubled padding.
    fn f32_span(zz: f64, r: f64, xy2: f64, z_min: i32, z_max: i32) -> (i32, i32) {
        let half_z = ((1.0 - xy2) as f32).sqrt() as f64 * r + 2.0;
        (
            crate::mth::floor(zz - half_z).max(z_min),
            crate::mth::floor(zz + half_z).min(z_max),
        )
    }

    fn in_span(z: i32, span: (i32, i32)) -> bool {
        span.0 <= z && z <= span.1
    }

    /// The production span never drops an exact-disc voxel, never widens
    /// past the clamped range, and never narrows the original span. The
    /// same disc-superset property is checked for the polynomial and f32
    /// bench alternatives over the swept ranges.
    #[test]
    fn ore_z_span_never_drops_exact_voxel() {
        // (zz, r, clamp_lo, clamp_hi): fractional/negative/large/boundary
        // centres, tiny radii, a huge radius on a wide range (exact path)
        // and on a tiny clamped range (elision path), near i32 extremes.
        let cases: [(f64, f64, i32, i32); 11] = [
            (0.0, 0.5, -10, 10),
            (0.5, 1.0, -10, 10),
            (-0.5, 2.75, -10, 10),
            (100.999999, 3.25, 90, 110),
            (-12345.678, 8.0, -12360, -12330),
            (29_999_999.75, 4.5, 29_999_990, 30_000_010),
            (-29_999_999.25, 64.0, -30_000_100, -29_999_900),
            (1_000_000.3, 1000.0, 999_000, 1_001_000),
            (1_000_000.3, 1000.0, 999_998, 1_000_002),
            (2_147_483_646.5, 2.0, 2_147_483_640, i32::MAX),
            (-2_147_483_647.5, 2.0, i32::MIN, -2_147_483_640),
        ];
        for &(zz, r, clamp_lo, clamp_hi) in &cases {
            let z_min = crate::mth::floor(zz - r).max(clamp_lo);
            let z_max = crate::mth::floor(zz + r).min(clamp_hi);
            if z_min > z_max {
                continue;
            }
            for xy2 in [0.0f64, 0.1, 0.5, 0.9, 0.999999, 0.999999999] {
                let prod = ore_z_span(zz, r, xy2, z_min, z_max);
                let orig = orig_span(zz, r, xy2, z_min, z_max);
                let poly = poly_span(zz, r, xy2, z_min, z_max);
                let f32s = f32_span(zz, r, xy2, z_min, z_max);
                for span in [prod, poly, f32s] {
                    assert!(
                        span.0 >= z_min && span.1 <= z_max,
                        "span escapes clamp: {span:?}"
                    );
                }
                assert!(
                    prod.0 <= orig.0 && prod.1 >= orig.1,
                    "prod {prod:?} narrows orig {orig:?} (zz={zz} r={r} xy2={xy2})"
                );
                let mut z = z_min;
                loop {
                    let zd = (z as f64 + 0.5 - zz) / r;
                    if xy2 + zd * zd < 1.0 {
                        assert!(
                            in_span(z, prod),
                            "prod drops z={z} (zz={zz} r={r} xy2={xy2})"
                        );
                        assert!(
                            in_span(z, poly),
                            "poly drops z={z} (zz={zz} r={r} xy2={xy2})"
                        );
                        assert!(
                            in_span(z, f32s),
                            "f32 drops z={z} (zz={zz} r={r} xy2={xy2})"
                        );
                    }
                    if z == z_max {
                        break;
                    }
                    z += 1;
                }
            }
        }
        // Polynomial bound really is an upper bound on the swept grid.
        for k in 0..=1000u32 {
            let t = k as f64 / 1000.0;
            let s = 1.0 - t * (0.5 + t * (0.125 + t * (0.0625 + t * 0.0390625)));
            assert!((1.0 - t).sqrt() <= s + 1e-12, "poly below sqrt at t={t}");
        }
    }

    #[test]
    fn ore_z_span_threshold_boundary() {
        // Width 8 (105 - 97): elided to the full clamped range.
        assert_eq!(ore_z_span(100.5, 20.0, 0.99, 97, 105), (97, 105));
        assert_eq!(orig_span(100.5, 20.0, 0.99, 97, 105), (97, 103));
        // Width 9: original exact span, unchanged.
        assert_eq!(ore_z_span(100.5, 20.0, 0.99, 96, 105), (97, 103));
        assert_eq!(
            ore_z_span(100.5, 20.0, 0.99, 96, 105),
            orig_span(100.5, 20.0, 0.99, 96, 105)
        );
        // Single-voxel and empty-adjacent spans stay sane.
        assert_eq!(ore_z_span(0.5, 1.0, 0.0, 7, 7), (7, 7));
        assert_eq!(ore_z_span(0.5, 1.0, 0.999999, 7, 8), (7, 8));
    }

    /// RNG/bitset parity model: two overlapping blobs scanned in production
    /// order (x, then y, then z ascending), tested bit set and one RNG draw
    /// consumed only on exact-disc hits. Elided and original spans must
    /// produce the identical hit/draw sequence, proving widening cannot
    /// shift draws for later blobs.
    #[test]
    fn ore_z_span_rng_and_tested_bitset_parity() {
        let mut results: Vec<Vec<(i32, i32, i32, f32)>> = Vec::new();
        for use_prod in [false, true] {
            let mut random = RandomSource::create(20260930);
            let mut tested = vec![false; 9 * 9 * 9];
            let mut hits: Vec<(i32, i32, i32, f32)> = Vec::new();
            for (cx, cy, cz, r) in [(0.37f64, -0.73f64, 1.29f64, 2.6f64), (1.1, 0.2, -0.9, 1.4)] {
                let z_min = crate::mth::floor(cz - r).max(-4);
                let z_max = crate::mth::floor(cz + r).min(4);
                for x in -4..=4 {
                    let xd = (x as f64 + 0.5 - cx) / r;
                    let xd2 = xd * xd;
                    if xd2 >= 1.0 {
                        continue;
                    }
                    for y in -4..=4 {
                        let yd = (y as f64 + 0.5 - cy) / r;
                        let xy2 = xd2 + yd * yd;
                        if xy2 >= 1.0 {
                            continue;
                        }
                        let (z_lo, z_hi) = if use_prod {
                            ore_z_span(cz, r, xy2, z_min, z_max)
                        } else {
                            orig_span(cz, r, xy2, z_min, z_max)
                        };
                        for z in z_lo..=z_hi {
                            let idx = (((x + 4) * 9 + (y + 4)) * 9 + (z + 4)) as usize;
                            if tested[idx] {
                                continue;
                            }
                            let zd = (z as f64 + 0.5 - cz) / r;
                            if xy2 + zd * zd < 1.0 {
                                tested[idx] = true;
                                hits.push((x, y, z, random.next_float()));
                            }
                        }
                    }
                }
            }
            hits.push((i32::MAX, 0, 0, random.next_float()));
            results.push(hits);
        }
        assert!(results[0].len() > 10, "model must actually hit voxels");
        assert_eq!(results[0], results[1]);
    }

    #[inline(always)]
    fn bench_span_hits<F>(cols: &[(f64, f64, f64, i32, i32)], span: F, repeats: usize) -> u64
    where
        F: Fn(f64, f64, f64, i32, i32) -> (i32, i32),
    {
        let mut total = 0u64;
        for _ in 0..repeats {
            let mut hits = 0u64;
            for &(zz, r, xy2, z_min, z_max) in cols {
                let (lo, hi) = span(zz, r, xy2, z_min, z_max);
                let mut z = lo;
                while z <= hi {
                    let zd = (z as f64 + 0.5 - zz) / r;
                    if xy2 + zd * zd < 1.0 {
                        hits += 1;
                    }
                    z += 1;
                }
            }
            total = total.wrapping_add(std::hint::black_box(hits));
        }
        total
    }

    fn bench_columns(r: f64) -> Vec<(f64, f64, f64, i32, i32)> {
        let (cx, cy, cz) = (100.37f64, -40.62f64, 77.62f64);
        let z_min = crate::mth::floor(cz - r).max(16);
        let z_max = crate::mth::floor(cz + r).min(140);
        let mut cols = Vec::new();
        for x in crate::mth::floor(cx - r)..=crate::mth::floor(cx + r) {
            let xd = (x as f64 + 0.5 - cx) / r;
            let xd2 = xd * xd;
            if xd2 >= 1.0 {
                continue;
            }
            for y in crate::mth::floor(cy - r)..=crate::mth::floor(cy + r) {
                let yd = (y as f64 + 0.5 - cy) / r;
                let xy2 = xd2 + yd * yd;
                if xy2 >= 1.0 {
                    continue;
                }
                cols.push((cz, r, xy2, z_min, z_max));
            }
        }
        cols
    }

    // Isolated model of the discard specialization split: `skip` stands in
    // for `should_skip_air_check`, `adj_air` for the adjacency test.
    #[inline(always)]
    fn model_split(data: &[u32], discard_active: bool, repeats: usize) -> u64 {
        let mut total = 0u64;
        for _ in 0..repeats {
            let mut c = 0u64;
            if discard_active {
                for &v in data {
                    if (v & 1) == 0 || ((v >> 8) & 3) != 0 {
                        c += 1;
                    }
                }
            } else {
                for &v in data {
                    let _ = v;
                    c += 1;
                }
            }
            total = total.wrapping_add(std::hint::black_box(c));
        }
        total
    }

    #[inline(always)]
    fn model_nosplit(data: &[u32], discard_active: bool, repeats: usize) -> u64 {
        let mut total = 0u64;
        for _ in 0..repeats {
            let mut c = 0u64;
            for &v in data {
                if !discard_active || (v & 1) == 0 || ((v >> 8) & 3) != 0 {
                    c += 1;
                }
            }
            total = total.wrapping_add(std::hint::black_box(c));
        }
        total
    }

    /// Ignored release A/B bench: span candidates (original f64 sqrt, full,
    /// polynomial upper bound, f32+padding, production elision) exercised
    /// through the exact inner disc loop, plus split vs no-split discard
    /// dispatch. Run:
    /// `cargo test --release -p mc-worldgen ore_z_span_tests::wave_bench_ore -- --ignored --nocapture`
    #[test]
    #[ignore = "wave bench: run with --release --ignored --nocapture"]
    fn wave_bench_ore() {
        use std::time::{Duration, Instant};
        let names = ["orig_f64", "full", "poly", "f32_pad", "prod_elide8"];
        for r in [1.0f64, 3.0, 8.0, 24.0] {
            let cols = bench_columns(r);
            assert!(!cols.is_empty(), "r={r}");
            let visits: usize = cols.iter().map(|c| (c.4 - c.3 + 1) as usize).sum();
            let repeats = (600_000 / visits.max(1)).clamp(20, 50_000);
            let mut elapsed = [Duration::ZERO; 5];
            let mut totals = [0u64; 5];
            for _round in 0..3 {
                let mut expected: Option<u64> = None;
                for ci in 0..5 {
                    let start = Instant::now();
                    let hits = match ci {
                        0 => bench_span_hits(&cols, orig_span, repeats),
                        1 => bench_span_hits(&cols, full_span, repeats),
                        2 => bench_span_hits(&cols, poly_span, repeats),
                        3 => bench_span_hits(&cols, f32_span, repeats),
                        _ => bench_span_hits(&cols, ore_z_span, repeats),
                    };
                    elapsed[ci] += start.elapsed();
                    totals[ci] = totals[ci].wrapping_add(std::hint::black_box(hits));
                    match expected {
                        None => expected = Some(hits),
                        Some(e) => assert_eq!(hits, e, "parity r={r} cand={}", names[ci]),
                    }
                }
            }
            for ci in 0..5 {
                println!(
                    "wave_bench_ore r={r} {}: {:.3} ms (cols={} repeats={repeats} x3 rounds) total_hits={}",
                    names[ci],
                    elapsed[ci].as_secs_f64() * 1e3,
                    cols.len(),
                    totals[ci]
                );
            }
        }
        // Split vs no-split discard specialization dispatch.
        let data: Vec<u32> = (0..4096u32)
            .map(|i| i.wrapping_mul(2_654_435_761) ^ (i << 7))
            .collect();
        let repeats = 600usize;
        let mut elapsed_split = [Duration::ZERO; 2];
        let mut elapsed_nosplit = [Duration::ZERO; 2];
        for _round in 0..3 {
            for (mi, &active) in [true, false].iter().enumerate() {
                let t0 = Instant::now();
                let hs = model_split(&data, active, repeats);
                elapsed_split[mi] += t0.elapsed();
                let t1 = Instant::now();
                let hn = model_nosplit(&data, active, repeats);
                elapsed_nosplit[mi] += t1.elapsed();
                assert_eq!(
                    std::hint::black_box(hs),
                    std::hint::black_box(hn),
                    "discard model active={active}"
                );
            }
        }
        for (mi, &active) in [true, false].iter().enumerate() {
            println!(
                "wave_bench_ore discard_split active={active}: split {:.3} ms, nosplit {:.3} ms (repeats={repeats} x3 rounds)",
                elapsed_split[mi].as_secs_f64() * 1e3,
                elapsed_nosplit[mi].as_secs_f64() * 1e3
            );
        }
    }
}
