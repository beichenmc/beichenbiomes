//! `world/level/biome/Biome` climate helpers the features read:
//! `getTemperature`/`getHeightAdjustedTemperature`, `shouldFreeze`,
//! `shouldSnow`, plus the three `PerlinSimplexNoise` statics
//! (`Biome`).

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;

use crate::biome_source::BiomeClimate;
use crate::feature::blocks::is_in_tag;
use crate::feature::{FeatureLevel, PosExt};
use crate::synth::PerlinSimplexNoise;

/// `Biome.TEMPERATURE_NOISE` (`Biome`):
/// `new PerlinSimplexNoise(new WorldgenRandom(new LegacyRandomSource(1234L)), [0])`.
static TEMPERATURE_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut mc_random::RandomSource::create(1234), &[0]));
/// `Biome.FROZEN_TEMPERATURE_NOISE` (`Biome`).
static FROZEN_TEMPERATURE_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut mc_random::RandomSource::create(3456), &[-2, -1, 0]));
/// `Biome.BIOME_INFO_NOISE` (`Biome`).
static BIOME_INFO_NOISE: LazyLock<PerlinSimplexNoise> =
    LazyLock::new(|| PerlinSimplexNoise::new(&mut mc_random::RandomSource::create(2345), &[0]));

/// `Biome.getBaseTemperature` + `TemperatureModifier.modifyTemperature`
/// (`Biome`, `Biome`).
pub fn get_base_temperature(biome: u16, x: i32, z: i32) -> f32 {
    get_base_temperature_with(crate::biome_source::biome_climates(), biome, x, z)
}

/// [`get_base_temperature`] against an explicit climate table (W11: the
/// overlay's, indexed by the overlaid biome ids).
pub fn get_base_temperature_with(climates: &[BiomeClimate], biome: u16, x: i32, z: i32) -> f32 {
    let climate = climates[biome as usize];
    let base = climate.temperature;
    if !climate.frozen {
        return base;
    }
    let ground_value_large_variation =
        FROZEN_TEMPERATURE_NOISE.get_value(x as f64 * 0.05, z as f64 * 0.05, false) * 7.0;
    let ground_value_edge_variation = BIOME_INFO_NOISE.get_value(x as f64 * 0.2, z as f64 * 0.2, false);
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

/// `Biome.getHeightAdjustedTemperature` (`Biome`).
pub fn get_height_adjusted_temperature(
    biome: u16,
    x: i32,
    y: i32,
    z: i32,
    sea_level: i32,
) -> f32 {
    get_height_adjusted_temperature_with(
        crate::biome_source::biome_climates(),
        biome,
        x,
        y,
        z,
        sea_level,
    )
}

/// [`get_height_adjusted_temperature`] against an explicit climate table.
pub fn get_height_adjusted_temperature_with(
    climates: &[BiomeClimate],
    biome: u16,
    x: i32,
    y: i32,
    z: i32,
    sea_level: i32,
) -> f32 {
    let adjusted_temperature = get_base_temperature_with(climates, biome, x, z);
    let snow_level = sea_level + 17;
    if y > snow_level {
        let v = (TEMPERATURE_NOISE.get_value(x as f32 as f64 / 8.0, z as f32 as f64 / 8.0, false) * 8.0)
            as f32;
        adjusted_temperature - (v + (y - snow_level) as f32) * 0.05 / 40.0
    } else {
        adjusted_temperature
    }
}

/// `Biome.warmEnoughToRain` (`Biome`).
pub fn warm_enough_to_rain(biome: u16, x: i32, y: i32, z: i32, sea_level: i32) -> bool {
    warm_enough_to_rain_with(crate::biome_source::biome_climates(), biome, x, y, z, sea_level)
}

/// [`warm_enough_to_rain`] against an explicit climate table.
pub fn warm_enough_to_rain_with(
    climates: &[BiomeClimate],
    biome: u16,
    x: i32,
    y: i32,
    z: i32,
    sea_level: i32,
) -> bool {
    get_height_adjusted_temperature_with(climates, biome, x, y, z, sea_level) >= 0.15
}

/// `Biome.coldEnoughToSnow` (`Biome`).
pub fn cold_enough_to_snow(biome: u16, x: i32, y: i32, z: i32, sea_level: i32) -> bool {
    !warm_enough_to_rain(biome, x, y, z, sea_level)
}

/// [`cold_enough_to_snow`] against an explicit climate table.
pub fn cold_enough_to_snow_with(
    climates: &[BiomeClimate],
    biome: u16,
    x: i32,
    y: i32,
    z: i32,
    sea_level: i32,
) -> bool {
    !warm_enough_to_rain_with(climates, biome, x, y, z, sea_level)
}

/// `Biome.shouldFreeze(level, pos, checkNeighbors)`
/// (`Biome`). A `WorldGenRegion` has no light engine; block light
/// is 0 during generation, so `getBrightness(BLOCK, pos) < 10` always holds.
pub fn should_freeze(
    level: &dyn FeatureLevel,
    biome: u16,
    pos: BlockPos,
    sea_level: i32,
    check_neighbors: bool,
) -> bool {
    should_freeze_with(
        crate::biome_source::biome_climates(),
        level,
        biome,
        pos,
        sea_level,
        check_neighbors,
    )
}

/// [`should_freeze`] against an explicit climate table.
pub fn should_freeze_with(
    climates: &[BiomeClimate],
    level: &dyn FeatureLevel,
    biome: u16,
    pos: BlockPos,
    sea_level: i32,
    check_neighbors: bool,
) -> bool {
    if warm_enough_to_rain_with(climates, biome, pos.x, pos.y, pos.z, sea_level) {
        return false;
    }
    if !level.is_outside_build_height(pos.y) {
        let state = level.get_block_state(pos);
        let fluid = crate::feature::blocks::fluid_state_of(state);
        // `fluidState.is(Fluids.WATER) && fluidState.isSource() && blockState.getBlock() instanceof LiquidBlock`
        // (26.4 merged `flowing_water` into `water`, so source check is required).
        if fluid.is_water()
            && state.physics().fluid_source
            && crate::feature::blocks::is_liquid_block(state)
        {
            if !check_neighbors {
                return true;
            }
            let surrounded = is_water_at(level, pos.west(1))
                && is_water_at(level, pos.east(1))
                && is_water_at(level, pos.north(1))
                && is_water_at(level, pos.south(1));
            if !surrounded {
                return true;
            }
        }
    }
    false
}

/// `LevelReader.isWaterAt` (`LevelReader`).
fn is_water_at(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    crate::feature::blocks::fluid_state_of(level.get_block_state(pos)).is_water()
}

/// Compute `(below_temp, top_temp, has_precipitation)` once for a column in `SnowAndFreezeFeature`
/// (`FG6`), sharing `get_base_temperature_with` and `TEMPERATURE_NOISE` while letting the caller
/// place `ice` before testing `snow_layer_can_survive` on the updated `below_pos`.
#[inline]
pub fn column_freeze_snow_temps_with(
    climates: &[BiomeClimate],
    biome: u16,
    top_pos: BlockPos,
    sea_level: i32,
) -> (f32, f32, bool) {
    let below_y = top_pos.y - 1;
    let climate = climates[biome as usize];
    let base_temp = get_base_temperature_with(climates, biome, top_pos.x, top_pos.z);
    let snow_level = sea_level + 17;
    let temp_noise = if top_pos.y > snow_level {
        (TEMPERATURE_NOISE.get_value(
            top_pos.x as f32 as f64 / 8.0,
            top_pos.z as f32 as f64 / 8.0,
            false,
        ) * 8.0) as f32
    } else {
        0.0
    };
    let below_temp = if below_y > snow_level {
        base_temp - (temp_noise + (below_y - snow_level) as f32) * 0.05 / 40.0
    } else {
        base_temp
    };
    let top_temp = if top_pos.y > snow_level {
        base_temp - (temp_noise + (top_pos.y - snow_level) as f32) * 0.05 / 40.0
    } else {
        base_temp
    };
    (below_temp, top_temp, climate.has_precipitation)
}

/// Freeze check given precomputed `below_temp` (`check_neighbors == false`).
#[inline]
pub fn should_freeze_at_temp(level: &dyn FeatureLevel, pos: BlockPos, below_temp: f32) -> bool {
    if below_temp >= 0.15 || level.is_outside_build_height(pos.y) {
        return false;
    }
    let state = level.get_block_state(pos);
    let fluid = crate::feature::blocks::fluid_state_of(state);
    fluid.is_water()
        && state.physics().fluid_source
        && crate::feature::blocks::is_liquid_block(state)
}

/// Snow check given precomputed `(top_temp, has_precipitation)`.
#[inline]
pub fn should_snow_at_temp(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    top_temp: f32,
    has_precipitation: bool,
) -> bool {
    if !has_precipitation || top_temp >= 0.15 || level.is_outside_build_height(pos.y) {
        return false;
    }
    let state = level.get_block_state(pos);
    (state.is_air() || crate::feature::blocks::is_block(state, "minecraft:snow"))
        && snow_layer_can_survive(level, pos)
}

/// `Biome.shouldSnow` (`Biome`) with `getPrecipitationAt`
/// (`Biome`) inlined.
pub fn should_snow(level: &dyn FeatureLevel, biome: u16, pos: BlockPos, sea_level: i32) -> bool {
    should_snow_with(crate::biome_source::biome_climates(), level, biome, pos, sea_level)
}

/// [`should_snow`] against an explicit climate table (W11: the overlay's).
pub fn should_snow_with(
    climates: &[BiomeClimate],
    level: &dyn FeatureLevel,
    biome: u16,
    pos: BlockPos,
    sea_level: i32,
) -> bool {
    let climate = climates[biome as usize];
    if !climate.has_precipitation {
        return false;
    }
    if !cold_enough_to_snow_with(climates, biome, pos.x, pos.y, pos.z, sea_level) {
        return false;
    }
    if !level.is_outside_build_height(pos.y) {
        let state = level.get_block_state(pos);
        if (state.is_air() || crate::feature::blocks::is_block(state, "minecraft:snow"))
            && snow_layer_can_survive(level, pos)
        {
            return true;
        }
    }
    false
}

/// `SnowLayerBlock.canSurvive` (`SnowLayerBlock`) for a
/// single-layer `minecraft:snow` state.
pub fn snow_layer_can_survive(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let below = level.get_block_state(pos.below(1));
    if is_in_tag(below, "minecraft:cannot_support_snow_layer") {
        return false;
    }
    if is_in_tag(below, "minecraft:support_override_snow_layer") {
        return true;
    }
    is_full_face_up(below)
        || (crate::feature::blocks::is_block(below, "minecraft:snow")
            && below.property("layers") == Some("8"))
}

/// `Block.isFaceFull(shape, Direction.UP)` (`Block`): the
/// collision shape's bounds reach `y = 1`.
fn is_full_face_up(state: BlockState) -> bool {
    let shapes = state.collision_shape();
    if shapes.is_empty() {
        return false;
    }
    let mut max_y = f64::NEG_INFINITY;
    for aabb in shapes {
        max_y = max_y.max(aabb.max_y);
    }
    max_y == 1.0
}
