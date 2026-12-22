//! `feature/LakeFeature` + `LakeFeature.Configuration`.

use mc_data::block::BlockState;
use serde_json::Value;

use crate::feature::predicates::BlockPredicate;
use crate::feature::states::BlockStateProvider;
use crate::feature::{FeaturePlaceContext, PosExt};

/// `LakeFeature.Configuration` (`LakeFeature`).
#[derive(Clone, Debug)]
pub struct LakeConfiguration {
    pub fluid: BlockStateProvider,
    pub barrier: BlockStateProvider,
    /// `can_place_feature` gate on the outline pass (`LakeFeature`).
    pub can_place_feature: BlockPredicate,
    /// `can_replace_with_air_or_fluid` (`LakeFeature`).
    pub can_replace_with_air_or_fluid: BlockPredicate,
    /// `can_replace_with_barrier` (`LakeFeature`).
    pub can_replace_with_barrier: BlockPredicate,
}

impl LakeConfiguration {
    /// `LakeFeature.Configuration.CODEC` (`LakeFeature`): all
    /// five fields are required (no defaults in the vanilla codec).
    pub fn parse(v: &Value) -> Self {
        Self {
            fluid: BlockStateProvider::parse(&v["fluid"]),
            barrier: BlockStateProvider::parse(&v["barrier"]),
            can_place_feature: BlockPredicate::parse(&v["can_place_feature"]),
            can_replace_with_air_or_fluid: BlockPredicate::parse(
                &v["can_replace_with_air_or_fluid"],
            ),
            can_replace_with_barrier: BlockPredicate::parse(&v["can_replace_with_barrier"]),
        }
    }
}

/// `LakeFeature.AIR` = `Blocks.CAVE_AIR.defaultBlockState()`
/// (`LakeFeature`).
fn air() -> BlockState {
    crate::feature::blocks::block("minecraft:cave_air")
}

/// `LakeFeature.place` (`LakeFeature`).
pub fn place_lake(ctx: &mut FeaturePlaceContext, config: &LakeConfiguration) -> bool {
    let mut origin = ctx.origin;
    if origin.y <= ctx.worldgen.min_y + 4 {
        return false;
    }
    origin = origin.offset(-8, -4, -8);
    // `boolean[] grid = new boolean[2048]` indexed `(xx * 16 + zz) * 8 + yy`.
    let mut grid = [false; 2048];
    let idx = |xx: usize, zz: usize, yy: usize| (xx * 16 + zz) * 8 + yy;
    let spots = ctx.random.next_int_bound(4) + 4;
    for _ in 0..spots {
        let xr = ctx.random.next_double() * 6.0 + 3.0;
        let yr = ctx.random.next_double() * 4.0 + 2.0;
        let zr = ctx.random.next_double() * 6.0 + 3.0;
        let xp = ctx.random.next_double() * (16.0 - xr - 2.0) + 1.0 + xr / 2.0;
        let yp = ctx.random.next_double() * (8.0 - yr - 4.0) + 2.0 + yr / 2.0;
        let zp = ctx.random.next_double() * (16.0 - zr - 2.0) + 1.0 + zr / 2.0;
        for xx in 1..15usize {
            for zz in 1..15usize {
                for yy in 1..7usize {
                    let xd = (xx as f64 - xp) / (xr / 2.0);
                    let yd = (yy as f64 - yp) / (yr / 2.0);
                    let zd = (zz as f64 - zp) / (zr / 2.0);
                    let d = xd * xd + yd * yd + zd * zd;
                    if d < 1.0 {
                        grid[idx(xx, zz, yy)] = true;
                    }
                }
            }
        }
    }
    let fluid = config.fluid.get_state(ctx.level, ctx.random, origin);
    for xx in 0..16usize {
        for zz in 0..16usize {
            for yy in 0..8usize {
                let check = !grid[idx(xx, zz, yy)]
                    && ((xx < 15 && grid[idx(xx + 1, zz, yy)])
                        || (xx > 0 && grid[idx(xx - 1, zz, yy)])
                        || (zz < 15 && grid[idx(xx, zz + 1, yy)])
                        || (zz > 0 && grid[idx(xx, zz - 1, yy)])
                        || (yy < 7 && grid[idx(xx, zz, yy + 1)])
                        || (yy > 0 && grid[idx(xx, zz, yy - 1)]));
                if check {
                    // `LakeFeature` (offsetPos hoist + the
                    // `canPlaceFeature` gate is new in 26.2).
                    let offset_pos = origin.offset(xx as i32, yy as i32, zz as i32);
                    let block_state = ctx.get_block_state(offset_pos);
                    if yy >= 4 && block_state.physics().liquid {
                        return false;
                    }
                    if yy < 4 && !block_state.physics().solid && block_state != fluid {
                        return false;
                    }
                    if !config.can_place_feature.test(ctx.level, offset_pos) {
                        return false;
                    }
                }
            }
        }
    }
    for xx in 0..16usize {
        for zz in 0..16usize {
            for yy in 0..8usize {
                if grid[idx(xx, zz, yy)] {
                    let place_pos = origin.offset(xx as i32, yy as i32, zz as i32);
                    if config.can_replace_with_air_or_fluid.test(ctx.level, place_pos) {
                        let place_air = yy >= 4;
                        ctx.level
                            .set_block(place_pos, if place_air { air() } else { fluid }, 2);
                        if place_air {
                            ctx.mark_above_for_post_processing(place_pos);
                        }
                    }
                }
            }
        }
    }
    let barrier = config.barrier.get_state(ctx.level, ctx.random, origin);
    if !barrier.is_air() {
        for xx in 0..16usize {
            for zz in 0..16usize {
                for yy in 0..8usize {
                    let check = !grid[idx(xx, zz, yy)]
                        && ((xx < 15 && grid[idx(xx + 1, zz, yy)])
                            || (xx > 0 && grid[idx(xx - 1, zz, yy)])
                            || (zz < 15 && grid[idx(xx, zz + 1, yy)])
                            || (zz > 0 && grid[idx(xx, zz - 1, yy)])
                            || (yy < 7 && grid[idx(xx, zz, yy + 1)])
                            || (yy > 0 && grid[idx(xx, zz, yy - 1)]));
                    if check && (yy < 4 || ctx.random.next_int_bound(2) != 0) {
                        // `LakeFeature` (offset hoist; the
                        // `LAVA_POOL_STONE_CANNOT_REPLACE` tag test becomes the
                        // `canReplaceWithBarrier` predicate).
                        let offset = origin.offset(xx as i32, yy as i32, zz as i32);
                        let block_state = ctx.get_block_state(offset);
                        if block_state.physics().solid
                            && config.can_replace_with_barrier.test(ctx.level, offset)
                        {
                            let barrier_pos = offset;
                            ctx.level.set_block(barrier_pos, barrier, 2);
                            ctx.mark_above_for_post_processing(barrier_pos);
                        }
                    }
                }
            }
        }
    }
    if crate::feature::blocks::fluid_state_of(fluid).is_water() {
        for xx in 0..16i32 {
            for zz in 0..16i32 {
                let offset = origin.offset(xx, 4, zz);
                let biome = ctx.level.get_biome(offset);
                if crate::feature::climate::should_freeze_with(
                    &ctx.worldgen.climates,
                    ctx.level,
                    biome,
                    offset,
                    ctx.worldgen.sea_level,
                    false,
                ) && config
                    .can_replace_with_air_or_fluid
                    .test(ctx.level, offset)
                {
                    ctx.level.set_block(
                        offset,
                        crate::feature::blocks::block("minecraft:ice"),
                        2,
                    );
                }
            }
        }
    }
    true
}
