//! `feature/DiskFeature` + `configurations/DiskConfiguration`.

use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::predicates::BlockPredicate;
use crate::feature::providers::IntProvider;
use crate::feature::states::BlockStateProvider;
use crate::feature::{FeaturePlaceContext, PosExt};

/// `DiskConfiguration` (`DiskConfiguration`).
#[derive(Clone, Debug)]
pub struct DiskConfiguration {
    pub state_provider: BlockStateProvider,
    pub target: BlockPredicate,
    pub radius: IntProvider,
    pub half_height: i32,
}

impl DiskConfiguration {
    pub fn parse(v: &Value) -> Self {
        Self {
            state_provider: BlockStateProvider::parse(&v["state_provider"]),
            target: BlockPredicate::parse(&v["target"]),
            radius: IntProvider::parse(&v["radius"]),
            half_height: v["half_height"].as_i64().unwrap() as i32,
        }
    }
}

/// `DiskFeature.place` (`DiskFeature`).
pub fn place_disk(ctx: &mut FeaturePlaceContext, config: &DiskConfiguration) -> bool {
    let origin = ctx.origin;
    let mut placed_any = false;
    let origin_y = origin.y;
    let top = origin_y + config.half_height;
    let bottom = origin_y - config.half_height - 1;
    let r = config.radius.sample(ctx.random);
    // `BlockPos.betweenClosed(origin.offset(-r, 0, -r), origin.offset(r, 0, r))`
    // (`DiskFeature`) walks `BlockPos.betweenClosed`'s cursor
    // (`BlockPos`): `x = index % width`, then `y`, then `z`
    // vary slowest — so z is the outer loop and x the inner one. The column
    // order is observable: each accepted column draws from the shared feature
    // RNG (`stateProvider.getOptionalState`), so an x-outer sweep shifts every
    // later write of the disk.
    for z in origin.z - r..=origin.z + r {
        for x in origin.x - r..=origin.x + r {
            let xd = x - origin.x;
            let zd = z - origin.z;
            if xd * xd + zd * zd <= r * r
                && place_column(ctx, config, top, bottom, BlockPos::new(x, 0, z))
            {
                placed_any = true;
            }
        }
    }
    placed_any
}

/// `DiskFeature.placeColumn` (`DiskFeature`).
fn place_column(
    ctx: &mut FeaturePlaceContext,
    config: &DiskConfiguration,
    top: i32,
    bottom: i32,
    column: BlockPos,
) -> bool {
    let mut placed_any = false;
    let mut placed_above = false;
    let mut pos = column;
    let mut y = top;
    while y > bottom {
        pos = pos.at_y(y);
        if config.target.test(ctx.level, pos) {
            let state = config
                .state_provider
                .get_optional_state(ctx.level, ctx.random, pos);
            if let Some(state) = state {
                // `level.setBlock(pos, state, 2)` (`DiskFeature`).
                ctx.level.set_block(pos, state, 2);
                if !placed_above {
                    ctx.mark_above_for_post_processing(pos);
                }
                placed_any = true;
                placed_above = true;
            }
        } else {
            placed_above = false;
        }
        y -= 1;
    }
    placed_any
}
