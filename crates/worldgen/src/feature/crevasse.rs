//! `minecraft:crevasse` world-generation feature (Minecraft 26.4).
//!
//! Carves a winding, tapered fracture into exposed terrain (such as Ice Caves),
//! fills the lower basin with `fill_block` (e.g. water), and caps the surface
//! with `surface_block` (e.g. brittle ice) while checking `acceptable_barrier`
//! along the outer walls so fluid does not spill into open air.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::feature::blocks;
use crate::feature::predicates::BlockPredicate;
use crate::feature::providers::IntProvider;
use crate::feature::{FeatureLevel, FeaturePlaceContext, PosExt};

/// `CrevasseConfiguration` (`minecraft:crevasse`, 26.4).
#[derive(Clone, Debug)]
pub struct CrevasseConfiguration {
    pub acceptable_barrier: BlockPredicate,
    pub carvable_blocks: BlockPredicate,
    pub carve_depth: IntProvider,
    pub fill_depth: IntProvider,
    pub fill_block: BlockState,
    pub surface_block: BlockState,
    pub column_surface_search_range: i32,
    pub cursor_surface_search_range: i32,
    pub max_length: i32,
    pub max_width: i32,
    pub min_footprint: usize,
    pub tapering: f32,
    pub turn_factor: f32,
    pub twistiness: f32,
}

impl CrevasseConfiguration {
    pub fn parse(v: &Value) -> Self {
        Self {
            acceptable_barrier: BlockPredicate::parse(&v["acceptable_barrier"]),
            carvable_blocks: BlockPredicate::parse(&v["carvable_blocks"]),
            carve_depth: IntProvider::parse(&v["carve_depth"]),
            fill_depth: IntProvider::parse(&v["fill_depth"]),
            fill_block: blocks::state_from_json(&v["fill_block"]),
            surface_block: blocks::state_from_json(&v["surface_block"]),
            column_surface_search_range: v["column_surface_search_range"]
                .as_i64()
                .unwrap_or(8) as i32,
            cursor_surface_search_range: v["cursor_surface_search_range"]
                .as_i64()
                .unwrap_or(8) as i32,
            max_length: v["max_length"].as_i64().unwrap_or(16) as i32,
            max_width: v["max_width"].as_i64().unwrap_or(4) as i32,
            min_footprint: v["min_footprint"].as_u64().unwrap_or(10) as usize,
            tapering: v["tapering"].as_f64().unwrap_or(0.6) as f32,
            turn_factor: v["turn_factor"].as_f64().unwrap_or(0.05) as f32,
            twistiness: v["twistiness"].as_f64().unwrap_or(4.0) as f32,
        }
    }
}

/// Find the highest exposed carvable surface block at `(x, z)` within `±range` of `hint_y`.
fn find_exposed_surface(
    level: &dyn FeatureLevel,
    x: i32,
    hint_y: i32,
    z: i32,
    range: i32,
    carvable: &BlockPredicate,
) -> Option<i32> {
    let mut best: Option<(i32, i32)> = None;
    for dy in -range..=range {
        let y = hint_y + dy;
        if level.is_outside_build_height(y) || level.is_outside_build_height(y + 1) {
            continue;
        }
        let pos = BlockPos::new(x, y, z);
        if !blocks::is_air(level.get_block_state(pos.above(1))) {
            continue;
        }
        if carvable.test(level, pos) {
            let dist = dy.abs();
            if best.is_none_or(|(bd, _)| dist < bd) {
                best = Some((dist, y));
            }
        }
    }
    best.map(|(_, y)| y)
}

/// Place a winding tapered crevasse feature.
pub fn place_crevasse(ctx: &mut FeaturePlaceContext, config: &CrevasseConfiguration) -> bool {
    let origin = ctx.origin;
    let Some(start_y) = find_exposed_surface(
        &*ctx.level,
        origin.x,
        origin.y,
        origin.z,
        config.cursor_surface_search_range,
        &config.carvable_blocks,
    ) else {
        return false;
    };

    let length = config.max_length.clamp(2, 64);
    let max_half_width = (config.max_width as f32 * 0.5).max(0.5);
    let mut angle = ctx.random.next_float() * std::f32::consts::TAU;
    let mut angular_vel = 0.0f32;
    let mut cx = origin.x as f32 + 0.5;
    let mut cz = origin.z as f32 + 0.5;
    let mut cur_y = start_y;

    // Collect footprint columns `(x, z) -> surface_y`.
    let mut columns: FxHashMap<(i32, i32), i32> = FxHashMap::default();
    for step in 0..length {
        let t = if length > 1 {
            step as f32 / (length - 1) as f32
        } else {
            0.5
        };
        // Taper width smoothly toward both ends of the fissure.
        let end_dist = (2.0 * t.min(1.0 - t)).clamp(0.0, 1.0);
        let taper_factor = 1.0 - config.tapering.clamp(0.0, 1.0) * (1.0 - end_dist);
        let half_w = (max_half_width * taper_factor).max(0.5);
        let r = half_w.ceil() as i32;

        let bx = cx.floor() as i32;
        let bz = cz.floor() as i32;
        if let Some(sy) = find_exposed_surface(
            &*ctx.level,
            bx,
            cur_y,
            bz,
            config.cursor_surface_search_range,
            &config.carvable_blocks,
        ) {
            cur_y = sy;
        } else if step > 0 {
            break;
        }

        for dx in -r..=r {
            for dz in -r..=r {
                if (dx * dx + dz * dz) as f32 > half_w * half_w + 0.25 {
                    continue;
                }
                let px = bx + dx;
                let pz = bz + dz;
                if columns.contains_key(&(px, pz)) {
                    continue;
                }
                if let Some(sy) = find_exposed_surface(
                    &*ctx.level,
                    px,
                    cur_y,
                    pz,
                    config.column_surface_search_range,
                    &config.carvable_blocks,
                ) {
                    columns.insert((px, pz), sy);
                }
            }
        }

        angular_vel = angular_vel * 0.7
            + (ctx.random.next_float() * 2.0 - 1.0) * config.turn_factor * config.twistiness;
        angle += angular_vel;
        cx += angle.cos();
        cz += angle.sin();
    }

    if columns.len() < config.min_footprint {
        return false;
    }

    let carve_depth = config.carve_depth.sample(ctx.random).max(2);
    let fill_depth = config.fill_depth.sample(ctx.random).clamp(0, carve_depth - 1);
    let min_surface_y = columns.values().copied().min().unwrap_or(start_y);
    let water_top_y = (min_surface_y - (carve_depth - fill_depth)).min(min_surface_y - 1);
    let floor_y = min_surface_y - carve_depth;

    if ctx.level.is_outside_build_height(floor_y)
        || ctx.level.is_outside_build_height(floor_y - 1)
    {
        return false;
    }

    // Verify outer boundary walls satisfy `acceptable_barrier` at fluid levels so water stays contained.
    for (&(x, z), &sy) in &columns {
        if !ctx.level.ensure_can_write(BlockPos::new(x, sy, z)) {
            return false;
        }
        if !config.acceptable_barrier.test(&*ctx.level, BlockPos::new(x, floor_y - 1, z)) {
            return false;
        }
        for (nx, nz) in [(x + 1, z), (x - 1, z), (x, z + 1), (x, z - 1)] {
            if columns.contains_key(&(nx, nz)) {
                continue;
            }
            for y in floor_y..=water_top_y {
                if !config.acceptable_barrier.test(&*ctx.level, BlockPos::new(nx, y, nz)) {
                    return false;
                }
            }
        }
    }

    // Carve columns, fill basin, and cap top surface with brittle ice.
    let air = blocks::block("minecraft:air");
    let mut placed = false;
    for (&(x, z), &sy) in &columns {
        for y in floor_y..=sy {
            let pos = BlockPos::new(x, y, z);
            if !ctx.level.ensure_can_write(pos) {
                continue;
            }
            let target = if y == sy {
                config.surface_block
            } else if y <= water_top_y {
                config.fill_block
            } else {
                air
            };
            ctx.level.set_block(pos, target, 2);
            placed = true;
        }
    }
    placed
}
