//! `PointedDripstoneBlock` (`PointedDripstoneBlock`) and
//! `SulfurSpikeBlock` (`SulfurSpikeBlock`) over the shared
//! `SpeleothemBlock` (`SpeleothemBlock`) — the drip (cauldron transfer
//! + mud→clay), the speleothem placement/shape/growth machinery and the
//! fall helpers.
//!
//! NOT modelled: `animateTick`'s drip particles and sound (`PointedDripstoneBlock`),
//! which only run on the client. `Block.pushEntitiesUp` on the mud→clay conversion is
//! a no-op here: it moves an entity only when the block's collision shape changes (`Block`),
//! and mud and clay are both full cubes, so the offset shape is empty. `onProjectileHit`'s trident
//! break (`SpeleothemBlock`) is ported in `gameplay/entities.rs`.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;

use crate::access::LevelAccess;
use crate::blocks::place;
use crate::blocks::{connect, dir, falling, schedule_tick, sturdy};

/// `PointedDripstoneBlock.MAX_SEARCH_LENGTH_BETWEEN_STALACTITE_TIP_AND_CAULDRON`
/// (`PointedDripstoneBlock`) and the root-search length.
const MAX_SEARCH: i32 = 11;

fn thickness(state: BlockState) -> Option<&'static str> {
    crate::blocks::prop(state, "thickness")
}

fn tip_dir(state: BlockState) -> Option<&'static str> {
    crate::blocks::prop(state, "vertical_direction")
}

/// `SpeleothemBlock.isStalactite` (`SpeleothemBlock`).
pub fn is_stalactite(state: BlockState) -> bool {
    tip_dir(state) == Some("down")
}

/// `SpeleothemBlock.isStalagmite`.
pub fn is_stalagmite(state: BlockState) -> bool {
    tip_dir(state) == Some("up")
}

/// `SpeleothemBlock.isTip`: `TIP`, or `TIP_MERGE` when merged
/// tips count.
pub fn is_tip(state: BlockState, include_merged: bool) -> bool {
    match thickness(state) {
        Some("tip") => true,
        Some("tip_merge") => include_merged,
        _ => false,
    }
}

/// `SpeleothemBlock.isFreeHangingStalactite` (`SpeleothemBlock`):
/// a non-waterlogged stalactite `TIP`.
pub fn is_free_hanging_stalactite(state: BlockState) -> bool {
    is_stalactite(state)
        && thickness(state) == Some("tip")
        && crate::blocks::prop(state, "waterlogged") != Some("true")
}

/// `SpeleothemBlock.isStalactiteStartPos`: a stalactite whose
/// cell above is not part of the same column.
pub fn is_stalactite_start_pos(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    is_stalactite(state) && at(server, step(pos, true)).block() != state.block()
}

fn at(server: &impl crate::access::ShapeContext, pos: BlockPos) -> BlockState {
    server.get_block(pos)
}

fn step(pos: BlockPos, up: bool) -> BlockPos {
    BlockPos::new(pos.x, pos.y + if up { 1 } else { -1 }, pos.z)
}

/// `SpeleothemBlock.findBlockVertical` (`SpeleothemBlock`):
/// walk `max_steps - 1` cells from `start` (the first step first) and return
/// the first cell whose state satisfies `target`; a cell outside build
/// height or failing `path` ends the walk with none.
fn find_vertical(
    server: &impl LevelAccess,
    start: BlockPos,
    up: bool,
    path: impl Fn(BlockPos, BlockState) -> bool,
    target: impl Fn(BlockState) -> bool,
    max_steps: i32,
) -> Option<BlockPos> {
    let mut p = start;
    for _ in 1..max_steps {
        p = step(p, up);
        let state = at(server, p);
        if target(state) {
            return Some(p);
        }
        if p.y < server.min_y() || p.y >= server.max_y() || !path(p, state) {
            return None;
        }
    }
    None
}

/// `PointedDripstoneBlock.findRootBlock` (`PointedDripstoneBlock`):
/// the first cell up the column that is not the same speleothem — the block
/// the column grows from (`getFluidAboveStalactite` reads the cell above it).
pub fn find_root_block(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> Option<BlockPos> {
    let dir_up = tip_dir(state) == Some("down");
    let me = state.block();
    find_vertical(
        server,
        pos,
        dir_up,
        |_, s| s.block() == me && tip_dir(s) == tip_dir(state),
        |s| s.block() != me,
        MAX_SEARCH,
    )
}

/// `SpeleothemBlock.findTip` (`SpeleothemBlock`): the tip cell
/// of the column `pos` belongs to.
pub fn find_tip(
    server: &impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    max_steps: i32,
    include_merged: bool,
) -> Option<BlockPos> {
    if is_tip(state, include_merged) {
        return Some(pos);
    }
    let dir_up = tip_dir(state) == Some("up");
    let me = state.block();
    find_vertical(
        server,
        pos,
        dir_up,
        |_, s| s.block() == me && tip_dir(s) == tip_dir(state),
        |s| is_tip(s, include_merged) && s.block() == me,
        max_steps,
    )
}

/// `PointedDripstoneBlock.canDripThrough`: air, or a
/// non-solid-render cell with no fluid whose collision leaves the 4px
/// centre column free.
pub fn can_drip_through(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    if state.is_air() {
        return true;
    }
    // `state.isSolidRender()` — the `canOcclude` view-blocking
    // table column.
    if state.physics().is_view_blocking {
        return false;
    }
    if state.physics().has_fluid {
        return false;
    }
    // `REQUIRED_SPACE_TO_DRIP_THROUGH_NON_SOLID_BLOCK` = the 4px
    // centre column; any collision covering it blocks the drip.
    !crate::blocks::support_shape(server, pos, state).iter().any(|b| {
        b.max_x > 0.375 && b.min_x < 0.625 && b.max_z > 0.375 && b.min_z < 0.625
    })
}

/// The fluid above a stalactite (`getFluidAboveStalactite`):
/// the cell above the root block — mud counts as water unless the
/// dimension evaporates it (`EnvironmentAttributes.WATER_EVAPORATES`).
pub struct FluidInfo {
    pub pos: BlockPos,
    /// `Fluids.WATER` / `Fluids.LAVA`; empty fluids are not returned
    /// (`canFillCauldron` filters them anyway).
    pub is_water: bool,
    pub source_state: BlockState,
}

pub fn get_fluid_above_stalactite(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> Option<FluidInfo> {
    if !is_stalactite(state) {
        return None;
    }
    let root = find_root_block(server, pos, state)?;
    let above = step(root, true);
    let source_state = at(server, above);
    let evaporates = server
        .fluid_rules_at(above)
        .map_or_else(|| server.dimension_spec().water_evaporates, |r| r.evaporate_water);
    if source_state.block().name() == "minecraft:mud" && !evaporates {
        return Some(FluidInfo { pos: above, is_water: true, source_state });
    }
    let phys = source_state.physics();
    if !phys.has_fluid {
        return None;
    }
    // `getFluidAboveStalactite`: accepts only source fluid states (`phys.fluid_source == true`);
    // flowing columns return before `maybeTransferFluid`.
    if !phys.fluid_source {
        return None;
    }
    let kind = crate::fluid::FluidKind(phys.fluid_type);
    let is_water = kind == crate::fluid::FluidKind::WATER;
    if !is_water && kind != crate::fluid::FluidKind::LAVA {
        return None;
    }
    Some(FluidInfo { pos: above, is_water, source_state })
}

/// `AbstractCauldronBlock.canReceiveStalactiteDrip`
/// (`AbstractCauldronBlock`, `CauldronBlock`,
/// `LayeredCauldronBlock`): the empty cauldron takes any fluid,
/// the layered (water) one takes water while not full, the lava one never.
fn can_receive_stalactite_drip(state: BlockState, is_water: bool) -> bool {
    match state.block().name() {
        "minecraft:cauldron" => true,
        "minecraft:water_cauldron" => {
            is_water && crate::blocks::prop(state, "level").and_then(|l| l.parse::<i32>().ok()).unwrap_or(3) < 3
        }
        _ => false,
    }
}

/// `PointedDripstoneBlock.findFillableCauldronBelowStalactiteTip`
/// : the first fillable cauldron within `MAX_SEARCH` cells
/// below the tip, the path drip-through.
pub fn find_fillable_cauldron_below_tip(
    server: &impl LevelAccess,
    tip: BlockPos,
    is_water: bool,
) -> Option<BlockPos> {
    find_vertical(
        server,
        tip,
        false,
        |p, s| can_drip_through(server, p, s),
        |s| can_receive_stalactite_drip(s, is_water),
        MAX_SEARCH,
    )
}

/// `PointedDripstoneBlock.findStalactiteTipAboveCauldron`.
pub fn find_stalactite_tip_above_cauldron(server: &impl LevelAccess, pos: BlockPos) -> Option<BlockPos> {
    find_vertical(
        server,
        pos,
        true,
        |p, s| can_drip_through(server, p, s),
        is_free_hanging_stalactite,
        MAX_SEARCH,
    )
}

/// `PointedDripstoneBlock.maybeTransferFluid`: the random-tick
/// drip. Water transfers with `WATER_TRANSFER_PROBABILITY_PER_RANDOM_TICK`
/// (0.17578125) and lava with `LAVA_TRANSFER_PROBABILITY_PER_RANDOM_TICK`
/// (0.05859375); mud above the column becomes clay
/// (`pushEntitiesUp` is a no-op for mud→clay, both being full cubes), otherwise a fillable
/// cauldron below the tip gets the delay `50 + fallDistance` fill tick
///  and the tip fires levelEvent 1504.
pub fn maybe_transfer_fluid(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, random_value: f32) {
    if random_value > 0.17578125 {
        return;
    }
    if !is_stalactite_start_pos(server, pos, state) {
        return;
    }
    let Some(info) = get_fluid_above_stalactite(server, pos, state) else {
        return;
    };
    let transfer_probability = if info.is_water { 0.17578125 } else { 0.05859375 };
    if random_value >= transfer_probability {
        return;
    }
    let Some(tip) = find_tip(server, pos, state, MAX_SEARCH, false) else {
        return;
    };
    if info.source_state.block().name() == "minecraft:mud" && info.is_water {
        // `Blocks.CLAY` conversion.
        if let Some(clay) = Block::from_name("minecraft:clay") {
            server.set_block(info.pos, clay.default_state(), 3);
            server.broadcast_level_event_at(1504, tip, 0);
        }
        return;
    }
    if let Some(cauldron) = find_fillable_cauldron_below_tip(server, tip, info.is_water) {
        server.broadcast_level_event_at(1504, tip, 0);
        // `level.scheduleTick(cauldronPos, block, 50 + fallDistance)`.
        let delay = 50 + (tip.y - cauldron.y);
        let cauldron_state = at(server, cauldron);
        server.schedule_block_tick(cauldron, cauldron_state.block(), delay, 0);
    }
}

/// `AbstractCauldronBlock.tick` (`AbstractCauldronBlock`) —
/// the scheduled stalactite fill: find the tip above, re-check the fluid
/// and `receiveStalactiteDrip`.
pub fn cauldron_fill_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some(tip) = find_stalactite_tip_above_cauldron(server, pos) else {
        return;
    };
    let tip_state = at(server, tip);
    let Some(info) = get_fluid_above_stalactite(server, tip, tip_state) else {
        return;
    };
    if !can_receive_stalactite_drip(state, info.is_water) {
        return;
    }
    receive_stalactite_drip(server, pos, state, info.is_water);
}

/// `CauldronBlock.receiveStalactiteDrip` (`CauldronBlock`) and
/// `LayeredCauldronBlock.receiveStalactiteDrip`
/// (`LayeredCauldronBlock`): fill one level with the
/// `1047` level event and the `gameEvent(BLOCK_CHANGE)` half.
fn receive_stalactite_drip(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, is_water: bool) {
    let filled = match state.block().name() {
        "minecraft:cauldron" => {
            let name = if is_water { "minecraft:water_cauldron" } else { "minecraft:lava_cauldron" };
            Block::from_name(name).map(|b| b.default_state())
        }
        "minecraft:water_cauldron" if is_water => {
            let level = crate::blocks::prop(state, "level").and_then(|l| l.parse::<i32>().ok()).unwrap_or(3);
            if level >= 3 {
                None
            } else {
                Some(crate::blocks::set(state, "level", &(level + 1).to_string()))
            }
        }
        _ => None,
    };
    if let Some(new) = filled {
        server.set_block(pos, new, 3);
        // `level.gameEvent(BLOCK_CHANGE, pos, Context.of(newState))`
        // (`CauldronBlock`, `LayeredCauldronBlock`).
        server.game_event_at(
            crate::game_event::GameEvent::BLOCK_CHANGE,
            pos,
            crate::game_event::GameEventCtx::of_state(Some(new)),
        );
        server.broadcast_level_event_at(1047, pos, 0);
    }
}

/// `PointedDripstoneBlock.fallOn` (`PointedDripstoneBlock`): a
/// stalagmite TIP landing adds `STALAGMITE_FALL_DISTANCE_OFFSET` (2.5) to
/// the fall distance and doubles the damage
/// (`STALAGMITE_FALL_DAMAGE_MODIFIER`) with the `stalagmite`
/// damage source.
pub fn is_stalagmite_tip(state: BlockState) -> bool {
    is_stalagmite(state) && is_tip(state, true)
}

/// The landing-cell choice for [`place::with_properties_of`] callers that
/// rebuild speleothem states (`vertical_direction` + `thickness` survive
/// the rebuild).
pub fn copy_speleothem(from: BlockState, to: Block) -> BlockState {
    place::with_properties_of(from, to)
}

// ---------------------------------------------------------------------------
// Shared `SpeleothemBlock` behaviour (`SpeleothemBlock`) — the two
// registered subclasses are `PointedDripstoneBlock` (`Blocks`,
// grows on `dripstone_block`) and `SulfurSpikeBlock` (`Blocks`,
// grows on `sulfur`); they differ only in `getStalactiteLandingSound`,
// `getMaxGrowthLength` and (dripstone only) `canGrow`/`blocksStalagmiteScan`.
// ---------------------------------------------------------------------------

/// `SpeleothemBlock.isSpeleothemWithDirection` (`SpeleothemBlock`)
/// minus the direction match: the `#speleothems` tag membership.
pub fn is_speleothem(state: BlockState) -> bool {
    state.block().is_in_tag("minecraft:speleothems")
}

fn is_speleothem_with_direction(state: BlockState, tip_dir: u8) -> bool {
    is_speleothem(state) && dir_of(state) == Some(tip_dir)
}

/// `SpeleothemBlock.isSpeleothemWithDirection`'s `state.is(this)` half —
/// the column must be the same registered block (`SulfurSpikeBlock` and
/// `PointedDripstoneBlock` never merge).
fn same_speleothem(state: BlockState, me: Block) -> bool {
    is_speleothem(state) && state.block() == me
}

fn dir_of(state: BlockState) -> Option<u8> {
    tip_dir(state).and_then(dir::from_name)
}

/// `SpeleothemBlock.isValidSpeleothemPlacement` (`SpeleothemBlock`):
/// the cell behind (`tipDirection.getOpposite()`) offers its
/// `tipDirection` face (`isFaceSturdy`) or is the same speleothem pointing
/// the same way.
fn valid_placement(server: &impl crate::access::ShapeContext, pos: BlockPos, me: Block, tip_dir: u8) -> bool {
    let behind = connect::offset(pos, dir::opposite(tip_dir));
    let behind_state = at(server, behind);
    sturdy(server, behind, tip_dir)
        || (is_speleothem_with_direction(behind_state, tip_dir) && same_speleothem(behind_state, me))
}

/// `SpeleothemBlock.canSurvive` (`SpeleothemBlock`).
pub fn speleothem_survives(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    match dir_of(state) {
        Some(tip) => valid_placement(server, pos, state.block(), tip),
        None => false,
    }
}

/// `SpeleothemBlock.calculateTipDirection` (`SpeleothemBlock`):
/// the default tip direction when it supports the block, else its opposite,
/// else no placement.
fn tip_direction(server: &impl LevelAccess, pos: BlockPos, me: Block, default: u8) -> Option<u8> {
    if valid_placement(server, pos, me, default) {
        return Some(default);
    }
    let opposite = dir::opposite(default);
    if !valid_placement(server, pos, me, opposite) {
        return None;
    }
    Some(opposite)
}

/// `SpeleothemBlock.calculateSpeleothemThickness`
/// (`SpeleothemBlock`): `TIP_MERGE` into an opposing tip of
/// the same block (or `TIP` without the merge), `TIP` into open space,
/// `FRUSTUM` behind a tip, `MIDDLE`/`BASE` along a longer column.
pub fn speleothem_thickness(server: &impl crate::access::ShapeContext, pos: BlockPos, me: Block, tip_dir: u8, merge_opposing: bool) -> &'static str {
    let base = dir::opposite(tip_dir);
    let in_front = at(server, connect::offset(pos, tip_dir));
    if is_speleothem_with_direction(in_front, base) && same_speleothem(in_front, me) {
        return if !merge_opposing && thickness(in_front) != Some("tip_merge") {
            "tip"
        } else {
            "tip_merge"
        };
    }
    if !is_speleothem_with_direction(in_front, tip_dir) {
        return "tip";
    }
    let in_front_thickness = thickness(in_front);
    if in_front_thickness != Some("tip") && in_front_thickness != Some("tip_merge") {
        let behind = at(server, connect::offset(pos, base));
        return if !is_speleothem_with_direction(behind, tip_dir) { "base" } else { "middle" };
    }
    "frustum"
}

/// `SpeleothemBlock.getStateForPlacement` (`SpeleothemBlock`):
/// `getNearestLookingVerticalDirection().getOpposite()`
/// (`BlockPlaceContext` — the Y-facing of the look vector) is
/// the default tip direction; `mergeOpposingTips = !isSecondaryUseActive()`
/// (`UseOnContext`). Returns `None` when neither vertical
/// direction is valid (`calculateTipDirection` null).
pub fn speleothem_place(
    server: &impl LevelAccess,
    me: BlockState,
    ctx: &crate::blocks::PlaceContext,
) -> Option<BlockState> {
    // `Direction.getFacingAxis(player, Axis.Y).getOpposite()`: looking down
    // (positive pitch) faces DOWN, so the tip points UP.
    let default = if ctx.x_rot > 0.0 { dir::UP } else { dir::DOWN };
    let tip = tip_direction(server, ctx.pos, me.block(), default)?;
    let thickness = speleothem_thickness(server, ctx.pos, me.block(), tip, !ctx.secondary_use);
    let st = crate::blocks::set(me, "vertical_direction", dir::name(tip));
    let st = crate::blocks::set(st, "thickness", thickness);
    // `IcicleBlock` (26.4): a player-placed icicle is not `attached`
    // (the worldgen cluster transformer sets that marker on its base
    // cells); the default state already reads false, so this only
    // bites a hand state carrying the marker.
    if crate::blocks::prop(st, "attached").is_some() {
        Some(crate::blocks::set(st, "attached", "false"))
    } else {
        Some(st)
    }
}

/// `SpeleothemBlock.updateShape` (`SpeleothemBlock`): the
/// waterlogged fluid retick, the pending-tick guard for hanging tips, the
/// support-loss schedule (`2` down / `1` up) and the thickness recompute.
pub fn speleothem_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
) -> BlockState {
    if crate::blocks::prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    if dir_to_neighbor != dir::UP && dir_to_neighbor != dir::DOWN {
        return state;
    }
    let tip = dir_of(state).unwrap_or(dir::UP);
    if tip == dir::DOWN && server.has_scheduled_block_tick(pos, state.block()) {
        return state;
    }
    if dir_to_neighbor == dir::opposite(tip) {
        if !speleothem_survives(server, state, pos) {
            schedule_tick(server, pos, state.block(), if tip == dir::DOWN { 2 } else { 1 });
        }
        return state;
    }
    let merge = thickness(state) == Some("tip_merge");
    let next = speleothem_thickness(server, pos, state.block(), tip, merge);
    crate::blocks::set(state, "thickness", next)
}

/// `SpeleothemBlock.tick` (`SpeleothemBlock`) plus
/// `spawnFallingStalactite`: an unsupported stalagmite pops
/// with drops; anything else schedules the vein fall — every stalactite
/// cell becomes a `FallingBlockEntity` (`FallingBlockEntity.fall`,
/// `FallingBlockEntity`: de-waterlogged state, cell cleared to
/// its fluid legacy) and the tip carries
/// `setHurtsEntities(1.0F * size, 40)` with
/// `size = max(1 + pos.y - fallPos.y, 6)`.
pub fn speleothem_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if is_stalagmite(state) && !speleothem_survives(server, state, pos) {
        server.destroy_block(pos, true, None);
        return;
    }
    spawn_falling_stalactite(server, pos, state);
}

fn spawn_falling_stalactite(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let mut fall_pos = pos;
    let mut fall_state = state;
    while is_stalactite(fall_state) {
        let tip = is_tip(fall_state, true);
        // `entity.setHurtsEntities(1.0F * size, 40)` on the
        // tip only; the shaft cells keep the vanilla default
        // (`hurtsEntities = false`, `FallingBlockEntity`).
        let (hurt_entities, damage) = if tip {
            let size = (1 + pos.y - fall_pos.y).max(6);
            (true, (size as f32, 40i32))
        } else {
            (false, (2.0f32, 40i32))
        };
        falling::fall_column_cell(server, fall_pos, fall_state, hurt_entities, damage, false);
        if tip {
            break;
        }
        fall_pos = step(fall_pos, false);
        fall_state = at(server, fall_pos);
    }
}

/// `SpeleothemBlock.onBrokenAfterFall` (`SpeleothemBlock`):
/// the landing `levelEvent` of the subclass' `getStalactiteLandingSound()`
/// — 1045 (`PointedDripstoneBlock`) / 1052
/// (`SulfurSpikeBlock`) — unless the entity is silent.
pub fn speleothem_landing_event(state: BlockState, silent: bool) -> Option<i32> {
    if !is_speleothem(state) || silent {
        return None;
    }
    Some(match state.block().name() {
        "minecraft:sulfur_spike" => 1052,
        _ => 1045,
    })
}

/// `SpeleothemBlock.getFallDamageSource` (`SpeleothemBlock`):
/// `damageSources().fallingStalactite(entity)` for every speleothem
/// (`Fallable.getFallDamageSource`, `Fallable`, falls back to
/// `fallingBlock` for other falling blocks).
pub fn is_speleothem_state(state: BlockState) -> bool {
    is_speleothem(state)
}

/// `SpeleothemBlock.canGrow` (`SpeleothemBlock`): the cell
/// above is the subclass' `blockToGrowOn` — `dripstone_block`
/// (`Blocks`) / `sulfur` (`Blocks`) / `packed_ice` for the icicle
/// (`IcicleBlock`, 26.4; its cluster feature's `base_block`);
/// `PointedDripstoneBlock.canGrow` (`PointedDripstoneBlock`)
/// adds a water source at `pos.above(2)`. The sulfur spike and the
/// icicle carry no water-source gate.
fn can_grow(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let above = at(server, step(pos, true));
    let is_spike = state.block().name() == "minecraft:sulfur_spike";
    let is_icicle = state.block().name() == "minecraft:icicle";
    let grow_on = if is_spike {
        "minecraft:sulfur"
    } else if is_icicle {
        "minecraft:packed_ice"
    } else {
        "minecraft:dripstone_block"
    };
    if above.block().name() != grow_on {
        return false;
    }
    if is_spike || is_icicle {
        return true;
    }
    let two_above = at(server, BlockPos::new(pos.x, pos.y + 2, pos.z));
    let phys = two_above.physics();
    phys.fluid_source && phys.fluid_type == crate::fluid::FluidKind::WATER.id()
}

/// `SpeleothemBlock.getMaxGrowthLength` (`SpeleothemBlock`)
/// = 7, `SulfurSpikeBlock.getMaxGrowthLength` (`SulfurSpikeBlock`)
/// = 2.
fn max_growth_length(name: &str) -> i32 {
    if name == "minecraft:sulfur_spike" { 2 } else { 7 }
}

/// `SpeleothemBlock.isUnmergedTipWithDirection`.
fn is_unmerged_tip_with_direction(state: BlockState, me: Block, tip_dir: u8) -> bool {
    is_tip(state, false) && dir_of(state) == Some(tip_dir) && state.block() == me
}

/// `SpeleothemBlock.canTipGrow` (`SpeleothemBlock`): the
/// growth cell is fluid-free and empty or an opposing unmerged tip.
fn can_tip_grow(server: &impl LevelAccess, me: Block, tip_state: BlockState, tip_pos: BlockPos) -> bool {
    let grow_dir = dir_of(tip_state).unwrap_or(dir::DOWN);
    let grow_pos = connect::offset(tip_pos, grow_dir);
    let at_grow = at(server, grow_pos);
    if at_grow.physics().has_fluid {
        return false;
    }
    if at_grow.is_air() {
        return true;
    }
    is_unmerged_tip_with_direction(at_grow, me, dir::opposite(grow_dir))
}

/// `SpeleothemBlock.createSpeleothem` (`SpeleothemBlock`).
fn create_speleothem(
    server: &mut impl LevelAccess,
    me: Block,
    pos: BlockPos,
    direction: u8,
    thickness: &str,
) {
    let mut st = me.default_state();
    st = crate::blocks::set(st, "vertical_direction", dir::name(direction));
    st = crate::blocks::set(st, "thickness", thickness);
    if at(server, pos).physics().waterlogged {
        st = crate::blocks::set(st, "waterlogged", "true");
    }
    server.set_block(pos, st, 3);
}

/// `SpeleothemBlock.createMergedTips` (`SpeleothemBlock`).
fn create_merged_tips(server: &mut impl LevelAccess, me: Block, tip_state: BlockState, tip_pos: BlockPos) {
    let (stalactite_pos, stalagmite_pos) = if dir_of(tip_state) == Some(dir::UP) {
        (step(tip_pos, true), tip_pos)
    } else {
        (tip_pos, step(tip_pos, false))
    };
    create_speleothem(server, me, stalactite_pos, dir::DOWN, "tip_merge");
    create_speleothem(server, me, stalagmite_pos, dir::UP, "tip_merge");
}

/// `SpeleothemBlock.grow` (`SpeleothemBlock`).
fn grow(server: &mut impl LevelAccess, me: Block, grow_from: BlockPos, grow_to: u8) {
    let target = connect::offset(grow_from, grow_to);
    let existing = at(server, target);
    if is_unmerged_tip_with_direction(existing, me, dir::opposite(grow_to)) {
        create_merged_tips(server, me, existing, target);
    } else if existing.is_air() || existing.block().name() == "minecraft:water" {
        create_speleothem(server, me, target, grow_to, "tip");
    }
}

/// `SpeleothemBlock.blocksStalagmiteScan` (`SpeleothemBlock`)
/// = false, `PointedDripstoneBlock.blocksStalagmiteScan`
/// (`PointedDripstoneBlock`) = `!canDripThrough`.
fn blocks_stalagmite_scan(server: &impl LevelAccess, me: Block, pos: BlockPos, state: BlockState) -> bool {
    me.name() == "minecraft:pointed_dripstone" && !can_drip_through(server, pos, state)
}

/// `SpeleothemBlock.growStalagmiteBelow` (`SpeleothemBlock`):
/// the 10-cell downward scan for the stalagmite half of a split growth.
fn grow_stalagmite_below(server: &mut impl LevelAccess, me: Block, pos_above: BlockPos) {
    let mut pos = pos_above;
    for _ in 0..10 {
        pos = step(pos, false);
        let state = at(server, pos);
        if state.physics().has_fluid {
            return;
        }
        if is_unmerged_tip_with_direction(state, me, dir::UP) && can_tip_grow(server, me, state, pos) {
            grow(server, me, pos, dir::UP);
            return;
        }
        if valid_placement(server, pos, me, dir::UP) && !at(server, step(pos, false)).physics().waterlogged {
            grow(server, me, step(pos, false), dir::UP);
            return;
        }
        if blocks_stalagmite_scan(server, me, pos, state) {
            return;
        }
    }
}

/// `SpeleothemBlock.growStalactiteOrStalagmiteIfPossible`
/// (`SpeleothemBlock`, `@VisibleForTesting`) over the shared
/// tip helpers; `flip` is the `random.nextBoolean()` branch.
pub fn grow_stalactite_or_stalagmite(server: &mut impl LevelAccess, state: BlockState, pos: BlockPos, flip: bool) {
    grow_stalactite_or_stalagmite_with(server, state, pos, |_| flip);
}

/// Body of [`grow_stalactite_or_stalagmite`]: `pick` is the `random.nextBoolean()` of `SpeleothemBlock`, drawn only
/// once the tip and the grow checks pass (the draw happens after `canGrow`, `findTip`, `isFreeHangingStalactite` and
/// `canTipGrow`, as in vanilla).
fn grow_stalactite_or_stalagmite_with<L: LevelAccess>(server: &mut L, state: BlockState, pos: BlockPos, pick: impl FnOnce(&mut L) -> bool) {
    if !can_grow(server, pos, state) {
        return;
    }
    let me = state.block();
    let Some(tip_pos) = find_tip(server, pos, state, max_growth_length(me.name()), false) else {
        return;
    };
    let tip_state = at(server, tip_pos);
    if !is_free_hanging_stalactite(tip_state) || !can_tip_grow(server, me, tip_state, tip_pos) {
        return;
    }
    if pick(server) {
        grow(server, me, tip_pos, dir::DOWN);
    } else {
        grow_stalagmite_below(server, me, tip_pos);
    }
}

/// `SpeleothemBlock.randomTick` (`SpeleothemBlock`): the
/// `0.011377778` growth roll (`AVERAGE_DAYS_PER_GROWTH` 5,
/// `GROWTH_PROBABILITY_PER_RANDOM_TICK`) gated on
/// `isStalactiteStartPos`; `PointedDripstoneBlock.randomTick`
/// (`PointedDripstoneBlock`) draws the drip roll first.
pub fn speleothem_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if state.block().name() == "minecraft:pointed_dripstone" {
        let rv = super::misc::level_next_f32(server);
        maybe_transfer_fluid(server, pos, state, rv);
    }
    let rv = super::misc::level_next_f32(server);
    if rv >= 0.011377778 || !is_stalactite_start_pos(server, pos, state) {
        return;
    }
    grow_stalactite_or_stalagmite_with(server, state, pos, |s| super::misc::level_next_int(s, 2) != 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::math::ChunkPos;
    use mc_world::Chunk;
    use mc_world::chunk::HeightRange;

    fn offline_with(blocks: &[(BlockPos, BlockState)]) -> crate::offline::OfflineLevel {
        let mut level =
            crate::offline::OfflineLevel::new(HeightRange::OVERWORLD, "minecraft:overworld")
                .expect("offline level");
        let mut chunk = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        for &(pos, state) in blocks {
            chunk.set_block(pos, state);
        }
        level.world.insert_offline_chunk(chunk);
        level
    }

    fn named(name: &str) -> BlockState {
        Block::from_name(name).expect(name).default_state()
    }

    /// `IcicleBlock.canGrow`: the icicle grows on `packed_ice` (its
    /// cluster feature's base block) with no water-source gate, while
    /// pointed dripstone over the same packed ice still needs its
    /// `dripstone_block` + water source above.
    #[test]
    fn icicle_grows_on_packed_ice_without_water_gate() {
        let pos = BlockPos::new(0, 201, 0);
        let above = BlockPos::new(0, 202, 0);
        let icicle = named("minecraft:icicle");
        let packed = offline_with(&[(pos, icicle), (above, named("minecraft:packed_ice"))]);
        assert!(can_grow(&packed, pos, icicle), "packed ice above grows icicles");
        let drip = offline_with(&[(pos, icicle), (above, named("minecraft:dripstone_block"))]);
        assert!(!can_grow(&drip, pos, icicle), "dripstone block does not grow icicles");

        let dripstone = named("minecraft:pointed_dripstone");
        let over_packed =
            offline_with(&[(pos, dripstone), (above, named("minecraft:packed_ice"))]);
        assert!(
            !can_grow(&over_packed, pos, dripstone),
            "packed ice does not grow pointed dripstone"
        );
        let spike = named("minecraft:sulfur_spike");
        let over_sulfur = offline_with(&[(pos, spike), (above, named("minecraft:sulfur"))]);
        assert!(can_grow(&over_sulfur, pos, spike), "sulfur still grows sulfur spikes");
    }
}
