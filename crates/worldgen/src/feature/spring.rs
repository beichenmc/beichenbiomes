//! `feature/SpringFeature` + `configurations/SpringConfiguration`.

use serde_json::Value;

use crate::feature::blocks::{set_prop, BlockSet};
use crate::feature::{FeaturePlaceContext, PosExt};

/// `SpringConfiguration` (`SpringConfiguration`). `state` is a
/// `FluidState.CODEC` in vanilla; its `createLegacyBlock`
/// (`FluidState.createLegacyBlock`, `FluidState`) is the fluid
/// block state, which the JSON spells out (`{"Name": "minecraft:water", ...}`).
#[derive(Clone, Debug)]
pub struct SpringConfiguration {
    pub state: mc_data::block::BlockState,
    pub requires_block_below: bool,
    pub rock_count: i32,
    pub hole_count: i32,
    pub valid_blocks: BlockSet,
}

impl SpringConfiguration {
    pub fn parse(v: &Value) -> Self {
        Self {
            // `FluidState.CODEC` (not `BlockState.CODEC`): the block form comes
            // from `FluidState.createLegacyBlock()` (`FluidState`),
            // i.e. the fluid block with its `level` mapped across.
            state: fluid_state_to_block(&v["state"]),
            requires_block_below: v["requires_block_below"].as_bool().unwrap_or(true),
            rock_count: v["rock_count"].as_i64().unwrap_or(4) as i32,
            hole_count: v["hole_count"].as_i64().unwrap_or(1) as i32,
            valid_blocks: BlockSet::parse(&v["valid_blocks"]),
        }
    }
}

/// `SpringFeature.place` (`SpringFeature`).
pub fn place_spring(ctx: &mut FeaturePlaceContext, config: &SpringConfiguration) -> bool {
    let origin = ctx.origin;
    let valid = |state: mc_data::block::BlockState| config.valid_blocks.matches_state(state);
    if !valid(ctx.get_block_state(origin.above(1))) {
        return false;
    }
    let below_state = ctx.get_block_state(origin.below(1));
    if config.requires_block_below && !valid(below_state) {
        return false;
    }
    let current_state = ctx.get_block_state(origin);
    if !current_state.is_air() && !valid(current_state) {
        return false;
    }
    // Fused single pass over the 5 neighbors, reusing `below_state` (6 reads vs 11, `FG6`).
    let mut rock_count = 0;
    let mut hole_count = 0;
    for state in [
        ctx.get_block_state(origin.west(1)),
        ctx.get_block_state(origin.east(1)),
        ctx.get_block_state(origin.north(1)),
        ctx.get_block_state(origin.south(1)),
        below_state,
    ] {
        if valid(state) {
            rock_count += 1;
        }
        if state.is_air() {
            hole_count += 1;
        }
    }
    if rock_count == config.rock_count && hole_count == config.hole_count {
        // `level.setBlock(origin, state.createLegacyBlock(), 2)` then
        // `level.scheduleTick(origin, state.getType(), 0)` (`SpringFeature`).
        ctx.level.set_block(origin, config.state, 2);
        ctx.level.schedule_fluid_tick(origin);
        return true;
    }
    false
}

/// `FluidState.CODEC` → `FluidState.createLegacyBlock()`
/// (`FluidState`): the fluid registry's `Name` resolved to its
/// legacy *block* state — `EmptyFluid.createLegacyBlock` is air
/// (`EmptyFluid`), `flowing_water`/`flowing_lava` are the same
/// legacy block as their source fluid, and the fluid `level` maps through
/// `FlowingFluid.getLegacyLevel` (`FlowingFluid`: a source —
/// `LEVEL` 8, the state definition default — is legacy level 0).
fn fluid_state_to_block(v: &serde_json::Value) -> mc_data::block::BlockState {
    // 26.3+ writes the fluid as a state object (`{"id": ..., "properties": ...}`,
    // `StateHolder.codec`); 26.2 wrote `{"Name": ..., "Properties": ...}`.
    // 26.4 merged `flowing_water`/`flowing_lava` into `water`/`lava` with a
    // boolean `source` property (`"true"` = source, `"false"` = flowing).
    if let Some(id) = v["id"].as_str() {
        let level: i32 = v["properties"]["level"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8);
        let falling = v["properties"]["falling"].as_str() == Some("true");
        let source = v["properties"]["source"].as_str().map(|s| s == "true");
        return fluid_legacy_block(id, level, falling, source);
    }
    let name = v["Name"].as_str().unwrap();
    let level: i32 = v["Properties"]["level"]
        .as_str()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8);
    let falling = v["Properties"]["falling"].as_str() == Some("true");
    let source = v["Properties"]["source"].as_str().map(|s| s == "true");
    fluid_legacy_block(name, level, falling, source)
}

/// `FluidState.createLegacyBlock` for a fluid registry id. Sources
/// (`minecraft:water`, `minecraft:lava`) are legacy level 0 whatever their
/// `falling` flag: `FlowingFluid.getLegacyLevel` returns 0 when `isSource()`
/// (`FlowingFluid`), and `FALLING` is defined on the source too
/// (`FlowingFluid`), so `minecraft:lava[falling=true]` is valid
/// data that maps to the default lava block. Flowing types (26.3 `flowing_*`
/// or 26.4 `source=false`) derive the block `level` from fluid `LEVEL` (1..8)
/// and `FALLING`.
fn fluid_legacy_block(
    fluid: &str,
    level: i32,
    falling: bool,
    source: Option<bool>,
) -> mc_data::block::BlockState {
    let block_name = match fluid {
        "minecraft:empty" => return crate::feature::blocks::block("minecraft:air"),
        "minecraft:flowing_water" | "minecraft:water" => "minecraft:water",
        "minecraft:flowing_lava" | "minecraft:lava" => "minecraft:lava",
        other => other,
    };
    let state = crate::feature::blocks::block(block_name);
    let is_flowing = match source {
        Some(false) => true,
        Some(true) => false,
        None => fluid.starts_with("minecraft:flowing_"),
    };
    if !is_flowing {
        return state;
    }
    let legacy = 8 - level.clamp(1, 8) + if falling { 8 } else { 0 };
    set_prop(state, "level", &legacy.to_string())
}
