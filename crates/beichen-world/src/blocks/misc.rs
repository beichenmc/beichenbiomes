//! Misc placement/survival: axis, facing variants, rods, clusters, rot16,
//! hang-or-sit, scaffolding, stairs, slabs, TNT.

use std::sync::LazyLock;

use super::connect::offset;
use super::dir;
use super::{at, can_support_center, is_water_fluid, prop, schedule_tick, set, sturdy, waterlogged_retick, BlockTagSet, PlaceContext};
use crate::access::LevelAccess;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};

/// Axis placement: `RotatedPillarBlock` = clicked-face axis.
pub fn axis_place(me: BlockState, clicked_face: u8) -> BlockState {
    set(me, "axis", dir::axis(clicked_face))
}

/// Facing-opposite (furnace/chest pattern): horizontal dir opposite player.
pub fn facing_opposite_place(me: BlockState, yaw: f32) -> BlockState {
    apply_facing(me, dir::from_yaw(yaw as f64 + 180.0))
}

/// Facing-nearest-opposite (dispenser/observer/barrel pattern).
pub fn facing_nearest_place(me: BlockState, yaw: f32, x_rot: f32) -> BlockState {
    apply_facing(me, dir::opposite(dir::ordered_by_nearest(yaw, x_rot)[0]))
}

/// `HopperBlock.getStateForPlacement` (`HopperBlock`): FACING is the
/// clicked face's opposite, and `DOWN` for a vertical click (`direction.getAxis() == Y ? DOWN : direction`). `ENABLED` stays
/// at its default `true`. Not the look direction: that is the dispenser/observer pattern.
pub fn hopper_place(me: BlockState, clicked_face: u8) -> BlockState {
    let facing = if dir::is_horizontal(clicked_face) { dir::opposite(clicked_face) } else { dir::DOWN };
    apply_facing(me, facing)
}

/// `ObserverBlock.getStateForPlacement` (`ObserverBlock`): FACING is the
/// nearest looking direction itself, with no `getOpposite()` as the dispenser pattern has.
pub fn facing_nearest_direct_place(me: BlockState, yaw: f32, x_rot: f32) -> BlockState {
    apply_facing(me, dir::ordered_by_nearest(yaw, x_rot)[0])
}

/// Facing-player (beds/doors): `getHorizontalDirection()` = `fromYRot(yaw)`.
pub fn facing_player_place(me: BlockState, yaw: f32) -> BlockState {
    apply_facing(me, dir::from_yaw(yaw as f64))
}

/// Anvil: `getHorizontalDirection().getClockWise()`.
pub fn facing_cw_place(me: BlockState, yaw: f32) -> BlockState {
    apply_facing(me, dir::clockwise(dir::from_yaw(yaw as f64)))
}

/// Clamp vertical facings for horizontal-only blocks.
fn apply_facing(mut me: BlockState, d: u8) -> BlockState {
    if me.property("facing").is_some() {
        let vals: Vec<&str> = me
            .block()
            .record()
            .property_values
            .iter()
            .zip(me.block().record().property_keys.iter())
            .filter(|(_, k)| **k == "facing")
            .flat_map(|(v, _)| v.iter().copied())
            .collect();
        let horizontal_only = !vals.is_empty() && vals.iter().all(|v| !matches!(*v, "up" | "down"));
        let dd = if horizontal_only && !dir::is_horizontal(d) {
            dir::NORTH
        } else {
            d
        };
        me = set(me, "facing", dir::name(dd));
    }
    me
}
/// Rod placement: `facing` = clicked face; flip when placing onto an
/// opposing rod of the same block (EndRodBlock rule).
pub fn rod_place(server: &impl LevelAccess, me: BlockState, pos: BlockPos, clicked_face: u8) -> BlockState {
    let behind = offset(pos, dir::opposite(clicked_face));
    let bs = at(server, behind);
    if bs.block() == me.block() && prop(bs, "facing") == Some(dir::name(clicked_face)) {
        set(me, "facing", dir::name(dir::opposite(clicked_face)))
    } else {
        set(me, "facing", dir::name(clicked_face))
    }
}

/// Cluster placement: `facing` = clicked face (amethyst buds).
pub fn cluster_place(me: BlockState, clicked_face: u8) -> BlockState {
    set(me, "facing", dir::name(clicked_face))
}

/// Cluster survival: attached side sturdy.
pub fn cluster_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::UP);
    let sup = offset(pos, dir::opposite(facing));
    sturdy(server, sup, facing)
}

/// `WallBannerBlock.updateShape` (`WallBannerBlock`) and
/// `WallSignBlock.updateShape` (`WallSignBlock`): when the
/// neighbour on the wall side (`facing.getOpposite()`) changes and the cell
/// behind the block is no longer `isSolid()` (`BlockBehaviour`,
/// the port's `physics().solid`), the block pops to air.
pub fn wall_attached_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    if dir_to_neighbor == dir::opposite(facing)
        && !at(server, offset(pos, dir::opposite(facing))).physics().solid
    {
        return BlockState::AIR;
    }
    state
}

/// `BuddingAmethystBlock.canClusterGrowAtState` (`BuddingAmethystBlock`):
/// air, or a full (`source`) water cell.
fn can_cluster_grow_at(state: BlockState) -> bool {
    state.is_air()
        || (state.block().name() == "minecraft:water" && state.property("level") == Some("0"))
}

/// `BuddingAmethystBlock.randomTick` (`BuddingAmethystBlock`):
/// a 1/`GROWTH_CHANCE` (5) roll, a uniformly random `Direction.values()`
/// pick, then the stage ladder at the neighbouring cell — air or source
/// water grows a small bud, and a bud already facing the growth direction
/// grows to medium → large → cluster. The new stage inherits `waterlogged`
/// from the cell's water (`relativeState.getFluidState().is(Fluids.WATER)`).
pub fn budding_amethyst_random_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    if level_next_int(server, 5) != 0 {
        return;
    }
    let grow_dir = dir::ALL[level_next_int(server, 6) as usize];
    let (dx, dy, dz) = dir::step(grow_dir);
    let grow_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let rel = server.get_block(grow_pos);
    let facing_ok = rel.property("facing") == Some(dir::name(grow_dir));
    let next = if can_cluster_grow_at(rel) {
        Some("minecraft:small_amethyst_bud")
    } else {
        match rel.block().name() {
            "minecraft:small_amethyst_bud" if facing_ok => Some("minecraft:medium_amethyst_bud"),
            "minecraft:medium_amethyst_bud" if facing_ok => Some("minecraft:large_amethyst_bud"),
            "minecraft:large_amethyst_bud" if facing_ok => Some("minecraft:amethyst_cluster"),
            _ => None,
        }
    };
    let Some(name) = next else { return };
    let waterlogged =
        rel.block().name() == "minecraft:water" || rel.property("waterlogged") == Some("true");
    let Some(b) = Block::from_name(name) else { return };
    let mut st = b.default_state();
    if let Some(s) = st.with_property("facing", dir::name(grow_dir)) {
        st = s;
    }
    if let Some(s) = st.with_property("waterlogged", if waterlogged { "true" } else { "false" }) {
        st = s;
    }
    // `level.setBlockAndUpdate` = flag 3.
    server.set_block(grow_pos, st, 3);
}

/// Rot16 placement: `SkullBlock` rotation from yaw
/// (`floor(yaw*16/360+0.5)&15`). Wall variants take `facing` = clicked face.
pub fn rot16_place(me: BlockState, yaw: f64, clicked_face: u8) -> BlockState {
    if me.property("rotation").is_some() {
        let r = ((yaw * 16.0 / 360.0 + 0.5).floor() as i64 & 15) as usize;
        const NAMES: [&str; 16] = [
            "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13", "14", "15",
        ];
        return set(me, "rotation", NAMES[r]);
    }
    if me.property("facing").is_some() {
        return set(me, "facing", dir::name(clicked_face));
    }
    me
}

/// Hang-or-sit (lantern/bell): ceiling-hang when the block above can
/// support the centre column down, else sit when the block below can
/// support the centre column up (`LanternBlock.canSurvive`'s
/// `Block.canSupportCenter`, the same test the survival route applies;
/// a wall top or a hanging sign holds a lantern by its centre, not by a
/// full sturdy face).
pub fn hang_sit_place(server: &impl LevelAccess, mut me: BlockState, pos: BlockPos) -> Option<BlockState> {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if me.property("hanging").is_some() {
        if can_support_center(server, above, dir::DOWN) {
            return Some(set(me, "hanging", "true"));
        }
        if can_support_center(server, below, dir::UP) {
            return Some(set(me, "hanging", "false"));
        }
        return None;
    }
    if me.property("attachment").is_some() {
        if can_support_center(server, below, dir::UP) {
            me = set(me, "attachment", "floor");
        } else if can_support_center(server, above, dir::DOWN) {
            me = set(me, "attachment", "ceiling");
        } else {
            return None;
        }
    }
    Some(me)
}
/// Scaffold placement + tick (`ScaffoldingBlock` subset): distance from
/// support, bottom flag; distance-7 tips fall/break on tick.
pub fn scaffold_place(server: &impl LevelAccess, me: BlockState, pos: BlockPos) -> BlockState {
    let d = scaffold_distance(server, pos);
    let bottom = is_scaffold_bottom(server, pos, d);
    let mut s = set(me, "distance", &d.min(7).to_string());
    if me.property("bottom").is_some() {
        s = set(s, "bottom", if bottom { "true" } else { "false" });
    }
    s
}

/// `ScaffoldingBlock.getDistance` — public for `ScaffoldingBlockItem`.
pub fn scaffold_distance_for(server: &impl LevelAccess, pos: BlockPos) -> u32 {
    scaffold_distance(server, pos)
}

/// `ScaffoldingBlock.getDistance` (`ScaffoldingBlock`): a scaffold below gives its own distance, a
/// face-sturdy support below gives 0 (returned at once), else 7. A horizontal scaffold gives its distance + 1 when lower.
fn scaffold_distance(server: &impl LevelAccess, pos: BlockPos) -> u32 {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let bs = at(server, below);
    let mut d = 7u32;
    if bs.block().name() == "minecraft:scaffolding" {
        d = prop(bs, "distance").and_then(|v| v.parse::<u32>().ok()).unwrap_or(7);
    } else if sturdy(server, below, dir::UP) {
        return 0;
    }
    for dirn in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
        let n = at(server, offset(pos, dirn));
        if n.block().name() == "minecraft:scaffolding" {
            if let Some(nd) = prop(n, "distance").and_then(|v| v.parse::<u32>().ok()) {
                d = d.min(nd.saturating_add(1));
            }
        }
    }
    d.min(7)
}

/// `ScaffoldingBlock.isBottom` (`ScaffoldingBlock`): a scaffold with a distance above 0 whose block
/// below is not scaffolding. Distance 0 is never a bottom.
fn is_scaffold_bottom(server: &impl LevelAccess, pos: BlockPos, d: u32) -> bool {
    if d == 0 {
        return false;
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    at(server, below).block().name() != "minecraft:scaffolding"
}

pub fn scaffold_shape(server: &mut impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    schedule_tick(server, pos, state.block(), 1);
    state
}

pub fn scaffold_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let d = scaffold_distance(server, pos);
    let bottom = is_scaffold_bottom(server, pos, d);
    let mut next = set(state, "distance", &d.min(7).to_string());
    if state.property("bottom").is_some() {
        next = set(next, "bottom", if bottom { "true" } else { "false" });
    }
    if d >= 7 {
        if prop(state, "distance") == Some("7") {
            // `FallingBlockEntity.fall(level, pos, newState)` (`ScaffoldingBlock`, `tick`): unconditional, no
            // `FallingBlock.isFree` check on the cell below (that check belongs to `FallingBlock.tick`).
            super::falling::fall_column_cell(server, pos, next, false, (2.0, 40), false);
        } else {
            server.destroy_block(pos, true, None);
        }
    } else if next != state {
        server.set_block(pos, next, 3);
    }
}
/// Stair placement (`StairBlock.getStateForPlacement`): facing = player
/// horizontal; half from clicked face/click height; shape from neighbors.
pub fn stair_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    yaw: f32,
    clicked_face: u8,
    click_y: f64,
) -> BlockState {
    let facing = dir::from_yaw(yaw as f64);
    let half = if clicked_face != dir::DOWN
        && (clicked_face == dir::UP || !(click_y - pos.y as f64 > 0.5))
    {
        "bottom"
    } else {
        "top"
    };
    let mut s = set(set(me, "facing", dir::name(facing)), "half", half);
    if me.property("waterlogged").is_some() {
        s = set(s, "waterlogged", if is_water_fluid(server, pos) { "true" } else { "false" });
    }
    stair_shape(server, s, pos)
}

/// `StairBlock.getStairsShape` + `canTakeShape` + `isStairs`.
pub fn stair_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    let facing = match prop(state, "facing").and_then(dir::from_name) {
        Some(f) => f,
        None => return state,
    };
    let half = prop(state, "half").unwrap_or("bottom");
    let is_stairs = |s: BlockState| s.block().is_in_tag("minecraft:stairs");
    let behind = at(server, offset(pos, facing));
    if is_stairs(behind) && prop(behind, "half") == Some(half) {
        let bf = prop(behind, "facing").and_then(dir::from_name).unwrap_or(facing);
        if dir::axis(bf) != dir::axis(facing) && can_take_shape(server, state, pos, dir::opposite(bf)) {
            let shape = if bf == dir::counter_clockwise(facing) { "outer_left" } else { "outer_right" };
            return set(state, "shape", shape);
        }
    }
    let front = at(server, offset(pos, dir::opposite(facing)));
    if is_stairs(front) && prop(front, "half") == Some(half) {
        let ff = prop(front, "facing").and_then(dir::from_name).unwrap_or(facing);
        if dir::axis(ff) != dir::axis(facing) && can_take_shape(server, state, pos, ff) {
            let shape = if ff == dir::counter_clockwise(facing) { "inner_left" } else { "inner_right" };
            return set(state, "shape", shape);
        }
    }
    set(state, "shape", "straight")
}

fn can_take_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos, neighbor_dir: u8) -> bool {
    let n = at(server, offset(pos, neighbor_dir));
    let facing = prop(state, "facing");
    let half = prop(state, "half");
    !(n.block().is_in_tag("minecraft:stairs")
        && prop(n, "facing") == facing
        && prop(n, "half") == half)
}
/// Slab placement, bottom or top from the clicked face and the click height (`SlabBlock.getStateForPlacement`,
/// `SlabBlock`). The doubling of a slab already in the placed cell is the caller's, and the
/// `canBeReplaced` rule (`SlabBlock`) that let the placement reach here is the planner's.
pub fn slab_place(server: &impl LevelAccess, me: BlockState, pos: BlockPos, clicked_face: u8, click_y: f64) -> BlockState {
    let ty = if clicked_face != dir::DOWN && (clicked_face == dir::UP || !(click_y - pos.y as f64 > 0.5)) {
        "bottom"
    } else {
        "top"
    };
    let mut s = set(me, "type", ty);
    if me.property("waterlogged").is_some() {
        s = set(
            s,
            "waterlogged",
            if ty == "double" {
                "false"
            } else if is_water_fluid(server, pos) {
                "true"
            } else {
                "false"
            },
        );
    }
    s
}

/// `ConcretePowderBlock.touchesLiquid` (ConcretePowderBlock): a water neighbour whose face toward the powder is not
/// sturdy. DOWN counts only when the powder's own cell holds water (`canSolidify` on the first test position).
pub fn concrete_powder_touches_liquid(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let own_water = super::is_water_fluid(server, pos);
    for d in dir::ALL {
        if d != dir::DOWN || own_water {
            let n = offset(pos, d);
            if super::is_water_fluid(server, n) && !super::sturdy(server, n, dir::opposite(d)) {
                return true;
            }
        }
    }
    false
}

/// The hardened `*_concrete` of a `*_concrete_powder` block.
fn concrete_of(state: BlockState) -> BlockState {
    let concrete = state.block().name().replace("_concrete_powder", "_concrete");
    Block::from_name(&concrete).map(|b| b.default_state()).unwrap_or(state)
}

/// `ConcretePowderBlock.getStateForPlacement` (ConcretePowderBlock): `shouldSolidify(level, pos, replaced)`, which is
/// `canSolidify(replaced) || touchesLiquid` (ConcretePowderBlock). The replaced cell is still in the world here.
pub fn concrete_powder_place(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if super::is_water_fluid(server, pos) || concrete_powder_touches_liquid(server, pos) {
        concrete_of(state)
    } else {
        state
    }
}

/// `ConcretePowderBlock.updateShape` (ConcretePowderBlock): `touchesLiquid` → the concrete state, else the
/// `FallingBlock` shape (the scheduled fall tick).
pub fn concrete_powder_shape(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if concrete_powder_touches_liquid(server, pos) {
        return concrete_of(state);
    }
    super::falling::falling_shape(server, pos, state)
}

/// `TntBlock.prime` (`TntBlock`): spawn PrimedTnt (fuse 80, which
/// draws its launch angle), play `TNT_PRIMED` at the block, then post
/// `GameEvent.PRIME_FUSE` at `pos`. Honours `tnt_explodes`.
pub fn prime_tnt(server: &mut impl LevelAccess, pos: BlockPos, igniter: Option<i32>) -> bool {
    if server.gamerule_int("tnt_explodes") == 0 {
        return false;
    }
    crate::spawn::request_primed_tnt(server, pos, 80, igniter);
    // `TntBlock` — `level.playSound(null, tnt, TNT_PRIMED, BLOCKS, 1, 1)` at the `PrimedTnt`'s
    // position, the bottom centre of the cell (`TntBlock`).
    server.broadcast_sound_vec(
        mc_data::math::Vec3::new(pos.x as f64 + 0.5, pos.y as f64, pos.z as f64 + 0.5),
        "minecraft:entity.tnt.primed",
        1.0,
        1.0,
    );
    // `TntBlock` — `source` is the priming living entity (`null` for
    // a redstone prime, i.e. `igniter == None`).
    server.game_event_at(
        crate::game_event::GameEvent::PRIME_FUSE,
        pos,
        crate::game_event::GameEventCtx::of_source(igniter),
    );
    true
}

/// `TntBlock.onPlace` (`TntBlock`) / `neighborChanged`
/// : prime + remove on redstone.
/// Redstone power comes from `has_neighbor_signal` (`blocks::redstone`).
pub fn tnt_on_place(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState) {
    let _ = old;
    if has_neighbor_signal(server, pos) && prime_tnt(server, pos, None) {
        server.set_block(pos, BlockState::AIR, 11);
    }
}

/// `TntBlock.wasExploded` (`TntBlock`) for a TNT block a blast destroyed: a short-fuse `PrimedTnt`, honouring
/// `tnt_explodes`. `source` is `Explosion.getIndirectSourceEntity()`: the primer's owner, or the living blast source.
pub fn tnt_was_exploded(server: &mut impl LevelAccess, pos: BlockPos, source: Option<i32>) {
    if server.gamerule_int("tnt_explodes") == 0 {
        return;
    }
    crate::spawn::request_primed_tnt_short_fuse(server, pos, source);
}

/// `TntBlock.neighborChanged` (`TntBlock`).
pub fn tnt_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos) {
    if has_neighbor_signal(server, pos) && prime_tnt(server, pos, None) {
        server.set_block(pos, BlockState::AIR, 11);
    }
}

/// `Level.hasNeighborSignal` (`SignalGetter`), see `blocks::redstone`.
#[inline]
pub fn has_neighbor_signal(server: &impl LevelAccess, pos: BlockPos) -> bool {
    super::redstone::has_neighbor_signal(server, pos)
}

/// Flint-and-steel / fire-charge use on TNT: prime + clear (11).
pub fn tnt_ignite(server: &mut impl LevelAccess, pos: BlockPos, igniter: Option<i32>) -> bool {
    if prime_tnt(server, pos, igniter) {
        server.set_block(pos, BlockState::AIR, 11);
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// `AttachedStemBlock` (`AttachedStemBlock`)
// ---------------------------------------------------------------------------

/// Name table for the two attached stems — `(attached block, fruit, free
/// stem, support tag)`. Mirrors the `Blocks` registrations
/// `new AttachedStemBlock(stem, fruit, seed, supportBlocks, …)`:
/// `(PUMPKIN_CROP.block, PUMPKIN.block, PUMPKIN_CROP.item,
/// SUPPORTS_PUMPKIN_STEM)` and the melon twin (`BlockTags`).
const ATTACHED_STEMS: &[(&str, &str, &str, &str)] = &[
    (
        "minecraft:attached_pumpkin_stem",
        "minecraft:pumpkin",
        "minecraft:pumpkin_stem",
        "minecraft:supports_pumpkin_stem",
    ),
    (
        "minecraft:attached_melon_stem",
        "minecraft:melon",
        "minecraft:melon_stem",
        "minecraft:supports_melon_stem",
    ),
];

/// The attached-stem row `(fruit, stem, support_tag)` for `name`, if any.
pub fn attached_stem(name: &str) -> Option<(&'static str, &'static str, &'static str)> {
    ATTACHED_STEMS
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|(_, fruit, stem, support)| (*fruit, *stem, *support))
}

/// `VegetationBlock.canSurvive` (`VegetationBlock`) with
/// `AttachedStemBlock.mayPlaceOn` (`AttachedStemBlock`): the cell
/// below must be in the stem's `support_blocks` tag.
pub fn attached_stem_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, support: &str) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains(support, below.block().0)
}

/// `AttachedStemBlock.updateShape` (`AttachedStemBlock`) over
/// `VegetationBlock.updateShape` (`VegetationBlock`): a non-fruit
/// block in the `facing` cell (the fruit was removed or replaced) converts
/// the attached stem to its free `StemBlock` at `AGE = 7`
/// (`trySetValue(StemBlock.AGE, 7)`, `StemBlock` — the fully grown
/// stem that regrows the fruit). Otherwise the stem pops to air once its
/// support block below is gone.
pub fn attached_stem_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let Some((fruit, stem, support)) = attached_stem(state.block().name()) else {
        return state;
    };
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    if neighbor_state.block().name() != fruit && dir_to_neighbor == facing {
        if let Some(stem) = Block::from_name(stem) {
            return set(stem.default_state(), "age", "7");
        }
    }
    if !attached_stem_survives(server, pos, support) {
        return BlockState::AIR;
    }
    state
}

// ---------------------------------------------------------------------------
// `StemBlock` (`StemBlock`)
// ---------------------------------------------------------------------------

/// Name table for the two free stems — `(fruit, attached stem, seed, stem
/// support tag, fruit support tag)`. Mirrors the `Blocks`
/// registrations `new StemBlock(fruit, attachedStem, seed,
/// SUPPORTS_*_STEM, SUPPORTS_*_STEM_FRUIT, …)`.
const STEMS: &[(&str, &str, &str, &str, &str, &str)] = &[
    (
        "minecraft:pumpkin_stem",
        "minecraft:pumpkin",
        "minecraft:attached_pumpkin_stem",
        "minecraft:pumpkin_seeds",
        "minecraft:supports_pumpkin_stem",
        "minecraft:supports_pumpkin_stem_fruit",
    ),
    (
        "minecraft:melon_stem",
        "minecraft:melon",
        "minecraft:attached_melon_stem",
        "minecraft:melon_seeds",
        "minecraft:supports_melon_stem",
        "minecraft:supports_melon_stem_fruit",
    ),
];

/// The stem row `(fruit, attached stem, seed, stem support tag, fruit
/// support tag)` for `name`, if any.
pub fn stem(
    name: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str, &'static str)> {
    STEMS
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|(_, fruit, attached, seed, support, fruit_support)| {
            (*fruit, *attached, *seed, *support, *fruit_support)
        })
}

/// `StemBlock.mayPlaceOn` (`StemBlock`) over
/// `VegetationBlock.canSurvive` (`VegetationBlock`): the cell
/// below must be in the stem's `stem_support_blocks` tag (the shared
/// tag-membership check).
pub fn stem_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, support: &str) -> bool {
    attached_stem_survives(server, pos, support)
}

/// `StemBlock.getAge` (`StemBlock`) — the `age` property
/// (`MAX_AGE = 7`, `StemBlock`).
fn stem_age(state: BlockState) -> u32 {
    prop(state, "age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

/// `StemBlock.randomTick` (`StemBlock`): a
/// `CropBlock.getGrowthSpeed`-weighted roll
/// (`nextInt((int)(25.0F / growthSpeed) + 1) == 0`, the same speed helper
/// as the crops — [`crop_growth_speed`]) either steps `AGE` up one
/// (`setBlock(..., 2)`) or — at `MAX_AGE = 7` — plants the fruit in a
/// random horizontal cell that is air over a `fruit_support_blocks` block
/// and converts the stem to its `AttachedStemBlock` facing that cell (both
/// `setBlockAndUpdate`, flag 3).
pub fn stem_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some((fruit, attached, _, _, fruit_support)) = stem(state.block().name()) else {
        return;
    };
    if raw_brightness(server, pos, 0) < 9 {
        return;
    }
    let speed = crop_growth_speed(server, state.block(), pos);
    if level_next_int(server, (25.0f32 / speed) as i32 + 1) != 0 {
        return;
    }
    let age = stem_age(state);
    if age < 7 {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
        return;
    }
    // `Direction.Plane.HORIZONTAL.getRandomDirection(random)` (StemBlock): the four horizontal directions in
    // `Direction.HORIZONTAL` order N, E, S, W (Direction), one `nextInt(4)` draw.
    let facing = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST][level_next_int(server, 4) as usize];
    let (dx, _, dz) = dir::step(facing);
    let target = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
    let below_target = BlockPos::new(target.x, target.y - 1, target.z);
    if !at(server, target).is_air()
        || !mc_data::tags::block_contains(fruit_support, at(server, below_target).block().0)
    {
        return;
    }
    if let (Some(fruit), Some(attached)) = (Block::from_name(fruit), Block::from_name(attached)) {
        // `setBlockAndUpdate` twice — fruit first, then the attached stem.
        server.set_block(target, fruit.default_state(), 3);
        let attached_state = set(attached.default_state(), "facing", dir::name(facing));
        server.set_block(pos, attached_state, 3);
    }
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) with
/// `StemBlock.mayPlaceOn` (`StemBlock`): air as soon as the
/// stem's support block below is gone.
pub fn stem_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    let Some((_, _, _, support, _)) = stem(state.block().name()) else {
        return state;
    };
    if stem_survives(server, pos, support) {
        state
    } else {
        BlockState::AIR
    }
}

/// `StemBlock.performBonemeal` (`StemBlock`):
/// `age = min(7, age + Mth.nextInt(random, 2, 5))` (`Mth` =
/// `nextInt(4) + 2`) with flag 2 — and the `age == 7` case fires one
/// immediate `newState.randomTick`, so the fruit-planting roll
/// ([`stem_random_tick`]) may land right away.
pub fn stem_grow_crops(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if stem(state.block().name()).is_none() {
        return;
    }
    let age = (stem_age(state) as i64 + 2 + level_next_int(server, 4) as i64).min(7) as u32;
    let new_state = set(state, "age", &age.to_string());
    server.set_block(pos, new_state, 2);
    if age == 7 {
        stem_random_tick(server, pos, new_state);
    }
}

// ---------------------------------------------------------------------------
// `BambooSaplingBlock` (`BambooSaplingBlock`)
// ---------------------------------------------------------------------------

/// `BambooSaplingBlock.growBamboo` (`BambooSaplingBlock`):
/// `level.setBlock(pos.above(), BAMBOO.defaultBlockState().setValue(
/// BambooStalkBlock.LEAVES, BambooLeaves.SMALL), 3)`.
pub fn grow_bamboo(server: &mut impl LevelAccess, pos: BlockPos) {
    if let Some(bamboo) = Block::from_name("minecraft:bamboo") {
        let s = set(bamboo.default_state(), "leaves", "small");
        server.set_block(BlockPos::new(pos.x, pos.y + 1, pos.z), s, 3);
    }
}

/// `BambooSaplingBlock.randomTick` (`BambooSaplingBlock`):
/// `random.nextInt(3) == 0 && level.isEmptyBlock(pos.above()) &&
/// level.getRawBrightness(pos.above(), 0) >= 9` → `growBamboo`.
pub fn bamboo_sapling_random_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let rolled = level_next_int(server, 3) == 0;
    if rolled && at(server, above).is_air() && raw_brightness(server, above, 0) >= 9 {
        grow_bamboo(server, pos);
    }
}

/// `BambooSaplingBlock.canSurvive` (`BambooSaplingBlock`):
/// `level.getBlockState(pos.below()).is(BlockTags.SUPPORTS_BAMBOO)`.
pub fn bamboo_sapling_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("minecraft:supports_bamboo", below.block().0)
}

/// `BambooSaplingBlock.updateShape` (`BambooSaplingBlock`):
/// `!state.canSurvive(level, pos)` → air; a `BAMBOO` block appearing above
/// merges the sapling cell into `BAMBOO.defaultBlockState()`; anything else
/// is the identity `Block.updateShape` default.
pub fn bamboo_sapling_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if !bamboo_sapling_survives(server, pos) {
        return BlockState::AIR;
    }
    if dir_to_neighbor == dir::UP && neighbor_state.block().name() == "minecraft:bamboo" {
        if let Some(bamboo) = Block::from_name("minecraft:bamboo") {
            return bamboo.default_state();
        }
    }
    state
}

// ---------------------------------------------------------------------------
// `BambooStalkBlock` (`BambooStalkBlock`)
// ---------------------------------------------------------------------------

/// `BambooStalkBlock.getStateForPlacement` (`BambooStalkBlock`):
/// null in any fluid; on `supports_bamboo` below — `BAMBOO_SAPLING` when
/// the support is plain soil (the sapling grows the stalk), `AGE = 0`
/// over a sapling, `AGE = below > 0 ? 1 : 0` over bamboo, and over soil
/// with bamboo above, `AGE = above.AGE` (a thick underlayer makes the new
/// segment thick too).
pub fn bamboo_stalk_place(
    server: &impl LevelAccess,
    me: BlockState,
    ctx: &super::PlaceContext,
) -> Option<BlockState> {
    if at(server, ctx.pos).physics().has_fluid {
        return None;
    }
    let below = at(server, BlockPos::new(ctx.pos.x, ctx.pos.y - 1, ctx.pos.z));
    if !mc_data::tags::block_contains("minecraft:supports_bamboo", below.block().0) {
        return None;
    }
    if below.block().name() == "minecraft:bamboo_sapling" {
        return Some(set(me, "age", "0"));
    }
    if below.block().name() == "minecraft:bamboo" {
        let age = if prop(below, "age") == Some("1") { "1" } else { "0" };
        return Some(set(me, "age", age));
    }
    let above = at(server, BlockPos::new(ctx.pos.x, ctx.pos.y + 1, ctx.pos.z));
    if above.block().name() == "minecraft:bamboo" {
        return Some(set(me, "age", prop(above, "age").unwrap_or("0")));
    }
    Some(Block::from_name("minecraft:bamboo_sapling")?.default_state())
}

/// `BambooStalkBlock.getHeightAboveUpToMax` (`BambooStalkBlock`)
/// — the count of `BAMBOO` cells stacked above `pos` (max 16).
pub fn bamboo_height_above(server: &impl LevelAccess, pos: BlockPos) -> i32 {
    let mut height = 0;
    while height < 16
        && at(server, BlockPos::new(pos.x, pos.y + height + 1, pos.z)).block().name() == "minecraft:bamboo"
    {
        height += 1;
    }
    height
}

/// `BambooStalkBlock.getHeightBelowUpToMax` (`BambooStalkBlock`).
pub fn bamboo_height_below(server: &impl LevelAccess, pos: BlockPos) -> i32 {
    let mut height = 0;
    while height < 16
        && at(server, BlockPos::new(pos.x, pos.y - height - 1, pos.z)).block().name() == "minecraft:bamboo"
    {
        height += 1;
    }
    height
}

/// `BambooStalkBlock.growBamboo` (`BambooStalkBlock`) —
/// writes one new stalk segment above `pos`: the leaves cascade
/// (`NONE` → `SMALL` above a leafless/soil base, `LARGE` + demote the two
/// cells below when the base already carries leaves), `AGE = 1` when this
/// segment is thick or the cell two below is bamboo, and `STAGE = 1`
/// stops the growth at height 15 (always) or 11+ (1/4 roll).
pub fn bamboo_grow_stalk(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, height: i32) {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let two_below_pos = BlockPos::new(pos.x, pos.y - 2, pos.z);
    let two_below = at(server, two_below_pos);
    let mut leaves = "none";
    if height >= 1 {
        if below.block().name() != "minecraft:bamboo" || prop(below, "leaves") == Some("none") {
            leaves = "small";
        } else if below.block().name() == "minecraft:bamboo" && prop(below, "leaves") != Some("none") {
            leaves = "large";
            if two_below.block().name() == "minecraft:bamboo" {
                server.set_block(BlockPos::new(pos.x, pos.y - 1, pos.z), set(below, "leaves", "small"), 3);
                server.set_block(two_below_pos, set(two_below, "leaves", "none"), 3);
            }
        }
    }
    let age = if prop(state, "age") != Some("1") && two_below.block().name() != "minecraft:bamboo" {
        "0"
    } else {
        "1"
    };
    // `(height < 11 || !(random.nextFloat() < 0.25F)) && height != 15` (`BambooStalkBlock`): the float is drawn
    // only past height 10.
    let stage = if (height < 11 || level_next_f32(server) >= 0.25) && height != 15 { "0" } else { "1" };
    let seg = Block::from_name("minecraft:bamboo").map(|b| b.default_state()).unwrap_or(state);
    let seg = set(set(set(seg, "age", age), "leaves", leaves), "stage", stage);
    server.set_block(BlockPos::new(pos.x, pos.y + 1, pos.z), seg, 3);
}

/// `BambooStalkBlock.randomTick` (`BambooStalkBlock`) over
/// `isRandomlyTicking` (`STAGE == 0`, the extracted per-state
/// flag): `nextInt(3) == 0`, an empty cell above with raw brightness ≥ 9
/// and a total height under 16 grow one segment.
pub fn bamboo_stalk_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "stage") != Some("0") {
        return;
    }
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if level_next_int(server, 3) == 0 && at(server, above).is_air() && raw_brightness(server, above, 0) >= 9 {
        let height = bamboo_height_below(server, pos) + 1;
        if height < 16 {
            bamboo_grow_stalk(server, pos, state, height);
        }
    }
}

/// `BambooStalkBlock.updateShape` (`BambooStalkBlock`):
/// a stalk that cannot survive schedules its own delay-1 tick
/// (`tick` destroys it with drops), and a `BAMBOO` above with a
/// bigger `AGE` cycles this cell's `AGE` up (`state.cycle(AGE)`).
pub fn bamboo_stalk_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if !bamboo_sapling_survives(server, pos) {
        schedule_tick(server, pos, state.block(), 1);
    }
    if dir_to_neighbor == dir::UP
        && neighbor_state.block().name() == "minecraft:bamboo"
        && prop(neighbor_state, "age") == Some("1")
        && prop(state, "age") == Some("0")
    {
        return set(state, "age", "1");
    }
    state
}

/// `BambooStalkBlock.isValidBonemealTarget`
/// (`BambooStalkBlock`): the stack is under 16 tall, its top
/// is still growing (`STAGE != 1`) and the growth cell is empty and in
/// build height.
pub fn bamboo_stalk_bonemeal_target(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let height_above = bamboo_height_above(server, pos);
    let height_below = bamboo_height_below(server, pos);
    let growth_pos = BlockPos::new(pos.x, pos.y + height_above + 1, pos.z);
    let top = at(server, BlockPos::new(pos.x, pos.y + height_above, pos.z));
    height_above + height_below + 1 < 16
        && prop(top, "stage") != Some("1")
        && growth_pos.y >= server.min_y()
        && growth_pos.y < server.max_y()
        && at(server, growth_pos).is_air()
}

/// `BambooStalkBlock.performBonemeal` (`BambooStalkBlock`):
/// `1 + nextInt(2)` growths up the stack, each re-checking the growth
/// cell (stop at height 16, a `STAGE = 1` top or a blocked/overworld top).
pub fn bamboo_stalk_perform_bonemeal(server: &mut impl LevelAccess, pos: BlockPos) {
    let mut height_above = bamboo_height_above(server, pos);
    let height_below = bamboo_height_below(server, pos);
    let mut total_height = height_above + height_below + 1;
    let new_bamboo = 1 + level_next_int(server, 2);
    for _ in 0..new_bamboo {
        let top_pos = BlockPos::new(pos.x, pos.y + height_above, pos.z);
        let top_state = at(server, top_pos);
        let growth_pos = BlockPos::new(top_pos.x, top_pos.y + 1, top_pos.z);
        if total_height >= 16
            || prop(top_state, "stage") == Some("1")
            || !at(server, growth_pos).is_air()
            || growth_pos.y < server.min_y()
            || growth_pos.y >= server.max_y()
        {
            return;
        }
        bamboo_grow_stalk(server, top_pos, top_state, total_height);
        height_above += 1;
        total_height += 1;
    }
}

/// `Level.getBrightness(LightLayer.SKY, pos)` — `SkyLightSectionStorage.getLightValue`
/// (`SkyLightSectionStorage`) as the engine keeps it: a section
/// with a stored sky row reads the true local coordinate; a section without
/// one (an all-air cave section skipped by chunk-light init, or a row
/// `SerializableChunkData` dropped because it was homogeneous-0)
/// walks up to the first existing layer and reads its bottom row
/// (`BlockPos.getFlatIndex`, `BlockPos`), and a column above all
/// stored data reads `15`. [`crate::state::World::sky_light_at`] runs that
/// algorithm against the engine's live `topSections`/`currentLowestY`
/// bookkeeping; the old direct row read answered `15` for an absent row,
/// which turned every dark cave under a stored surface layer into full
/// daylight.
///
/// A no-sky dimension reads `0`: `skyEngine == null` hands out the dummy
/// listener (`LayerLightEventListener.DummyLightLayerEventListener`,
/// `LevelLightEngine`), whose `getLightValue` is 0.
pub fn sky_light_of(world: &crate::state::World, pos: BlockPos) -> i32 {
    if !world.has_sky_light() {
        return 0;
    }
    world.sky_light_at(pos)
}

/// `Level.getBrightness(LightLayer.BLOCK, pos)` — the block-light layer only
/// (`FrostedIceBlock.tick` uses it instead of the max when
/// `dimension() == Level.END`, `FrostedIceBlock`). A section with no
/// stored block layer reads `0` (`BlockLightSectionStorage.getLightValue`).
pub fn block_light_of(world: &crate::state::World, pos: BlockPos) -> i32 {
    world.block_light_at(pos)
}

/// `LevelLightEngine.getRawBrightness(pos, skyDampen)`
/// (`LevelLightEngine`) = `max(blockLight, skyLight -
/// skyDampen)`. The layers come from the host's
/// [`crate::access::ShapeContext`] seam so a worldgen shape pass (no light
/// engine yet) reads the same layer defaults.
fn raw_brightness(server: &impl crate::access::ShapeContext, pos: BlockPos, sky_dampen: i32) -> i32 {
    server.block_light_at(pos).max(server.sky_light_at(pos) - sky_dampen)
}

/// `Level.getBrightness(LightLayer.BLOCK, pos)` through the shape seam.
fn block_light(server: &impl crate::access::ShapeContext, pos: BlockPos) -> i32 {
    server.block_light_at(pos)
}

/// `LevelReader.getMaxLocalRawBrightness(pos)` (`LevelReader`)
/// = `getRawBrightness(pos, getSkyDarken())`.
pub(crate) fn max_local_raw_brightness(server: &impl crate::access::ShapeContext, pos: BlockPos) -> i32 {
    raw_brightness(server, pos, server.sky_darken())
}

// ---------------------------------------------------------------------------
// `AzaleaBlock` (`AzaleaBlock`)
// ---------------------------------------------------------------------------

/// `AzaleaBlock.mayPlaceOn` (`AzaleaBlock`, overriding
/// `VegetationBlock`): the cell below must be in the
/// `supports_azalea` tag — not the generic `supports_vegetation`/sturdy
/// face the `BelowSturdy` kind approximates with. Covers both
/// `minecraft:azalea` and `minecraft:flowering_azalea` (one Java class).
pub fn azalea_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("minecraft:supports_azalea", below.block().0)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) with
/// `AzaleaBlock.mayPlaceOn` (`AzaleaBlock`): air as soon as the
/// support below is gone. (The bonemeal triple —
/// `AzaleaBlock`, `TreeGrower.AZALEA` tree placement — runs
/// through the host's live `FeatureLevel` bridge,
/// `beichen_server::gameplay::live_features`.)
pub fn azalea_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if azalea_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `SaplingBlock` (`SaplingBlock`)
// ---------------------------------------------------------------------------

/// The blocks of the `SaplingBlock` class (`Blocks`, one
/// `SaplingBlock` per `TreeGrower`; `minecraft:mangrove_propagule` is
/// `MangrovePropaguleBlock`, its own class).
pub fn is_sapling(name: &str) -> bool {
    matches!(
        name,
        "minecraft:oak_sapling"
            | "minecraft:spruce_sapling"
            | "minecraft:birch_sapling"
            | "minecraft:jungle_sapling"
            | "minecraft:acacia_sapling"
            | "minecraft:cherry_sapling"
            | "minecraft:dark_oak_sapling"
            | "minecraft:pale_oak_sapling"
            | "minecraft:poplar_sapling"
    )
}

/// `SaplingBlock.randomTick` (`SaplingBlock`):
/// `level.getMaxLocalRawBrightness(pos.above()) >= 9 && random.nextInt(7)
/// == 0` → `advanceTree`. The random is `Level.random` (the block tick of
/// `ServerLevel.tickChunk` passes `this.random`).
pub fn sapling_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if raw_brightness(server, above, 0) >= 9
        && server.world_ticks_mut().random.next_int_bound(7) == 0
    {
        sapling_advance(server, pos, state);
    }
}

/// `SaplingBlock.advanceTree` (`SaplingBlock`): STAGE 0 cycles
/// to STAGE 1 with `Block.UPDATE_NONE` (260, `Block`); STAGE 1
/// delegates to `TreeGrower.growTree` (`TreeGrower`) through
/// the host's live `FeatureLevel` bridge ([`LevelAccess::grow_tree`]).
pub fn sapling_advance(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if state.property("stage") == Some("0") {
        server.set_block(pos, set(state, "stage", "1"), 260);
    } else {
        server.grow_tree(pos, state);
    }
}

/// `VegetationBlock.canSurvive`/`mayPlaceOn` (`VegetationBlock,
/// 44-47`) as the `SaplingBlock` class sees it (neither is overridden):
/// `supports_vegetation` below — the `BelowSturdy` kind's sturdy-face
/// default is not tag-exact.
pub fn sapling_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("minecraft:supports_vegetation", below.block().0)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) for the
/// `SaplingBlock` class (no `updateShape` override, `SaplingBlock`):
/// air as soon as `!canSurvive`, for any neighbour direction.
pub fn sapling_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if sapling_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `MangrovePropaguleBlock` (`MangrovePropaguleBlock`) over
// `SaplingBlock` (`SaplingBlock`) + `SimpleWaterloggedBlock`.
// ---------------------------------------------------------------------------

/// `MangrovePropaguleBlock.isHanging` (`MangrovePropaguleBlock`).
pub fn propagule_is_hanging(state: BlockState) -> bool {
    prop(state, "hanging") == Some("true")
}

/// `MangrovePropaguleBlock.isFullyGrown`: `AGE == 4`.
pub fn propagule_is_fully_grown(state: BlockState) -> bool {
    prop(state, "age") == Some("4")
}

/// `MangrovePropaguleBlock.getStateForPlacement`: the placed
/// propagule arrives fully grown (`AGE = 4`); the waterlog pass is the
/// caller's generic `waterlog`.
pub fn propagule_place(me: BlockState) -> BlockState {
    set(me, "age", "4")
}

/// `MangrovePropaguleBlock.canSurvive` over `mayPlaceOn`
///  and `SaplingBlock`/`VegetationBlock.canSurvive`
/// (`VegetationBlock`): hanging needs
/// `#supports_hanging_mangrove_propagule` above (mangrove leaves), standing
/// `#supports_mangrove_propagule` below.
pub fn propagule_survives(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    if propagule_is_hanging(state) {
        let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
        mc_data::tags::block_contains("supports_hanging_mangrove_propagule", above.block().0)
    } else {
        let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
        mc_data::tags::block_contains("supports_mangrove_propagule", below.block().0)
    }
}

/// `MangrovePropaguleBlock.updateShape` (`MangrovePropaguleBlock`):
/// the waterlogged water tick is rescheduled first; then `!canSurvive` collapses
/// to air, for `UP` (its own arm) and every other direction
/// (`VegetationBlock.updateShape`, `VegetationBlock`).
pub fn propagule_shape(server: &mut impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    waterlogged_retick(server, pos, state);
    if propagule_survives(server, state, pos) {
        state
    } else {
        BlockState::AIR
    }
}

/// `MangrovePropaguleBlock.randomTick`: hanging cycles `AGE`
/// up one per tick while `!isFullyGrown` (`state.cycle(AGE)`, flag 2);
/// standing rolls `random.nextInt(7) == 0` → `advanceTree` —
/// no `SaplingBlock.randomTick` brightness gate here.
pub fn propagule_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if propagule_is_hanging(state) {
        if !propagule_is_fully_grown(state) {
            let age = prop(state, "age").and_then(|a| a.parse().ok()).unwrap_or(0);
            server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
        }
    } else if server.world_ticks_mut().random.next_int_bound(7) == 0 {
        sapling_advance(server, pos, state);
    }
}

/// `MangrovePropaguleBlock.performBonemeal`: hanging + not
/// fully grown cycles `AGE` (flag 2), else `SaplingBlock.performBonemeal`
/// (`SaplingBlock`) = `advanceTree`.
pub fn propagule_bonemeal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if propagule_is_hanging(state) && !propagule_is_fully_grown(state) {
        let age = prop(state, "age").and_then(|a| a.parse().ok()).unwrap_or(0);
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
    } else {
        sapling_advance(server, pos, state);
    }
}

/// `DoublePlantBlock.placeAt` (`DoublePlantBlock`): lower +
/// upper halves with `copyWaterloggedFrom`, written with flag 2
/// (`TallGrassBlock.performBonemeal`, `TallFlowerBlock` callers).
pub fn double_plant_place_at(server: &mut impl LevelAccess, pos: BlockPos, grown: BlockState) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    let mut lower = set(grown, "half", "lower");
    let mut upper = set(grown, "half", "upper");
    if grown.property("waterlogged").is_some() {
        let wet = |p: BlockPos| at(server, p).block().name() == "minecraft:water";
        lower = set(lower, "waterlogged", if wet(pos) { "true" } else { "false" });
        upper = set(upper, "waterlogged", if wet(above) { "true" } else { "false" });
    }
    server.set_block(pos, lower, 2);
    server.set_block(above, upper, 2);
}

// ---------------------------------------------------------------------------
// `MushroomBlock` (`MushroomBlock`)
// ---------------------------------------------------------------------------

/// The blocks of the `MushroomBlock` class (`Blocks`).
pub fn is_mushroom(name: &str) -> bool {
    matches!(name, "minecraft:brown_mushroom" | "minecraft:red_mushroom")
}

/// `MushroomBlock.randomTick` (`MushroomBlock`): 1/25 roll, at
/// most four same-kind mushrooms in the 9×3×9 box (`--max <= 0` after the
/// 5th), then a four-step offset walk — `nextInt(3)-1,
/// nextInt(2)-nextInt(2), nextInt(3)-1` per step from the *current* cell —
/// moving to each cell that `isEmptyBlock && canSurvive` accepts, and one
/// final `setBlock(offset, state, 2)` (flag 2 = `UPDATE_CLIENTS`) on the
/// accepted cell.
pub fn mushroom_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if server.world_ticks_mut().random.next_int_bound(25) != 0 {
        return;
    }
    let mut max = 5i32;
    for y in -1..=1 {
        for z in -4..=4 {
            for x in -4..=4 {
                let cell = BlockPos::new(pos.x + x, pos.y + y, pos.z + z);
                if at(server, cell).block() == state.block() {
                    max -= 1;
                    if max <= 0 {
                        return;
                    }
                }
            }
        }
    }
    let mut cur = pos;
    let mut offset = step_from(server, cur);
    for _ in 0..4 {
        if at(server, offset).is_air() && mushroom_survives(server, offset) {
            cur = offset;
        }
        offset = step_from(server, cur);
    }
    if at(server, offset).is_air() && mushroom_survives(server, offset) {
        server.set_block(offset, state, 2);
    }
}

/// The per-step `pos.offset(nextInt(3)-1, nextInt(2)-nextInt(2),
/// nextInt(3)-1)` draw of [`mushroom_random_tick`]
/// (`MushroomBlock`) — straight off `Level.random`.
fn step_from(server: &mut impl LevelAccess, from: BlockPos) -> BlockPos {
    let random = &mut server.world_ticks_mut().random;
    BlockPos::new(
        from.x + random.next_int_bound(3) - 1,
        from.y + random.next_int_bound(2) - random.next_int_bound(2),
        from.z + random.next_int_bound(3) - 1,
    )
}

/// `MushroomBlock.canSurvive` (`MushroomBlock`):
/// `overrides_mushroom_light_requirement` below, else block light < 13
/// and a sturdy upper face (including top slabs). Sky light does not gate
/// survival: the oracle places (and keeps, through a below-neighbour
/// shape update) mushrooms at sky 15 / block 0.
pub fn mushroom_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let below_state = at(server, below);
    if mc_data::tags::block_contains(
        "minecraft:overrides_mushroom_light_requirement",
        below_state.block().0,
    ) {
        return true;
    }
    server.block_light_at(pos) < 13 && sturdy(server, below, dir::UP)
}

/// `MossyCarpetBlock.getStateForPlacement` (`MossyCarpetBlock`): a base
/// carpet (`bottom=true`) drapes a `low` side against every horizontal
/// neighbour whose face toward the carpet is sturdy; other sides stay
/// `none`.
pub fn mossy_carpet_place(server: &impl crate::access::ShapeContext, me: BlockState, pos: BlockPos) -> BlockState {
    let mut state = me;
    for d in [dir::NORTH, dir::SOUTH, dir::EAST, dir::WEST] {
        let side = if sturdy(server, offset(pos, d), dir::opposite(d)) {
            "low"
        } else {
            "none"
        };
        state = set(state, dir::name(d), side);
    }
    state
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) with
/// `MushroomBlock.canSurvive` (`MushroomBlock`): the mushroom is
/// air as soon as [`mushroom_survives`] fails. Unlike the `BelowSturdy`
/// delayed tick, the shape pass itself returns the air, so
/// `LevelChunk.postProcessGeneration` (`LevelChunk`) observes it
/// at promotion (worldgen: a mushroom a feature placed next to fire is
/// removed when the chunk is promoted).
pub fn mushroom_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if mushroom_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `NyliumBlock` (`NyliumBlock`)
// ---------------------------------------------------------------------------

/// The blocks of the `NyliumBlock` class (`Blocks`).
pub fn is_nylium(name: &str) -> bool {
    matches!(name, "minecraft:warped_nylium" | "minecraft:crimson_nylium")
}

/// `NyliumBlock.randomTick` (`NyliumBlock`): decay to netherrack
/// with `setBlockAndUpdate` (= `setBlock(..., 3)`, `Level`)
/// when `canBeNylium` has failed.
pub fn nylium_random_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    if !nylium_can_be(server, pos) {
        if let Some(netherrack) = Block::from_name("minecraft:netherrack") {
            server.set_block(pos, netherrack.default_state(), 3);
        }
    }
}

/// `NyliumBlock.canBeNylium` (`NyliumBlock`):
/// `LightEngine.getLightDampeningInto(state, aboveState, Direction.UP,
/// aboveState.getLightDampening()) < 15`
/// (`LightEngine`).
fn nylium_can_be(server: &impl LevelAccess, pos: BlockPos) -> bool {
    let me = at(server, pos);
    let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
    mc_world::light::shape::light_dampening_into(
        me,
        above,
        mc_world::light::shape::Dir::Up,
        above.physics().light_dampening as i32,
    ) < 15
}

// ---------------------------------------------------------------------------
// `CropBlock`/`BeetrootBlock`
// ({CropBlock,BeetrootBlock})
// ---------------------------------------------------------------------------

/// Per-name `CropBlock` subclass data: `getBaseSeedId`, `getMaxAge` and the
/// `BeetrootBlock` overrides. `minecraft:beetroots` (B5 S05),
/// `minecraft:carrots` (B5 S07), `minecraft:wheat` (plain `CropBlock`,
/// `CropBlock`) and `minecraft:potatoes` (`PotatoBlock`,
/// seed only) are wired.
pub struct CropSpec {
    /// `getBaseSeedId` (`CropBlock`, overridden at
    /// `BeetrootBlock` and `CarrotBlock`).
    pub seed: &'static str,
    /// `getMaxAge` (`CropBlock` = 7, overridden at
    /// `BeetrootBlock` = 3).
    pub max_age: u32,
    /// `BeetrootBlock.randomTick` (`BeetrootBlock`): roll
    /// `nextInt(3)` first and skip the `CropBlock.randomTick` body on 0 —
    /// the 1/3 slower growth rule (the roll is consumed either way).
    pub slow_third: bool,
    /// `BeetrootBlock.getBonemealAgeIncrease` (`BeetrootBlock`):
    /// `super.getBonemealAgeIncrease / 3` — integer division, so a beetroot
    /// gains +0 on one bonemeal roll in four.
    pub bonemeal_div: u32,
    /// A fixed `getBonemealAgeIncrease` (`TorchflowerCropBlock`
    /// = 1) — `None` for the `Mth.nextInt(2, 5) / bonemeal_div` ladder.
    pub bonemeal_increase: Option<u32>,
    /// `TorchflowerCropBlock.getStateForAge` (`TorchflowerCropBlock`):
    /// the age-`max_age` write lands on this *other* block (the grown
    /// `minecraft:torchflower`) instead of this block's `age` property.
    pub matures_to: Option<&'static str>,
}

/// The `CropBlock` subclass row for `name`, if any.
pub fn crop(name: &str) -> Option<CropSpec> {
    match name {
        "minecraft:beetroots" => Some(CropSpec {
            seed: "minecraft:beetroot_seeds",
            max_age: 3,
            slow_third: true,
            bonemeal_div: 3,
            bonemeal_increase: None,
            matures_to: None,
        }),
        // `CarrotBlock` adds no override beyond `getBaseSeedId`
        // (`CarrotBlock` = `Items.CARROT`) — plain `CropBlock`
        // growth and `getBonemealAgeIncrease` (`CropBlock`).
        "minecraft:carrots" => Some(CropSpec {
            seed: "minecraft:carrot",
            max_age: 7,
            slow_third: false,
            bonemeal_div: 1,
            bonemeal_increase: None,
            matures_to: None,
        }),
        // `CropBlock` itself (`CropBlock`): wheat, plain growth.
        "minecraft:wheat" => Some(CropSpec {
            seed: "minecraft:wheat_seeds",
            max_age: 7,
            slow_third: false,
            bonemeal_div: 1,
            bonemeal_increase: None,
            matures_to: None,
        }),
        // `PotatoBlock.getBaseSeedId` (`PotatoBlock` = `Items.POTATO`).
        "minecraft:potatoes" => Some(CropSpec {
            seed: "minecraft:potato",
            max_age: 7,
            slow_third: false,
            bonemeal_div: 1,
            bonemeal_increase: None,
            matures_to: None,
        }),
        // `TorchflowerCropBlock` (`TorchflowerCropBlock`) over
        // `CropBlock`: `getMaxAge` = 2 with `getStateForAge(2)`
        // writing the grown `minecraft:torchflower` block, the
        // `random.nextInt(3) != 0` gate ( = the beetroot-style 2/3
        // slow third) and a fixed +1 `getBonemealAgeIncrease`.
        "minecraft:torchflower_crop" => Some(CropSpec {
            seed: "minecraft:torchflower_seeds",
            max_age: 2,
            slow_third: true,
            bonemeal_div: 1,
            bonemeal_increase: Some(1),
            matures_to: Some("minecraft:torchflower"),
        }),
        _ => None,
    }
}

/// `CropBlock.getAge` (`CropBlock`) — the `age` property.
fn crop_age(state: BlockState) -> u32 {
    prop(state, "age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

/// `CropBlock.getStateForAge` (`CropBlock`) with the
/// `TorchflowerCropBlock` override (`TorchflowerCropBlock`):
/// the age-`max_age` write lands on the grown `matures_to` block.
fn crop_state_for_age(spec: &CropSpec, state: BlockState, age: u32) -> BlockState {
    if let Some(target) = spec.matures_to {
        if age >= spec.max_age {
            if let Some(b) = Block::from_name(target) {
                return b.default_state();
            }
        }
    }
    set(state, "age", &age.to_string())
}

/// `CropBlock.randomTick` (`CropBlock`) with the
/// `BeetrootBlock.randomTick` gate (`BeetrootBlock`):
/// brightness ≥ 9 (`getRawBrightness(pos, 0)`), age < max, then
/// `nextInt((int)(25.0F / growthSpeed) + 1) == 0` grows one age with
/// flag 2. (`isRandomlyTicking` = `!isMaxAge`, `CropBlock`, is
/// already the per-state `physics().randomly_ticking` data flag.)
pub fn crop_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some(spec) = crop(state.block().name()) else { return };
    // `randomTick(state, level, pos, random)` gets `level.random` (ServerLevel.tickChunk). The beetroot gate's
    // `random.nextInt(3)` (`BeetrootBlock`) and the growth roll both come from that stream.
    if spec.slow_third {
        if level_next_int(server, 3) != 0 {
            crop_random_tick_body(server, pos, state, &spec);
        }
    } else {
        crop_random_tick_body(server, pos, state, &spec);
    }
}

/// The `CropBlock.randomTick` body behind the beetroot gate.
fn crop_random_tick_body(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, spec: &CropSpec) {
    if raw_brightness(server, pos, 0) < 9 {
        return;
    }
    let age = crop_age(state);
    if age >= spec.max_age {
        return;
    }
    let speed = crop_growth_speed(server, state.block(), pos);
    if level_next_int(server, (25.0f32 / speed) as i32 + 1) == 0 {
        server.set_block(pos, crop_state_for_age(spec, state, age + 1), 2);
    }
}

/// `Random.nextInt(bound)` from the level's random source (`Level.getRandom()`, the `random` argument of
/// `randomTick`/`tick`/`updateShape`), or from the game stream on a host without one (a worldgen region, see
/// `ShapeContext::level_random`).
pub(crate) fn level_next_int(server: &mut impl crate::access::ShapeContext, bound: i32) -> i32 {
    let drawn = server.level_random().map(|r| r.next_int_bound(bound));
    drawn.unwrap_or_else(|| server.game_rng().next_int(bound))
}

/// `Random.nextFloat()` from the level's random source, with the same worldgen fallback as [`level_next_int`].
pub(crate) fn level_next_f32(server: &mut impl crate::access::ShapeContext) -> f32 {
    let drawn = server.level_random().map(|r| r.next_float());
    drawn.unwrap_or_else(|| server.game_rng().next_f32())
}

/// `Random.nextDouble()` from the level's random source, with the same worldgen fallback as [`level_next_int`].
pub(crate) fn level_next_f64(server: &mut impl crate::access::ShapeContext) -> f64 {
    let drawn = server.level_random().map(|r| r.next_double());
    drawn.unwrap_or_else(|| server.game_rng().next_f64())
}

/// `CropBlock.getGrowthSpeed` (`CropBlock`): 1.0 plus the
/// `grows_crops` soil cells below (3.0 with `moisture > 0`, side cells at
/// 1/4 weight), halved by same-crop horizontal+vertical or diagonal
/// neighbours.
pub fn crop_growth_speed(server: &impl LevelAccess, me: Block, pos: BlockPos) -> f32 {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let mut speed = 1.0f32;
    for xx in -1i32..=1 {
        for zz in -1i32..=1 {
            let mut block_speed = 0.0f32;
            let st = at(server, BlockPos::new(below.x + xx, below.y, below.z + zz));
            if mc_data::tags::block_contains("minecraft:grows_crops", st.block().0) {
                block_speed = 1.0;
                let moisture = prop(st, "moisture").and_then(|m| m.parse::<i32>().ok()).unwrap_or(0);
                if moisture > 0 {
                    block_speed = 3.0;
                }
            }
            if xx != 0 || zz != 0 {
                block_speed /= 4.0;
            }
            speed += block_speed;
        }
    }
    let same = |p: BlockPos| at(server, p).block() == me;
    let west = BlockPos::new(pos.x - 1, pos.y, pos.z);
    let east = BlockPos::new(pos.x + 1, pos.y, pos.z);
    let north = BlockPos::new(pos.x, pos.y, pos.z - 1);
    let south = BlockPos::new(pos.x, pos.y, pos.z + 1);
    let horizontal = same(west) || same(east);
    let vertical = same(north) || same(south);
    if horizontal && vertical {
        speed /= 2.0;
    } else {
        let diagonal = same(BlockPos::new(west.x, pos.y, north.z))
            || same(BlockPos::new(east.x, pos.y, north.z))
            || same(BlockPos::new(east.x, pos.y, south.z))
            || same(BlockPos::new(west.x, pos.y, south.z));
        if diagonal {
            speed /= 2.0;
        }
    }
    speed
}

/// `CropBlock.growCrops` (`CropBlock`) with
/// `getBonemealAgeIncrease` (`CropBlock` = `Mth.nextInt(random,
/// 2, 5)`, inclusive both ends: `Mth`), the `BeetrootBlock`
/// override (`BeetrootBlock`, `super / 3`) and the fixed +1 of
/// `TorchflowerCropBlock` (`TorchflowerCropBlock`):
/// `age = min(max, age + increase)` with flag 2.
pub fn crop_grow_crops(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some(spec) = crop(state.block().name()) else { return };
    // `Mth.nextInt(random, 2, 5)` = `random.nextInt(4) + 2` → 2..=5 (Mth).
    let increase = match spec.bonemeal_increase {
        Some(fixed) => fixed as i32,
        None => (2 + level_next_int(server, 4)) / (spec.bonemeal_div as i32).max(1),
    };
    let age = crop_age(state);
    let next = age.saturating_add(increase.max(0) as u32).min(spec.max_age);
    server.set_block(pos, crop_state_for_age(&spec, state, next), 2);
}

/// `CropBlock.canSurvive` (`CropBlock`) = `hasSufficientLight`
/// (raw brightness ≥ 8) + `mayPlaceOn` (the cell
/// below in `supports_crops`).
pub fn crop_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    if raw_brightness(server, pos, 0) < 8 {
        return false;
    }
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("minecraft:supports_crops", below.block().0)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) with
/// `CropBlock.canSurvive`: air as soon as the crop cannot survive (any
/// neighbour direction).
pub fn crop_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if crop_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `SugarCaneBlock` (`SugarCaneBlock`)
// ---------------------------------------------------------------------------

/// `SugarCaneBlock.canSurvive` (`SugarCaneBlock`): another cane
/// below, or a `supports_sugar_cane` cell below whose four horizontal
/// neighbours hold `supports_sugar_cane_adjacently` water (the fluid tag —
/// waterlogged cells included — or the block tag: frosted ice).
pub fn sugar_cane_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let below_state = at(server, below);
    if below_state.block().name() == "minecraft:sugar_cane" {
        return true;
    }
    if !mc_data::tags::block_contains("minecraft:supports_sugar_cane", below_state.block().0) {
        return false;
    }
    for d in [dir::WEST, dir::EAST, dir::NORTH, dir::SOUTH] {
        let (dx, _, dz) = dir::step(d);
        let rel = BlockPos::new(below.x + dx, below.y, below.z + dz);
        let st = at(server, rel);
        let phys = st.physics();
        let fluid_ok = phys.has_fluid
            && mc_data::tags::contains("minecraft:fluid", "supports_sugar_cane_adjacently", phys.fluid_type);
        if fluid_ok
            || mc_data::tags::block_contains("minecraft:supports_sugar_cane_adjacently", st.block().0)
        {
            return true;
        }
    }
    false
}

/// `SugarCaneBlock.randomTick` (`SugarCaneBlock`) — no roll: any
/// random tick on a cane whose top cell is free and whose column is under 3
/// tall either plants the next cane above (`setBlockAndUpdate` — flag 3)
/// and resets this block's `AGE` to 0, or steps `AGE` up one; both writes
/// use flag 260 (`UPDATE_INVISIBLE | UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS`).
pub fn sugar_cane_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if !at(server, above).is_air() {
        return;
    }
    let mut height = 1i32;
    while at(server, BlockPos::new(pos.x, pos.y - height, pos.z)).block().name() == "minecraft:sugar_cane" {
        height += 1;
    }
    if height >= 3 {
        return;
    }
    let age = prop(state, "age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    let flags = crate::update::flags::UPDATE_INVISIBLE | crate::update::flags::UPDATE_SKIP_BLOCK_ENTITY_SIDEEFFECTS;
    if age == 15 {
        if let Some(cane) = Block::from_name("minecraft:sugar_cane") {
            server.set_block(above, cane.default_state(), 3);
        }
        server.set_block(pos, set(state, "age", "0"), flags);
    } else {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), flags);
    }
}

// ---------------------------------------------------------------------------
// `FlowerBlock` (`FlowerBlock`)
// ---------------------------------------------------------------------------

/// The `FlowerBlock` registrations (`Blocks`, `new FlowerBlock(
/// effect, seconds, …)`): the simple flowers share
/// `VegetationBlock.canSurvive`/`updateShape`
/// (`VegetationBlock`) — `supports_vegetation` below.
pub fn is_flower(name: &str) -> bool {
    matches!(
        name,
        "minecraft:allium"
            | "minecraft:azure_bluet"
            | "minecraft:blue_orchid"
            | "minecraft:cornflower"
            | "minecraft:dandelion"
            | "minecraft:golden_dandelion"
            | "minecraft:lily_of_the_valley"
            | "minecraft:orange_tulip"
            | "minecraft:oxeye_daisy"
            | "minecraft:pink_tulip"
            | "minecraft:poppy"
            | "minecraft:red_tulip"
            | "minecraft:torchflower"
            | "minecraft:white_tulip"
    )
}

/// `VegetationBlock.canSurvive`/`mayPlaceOn` (`VegetationBlock,
/// 44-47`) for the flowers: `supports_vegetation` below (the same check as
/// the saplings, [`sapling_survives`]).
pub fn flower_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    sapling_survives(server, pos)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) for the
/// flowers: air as soon as the soil below leaves.
pub fn flower_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if flower_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

/// `WitherRoseBlock.mayPlaceOn` (`WitherRoseBlock`) over
/// `VegetationBlock.canSurvive` (`VegetationBlock`): the
/// `supports_wither_rose` tag (the vegetation soil plus netherrack, soul
/// sand and soul soil).
pub fn wither_rose_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("minecraft:supports_wither_rose", below.block().0)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) for the
/// wither rose: air as soon as its soil below leaves.
pub fn wither_rose_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if wither_rose_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `SweetBerryBushBlock` (`SweetBerryBushBlock`)
// ---------------------------------------------------------------------------

/// `SweetBerryBushBlock.randomTick` (`SweetBerryBushBlock`):
/// `age < 3 && random.nextInt(5) == 0 && getRawBrightness(pos.above(), 0)
/// >= 9` grows one age with flag 2. (`isRandomlyTicking`, =
/// `age < 3`, is the per-state `randomly_ticking` data flag.)
pub fn sweet_berry_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let age = prop(state, "age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    if age >= 3 {
        return;
    }
    if level_next_int(server, 5) != 0 {
        return;
    }
    if raw_brightness(server, BlockPos::new(pos.x, pos.y + 1, pos.z), 0) < 9 {
        return;
    }
    let new_state = set(state, "age", &(age + 1).to_string());
    server.set_block(pos, new_state, 2);
    // `level.gameEvent(GameEvent.BLOCK_CHANGE, pos, GameEvent.Context.of(newState))` (`SweetBerryBushBlock`).
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(new_state)),
    );
}

/// `SweetBerryBushBlock.canSurvive` over `VegetationBlock.canSurvive`/
/// `mayPlaceOn` (`VegetationBlock`):
/// `supports_vegetation` below (the same check as the saplings,
/// [`sapling_survives`]).
pub fn sweet_berry_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    sapling_survives(server, pos)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) with the
/// sweet berry survival rule: air as soon as the bush cannot survive.
pub fn sweet_berry_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if sweet_berry_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

// ---------------------------------------------------------------------------
// `NetherWartBlock` (`NetherWartBlock`) — the nether wart crop over
// `VegetationBlock` (`VegetationBlock`).
// ---------------------------------------------------------------------------

/// `NetherWartBlock.mayPlaceOn` (`NetherWartBlock`) over
/// `VegetationBlock.canSurvive` (`VegetationBlock`):
/// `#minecraft:supports_nether_wart` below (26.2: soul sand only) — no
/// light gate, unlike the `CropBlock` crops.
pub fn nether_wart_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    mc_data::tags::block_contains("supports_nether_wart", below.block().0)
}

/// `VegetationBlock.updateShape` (`VegetationBlock`) for the
/// wart: air as soon as it cannot survive.
pub fn nether_wart_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> BlockState {
    if nether_wart_survives(server, pos) {
        state
    } else {
        BlockState::AIR
    }
}

/// `NetherWartBlock.randomTick` (`NetherWartBlock`): `age < 3`
/// and a 1/10 roll (`random.nextInt(10) == 0`) step `AGE` up one
/// (`setBlock(pos, state, 2)`). The `isRandomlyTicking` age gate
///  is the per-state `randomly_ticking` data flag.
pub fn nether_wart_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let age = prop(state, "age").and_then(|a| a.parse().ok()).unwrap_or(0);
    if age < 3 && level_next_int(server, 10) == 0 {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
    }
}

// ---------------------------------------------------------------------------
// `PitcherCropBlock` (`PitcherCropBlock`) over `DoublePlantBlock`
// (`DoublePlantBlock`) + `BonemealableBlock`.
// ---------------------------------------------------------------------------

fn pitcher_age(state: BlockState) -> u32 {
    prop(state, "age").and_then(|a| a.parse().ok()).unwrap_or(0)
}

/// `PitcherCropBlock.isDouble` (`PitcherCropBlock`): the crop
/// becomes a two-block plant at `AGE >= 3`
/// (`DOUBLE_PLANT_AGE_INTERSECTION`).
pub fn pitcher_is_double(age: u32) -> bool {
    age >= 3
}

/// `PitcherCropBlock.getLowerHalf` — the lower cell + state
/// from either half's position.
fn pitcher_lower_half(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> Option<(BlockPos, BlockState)> {
    if prop(state, "half") == Some("lower") {
        return Some((pos, state));
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let st = at(server, below);
    (st.block() == state.block() && prop(st, "half") == Some("lower")).then_some((below, st))
}

/// `PitcherCropBlock.canGrow`: not max age, the
/// `CropBlock.hasSufficientLight` gate (raw brightness >= 8),
/// the cell above inside build height, and for the double stages an
/// air-or-crop cell above (`canGrowInto`).
pub fn pitcher_can_grow(server: &impl LevelAccess, pos: BlockPos, state: BlockState, new_age: u32) -> bool {
    if pitcher_age(state) >= 4 || raw_brightness(server, pos, 0) < 8 {
        return false;
    }
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if above.y < server.min_y() || above.y >= server.max_y() {
        return false;
    }
    if !pitcher_is_double(new_age) {
        return true;
    }
    let st = at(server, above);
    st.is_air() || st.block().name() == "minecraft:pitcher_crop"
}

/// `PitcherCropBlock.grow`: `min(age + increase, 4)` gated by
/// `canGrow`; the lower write is flag 2 and the double-stage upper half
/// flag 3.
pub fn pitcher_grow(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, increase: u32) {
    let new_age = (pitcher_age(state) + increase).min(4);
    if !pitcher_can_grow(server, pos, state, new_age) {
        return;
    }
    let lower = set(state, "age", &new_age.to_string());
    server.set_block(pos, lower, 2);
    if pitcher_is_double(new_age) {
        let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
        server.set_block(above, set(lower, "half", "upper"), 3);
    }
}

/// `PitcherCropBlock.randomTick` over `CropBlock.getGrowthSpeed`
/// (`CropBlock`, [`crop_growth_speed`]): the
/// `nextInt((int)(25.0F / speed) + 1) == 0` roll grows one. The
/// `isRandomlyTicking` gate (LOWER + not max age) is the
/// per-state `randomly_ticking` data flag.
pub fn pitcher_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let speed = crop_growth_speed(server, state.block(), pos);
    if level_next_int(server, (25.0f32 / speed) as i32 + 1) == 0 {
        pitcher_grow(server, pos, state, 1);
    }
}

/// `PitcherCropBlock.canSurvive` over `mayPlaceOn`
/// (`#supports_crops`) and `DoublePlantBlock.canSurvive`
/// (`DoublePlantBlock`): the upper half needs its lower below,
/// the lower the `sufficientLight` gate plus crop soil.
pub fn pitcher_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    if prop(state, "half") == Some("upper") {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let st = at(server, below);
        return st.block() == state.block() && prop(st, "half") == Some("lower");
    }
    if raw_brightness(server, pos, 0) < 8 {
        return false;
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    mc_data::tags::block_contains("supports_crops", at(server, below).block().0)
}

/// `TallSeagrassBlock.canSurvive` (`TallSeagrassBlock`): the upper half needs a `tall_seagrass` lower half
/// below; the lower half needs `mayPlaceOn` below (`TallSeagrassBlock`: sturdy UP face and not
/// `#cannot_support_seagrass`) and water at its own cell (`super.canSurvive` plus `fluidState.isFull()`).
pub fn tall_seagrass_survives(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if prop(state, "half") == Some("upper") {
        let st = at(server, below);
        return st.block() == state.block() && prop(st, "half") == Some("lower");
    }
    sturdy(server, below, dir::UP)
        && !mc_data::tags::block_contains("minecraft:cannot_support_seagrass", at(server, below).block().0)
        && is_water_fluid(server, pos)
}

/// `DoublePlantBlock.updateShape` (`DoublePlantBlock`) over the tall seagrass: the half whose partner
/// is gone pops; otherwise `VegetationBlock.updateShape` (air once `!canSurvive`, any direction).
pub fn tall_seagrass_shape(
    server: &impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let half_upper = prop(state, "half") == Some("upper");
    let toward_pair = dir_to_neighbor == if half_upper { dir::DOWN } else { dir::UP };
    let partner = neighbor_state.block() == state.block() && prop(neighbor_state, "half") != prop(state, "half");
    if toward_pair && !partner {
        return BlockState::AIR;
    }
    if tall_seagrass_survives(server, state, pos) {
        state
    } else {
        BlockState::AIR
    }
}

/// `PitcherCropBlock.updateShape`: the double stages follow
/// `DoublePlantBlock.updateShape` (`DoublePlantBlock` — the
/// half whose pair is gone pops), the single stages pop whenever
/// `canSurvive` fails. Both collapse to the pair check plus the
/// `canSurvive` pop.
pub fn pitcher_shape(
    server: &impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    // `PitcherCropBlock.updateShape` (PitcherCropBlock): a single stage (`!isDouble`) pops only when `canSurvive`
    // fails, whatever the direction; the pair check below is `DoublePlantBlock.updateShape` (DoublePlantBlock),
    // which only double stages follow.
    if !pitcher_is_double(pitcher_age(state)) {
        return if pitcher_survives(server, pos, state) { state } else { BlockState::AIR };
    }
    let half_upper = prop(state, "half") == Some("upper");
    let toward_pair = dir_to_neighbor == if half_upper { dir::DOWN } else { dir::UP };
    if toward_pair {
        let paired = neighbor_state.block() == state.block()
            && (prop(neighbor_state, "half") == Some("upper")) != half_upper;
        if !paired {
            return BlockState::AIR;
        }
    }
    if pitcher_survives(server, pos, state) {
        state
    } else {
        BlockState::AIR
    }
}

/// `DoublePlantBlock.canSurvive` (`DoublePlantBlock`) over `VegetationBlock.canSurvive` (`VegetationBlock`,
/// `mayPlaceOn` not overridden: `supports_vegetation` below). The upper half needs its lower half below.
pub fn double_plant_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    if prop(state, "half") == Some("upper") {
        let st = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
        return st.block() == state.block() && prop(st, "half") == Some("lower");
    }
    sapling_survives(server, pos)
}

/// `DoublePlantBlock.updateShape` (`DoublePlantBlock`): a half whose partner is gone pops when the neighbour in
/// the pair direction is not the matching half; otherwise `VegetationBlock.updateShape` (air once `!canSurvive`, any direction).
pub fn double_plant_shape(
    server: &impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let half_upper = prop(state, "half") == Some("upper");
    let toward_pair = dir_to_neighbor == if half_upper { dir::DOWN } else { dir::UP };
    if toward_pair {
        let paired = neighbor_state.block() == state.block()
            && (prop(neighbor_state, "half") == Some("upper")) != half_upper;
        if !paired {
            return BlockState::AIR;
        }
    }
    if double_plant_survives(server, pos, state) {
        state
    } else {
        BlockState::AIR
    }
}

/// `SmallDripleafBlock` is a `DoublePlantBlock` (`SmallDripleafBlock`). `DoublePlantBlock.updateShape`
/// (`DoublePlantBlock`) returns air for a vertical neighbour change in the pair direction when the partner half
/// is not there; every other change runs `VegetationBlock.updateShape` (`VegetationBlock`), which pops the half
/// on any direction once `canSurvive` fails. An upper half survives only over its lower half (`DoublePlantBlock`);
/// a lower half uses `SmallDripleafBlock.canSurvive` (`SmallDripleafBlock`), approximated by the full-face rule.
pub fn small_dripleaf_shape(
    server: &impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let upper = prop(state, "half") == Some("upper");
    let vertical = dir_to_neighbor == dir::UP || dir_to_neighbor == dir::DOWN;
    let pair_direction = dir_to_neighbor == if upper { dir::DOWN } else { dir::UP };
    let partner_mismatch =
        neighbor_state.block() == state.block() && (prop(neighbor_state, "half") == Some("upper")) != upper;
    if vertical && pair_direction && !partner_mismatch {
        return BlockState::AIR;
    }
    let survives = if upper {
        let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
        below.block() == state.block() && prop(below, "half") == Some("lower")
    } else {
        super::grow::below_sturdy_survives(server, state, pos)
    };
    if survives { state } else { BlockState::AIR }
}

/// `PitcherCropBlock.isValidBonemealTarget`: the lower half
/// (`getLowerHalf`) plus `canGrow(lower, age + 1)`.
pub fn pitcher_can_grow_bonemeal(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let Some((lp, ls)) = pitcher_lower_half(server, pos, state) else {
        return false;
    };
    pitcher_can_grow(server, lp, ls, pitcher_age(ls) + 1)
}

/// `PitcherCropBlock.performBonemeal`: `grow(lower, 1)`
/// (`BONEMEAL_INCREASE`).
pub fn pitcher_bonemeal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if let Some((lp, ls)) = pitcher_lower_half(server, pos, state) {
        pitcher_grow(server, lp, ls, 1);
    }
}

// ---------------------------------------------------------------------------
// `FlowerPotBlock` (FlowerPotBlock)
// ---------------------------------------------------------------------------

/// The `(content, pot)` pairs of the `new FlowerPotBlock(content, ...)` calls
/// in `Blocks` (2674-2713, 4272, 4876-4879, 5562-5564, 5694-5698): the 38
/// pottable blocks. The empty `minecraft:flower_pot` (`FlowerPotBlock(AIR, ..)`,
/// `Blocks`) has no row.
pub const FLOWER_POT_CONTENTS: &[(&str, &str)] = &[
    ("minecraft:torchflower", "minecraft:potted_torchflower"),
    ("minecraft:oak_sapling", "minecraft:potted_oak_sapling"),
    ("minecraft:spruce_sapling", "minecraft:potted_spruce_sapling"),
    ("minecraft:birch_sapling", "minecraft:potted_birch_sapling"),
    ("minecraft:jungle_sapling", "minecraft:potted_jungle_sapling"),
    ("minecraft:acacia_sapling", "minecraft:potted_acacia_sapling"),
    ("minecraft:cherry_sapling", "minecraft:potted_cherry_sapling"),
    ("minecraft:dark_oak_sapling", "minecraft:potted_dark_oak_sapling"),
    ("minecraft:pale_oak_sapling", "minecraft:potted_pale_oak_sapling"),
    ("minecraft:poplar_sapling", "minecraft:potted_poplar_sapling"),
    ("minecraft:mangrove_propagule", "minecraft:potted_mangrove_propagule"),
    ("minecraft:fern", "minecraft:potted_fern"),
    ("minecraft:dandelion", "minecraft:potted_dandelion"),
    ("minecraft:golden_dandelion", "minecraft:potted_golden_dandelion"),
    ("minecraft:poppy", "minecraft:potted_poppy"),
    ("minecraft:blue_orchid", "minecraft:potted_blue_orchid"),
    ("minecraft:allium", "minecraft:potted_allium"),
    ("minecraft:azure_bluet", "minecraft:potted_azure_bluet"),
    ("minecraft:red_tulip", "minecraft:potted_red_tulip"),
    ("minecraft:orange_tulip", "minecraft:potted_orange_tulip"),
    ("minecraft:white_tulip", "minecraft:potted_white_tulip"),
    ("minecraft:pink_tulip", "minecraft:potted_pink_tulip"),
    ("minecraft:oxeye_daisy", "minecraft:potted_oxeye_daisy"),
    ("minecraft:cornflower", "minecraft:potted_cornflower"),
    ("minecraft:lily_of_the_valley", "minecraft:potted_lily_of_the_valley"),
    ("minecraft:wither_rose", "minecraft:potted_wither_rose"),
    ("minecraft:red_mushroom", "minecraft:potted_red_mushroom"),
    ("minecraft:brown_mushroom", "minecraft:potted_brown_mushroom"),
    ("minecraft:dead_bush", "minecraft:potted_dead_bush"),
    ("minecraft:cactus", "minecraft:potted_cactus"),
    ("minecraft:bamboo", "minecraft:potted_bamboo"),
    ("minecraft:crimson_fungus", "minecraft:potted_crimson_fungus"),
    ("minecraft:warped_fungus", "minecraft:potted_warped_fungus"),
    ("minecraft:crimson_roots", "minecraft:potted_crimson_roots"),
    ("minecraft:warped_roots", "minecraft:potted_warped_roots"),
    ("minecraft:azalea", "minecraft:potted_azalea_bush"),
    ("minecraft:flowering_azalea", "minecraft:potted_flowering_azalea_bush"),
    ("minecraft:open_eyeblossom", "minecraft:potted_open_eyeblossom"),
    ("minecraft:closed_eyeblossom", "minecraft:potted_closed_eyeblossom"),
];

/// `POTTED_BY_CONTENT.getOrDefault(blockItem.getBlock(), AIR)`
/// (`FlowerPotBlock`): the pot a plant block fills. `None` is `AIR`,
/// a non-pottable item: `TRY_WITH_EMPTY_HAND`.
pub fn potted_for_content(content: &str) -> Option<&'static str> {
    FLOWER_POT_CONTENTS.iter().find(|(c, _)| *c == content).map(|(_, pot)| *pot)
}

/// `FlowerPotBlock.getPotted()` (`FlowerPotBlock`): the plant a
/// pot holds; `None` for the empty pot (`isEmpty`).
pub fn pot_content(name: &str) -> Option<&'static str> {
    FLOWER_POT_CONTENTS.iter().find(|(_, pot)| *pot == name).map(|(c, _)| *c)
}

/// Any `FlowerPotBlock` state: the empty pot or one of the potted blocks.
pub fn is_flower_pot(name: &str) -> bool {
    name == "minecraft:flower_pot" || pot_content(name).is_some()
}

/// `EnvironmentAttributes.EYEBLOSSOM_OPEN` on the overworld day timeline
/// (`data/minecraft/timeline/day.json:78-88`: true at 12600, false at 23401):
/// open for ticks 12600..=23400 of the 24000-tick day.
pub fn eyeblossom_open_at(time_of_day: i64) -> bool {
    crate::environment::day_bool("gameplay/eyeblossom_open", time_of_day, false)
}

/// `FlowerPotBlock.randomTick` (`FlowerPotBlock`) for the potted
/// eyeblossoms: when `EYEBLOSSOM_OPEN` disagrees with the flower in the pot,
/// swap to its twin (`opposite`, flag 3) and play the long switch sound of the
/// new type (`EyeblossomBlock.Type.longSwitchSound`, `EyeblossomBlock`).
/// `spawnTransformParticle` is not ported: `LevelAccess` has no particle sink.
/// Dimensions without skylight carry no `day.json` track (`the_nether` and
/// `the_end` name their own timeline tags in `dimension_type/*.json`), so the
/// attribute is `TriState.DEFAULT` and `toBoolean(isOpen)` keeps the flower.
pub fn potted_eyeblossom_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let is_open = match state.block().name() {
        "minecraft:potted_open_eyeblossom" => true,
        "minecraft:potted_closed_eyeblossom" => false,
        _ => return,
    };
    if !server.dimension_spec().has_skylight {
        return;
    }
    if eyeblossom_open_at(server.world().level_dat.time_of_day) == is_open {
        return;
    }
    let (twin, sound) = if is_open {
        ("minecraft:potted_closed_eyeblossom", "minecraft:block.eyeblossom.close_long")
    } else {
        ("minecraft:potted_open_eyeblossom", "minecraft:block.eyeblossom.open_long")
    };
    server.set_block(pos, named_default(twin), 3);
    eyeblossom_transform_particle_draws(server);
    server.broadcast_sound_at(pos, sound, 1.0, 1.0);
}

/// `EyeblossomBlock.Type.spawnTransformParticle` (`EyeblossomBlock`): `lifetime = 0.5 + nextDouble`, then the
/// velocity as three `nextDouble`s. The trail packet has no sink in [`LevelAccess`]; the four draws keep the level RNG in
/// step with vanilla, and the scheduled delays after them depend on it.
fn eyeblossom_transform_particle_draws(server: &mut impl LevelAccess) {
    let rng = &mut server.world_ticks_mut().random;
    for _ in 0..4 {
        let _ = rng.next_double();
    }
}

/// `EyeblossomBlock.Type.fromBoolean` (`EyeblossomBlock`) over the
/// two flower blocks: a plain `open_eyeblossom` is `OPEN`, a
/// `closed_eyeblossom` is `CLOSED`.
fn eyeblossom_is_open(name: &str) -> Option<bool> {
    match name {
        "minecraft:open_eyeblossom" => Some(true),
        "minecraft:closed_eyeblossom" => Some(false),
        _ => None,
    }
}

/// `EyeblossomBlock.tryChangingState` (`EyeblossomBlock`) for the
/// flower blocks themselves (the potted pair is
/// [`potted_eyeblossom_random_tick`]'s job):
///
/// - `EYEBLOSSOM_OPEN` disagrees with the flower → swap to the twin (flag 3),
///   `BLOCK_CHANGE`, the transform particle (no sink) and a schedule of every
///   *same* flower in the 7×5×7 box around it at
///   `random.nextIntBetweenInclusive(dist*5, dist*10)`;
/// - the caller plays the short sound from `tick` and the long one from
///   `randomTick`.
///
/// Returns whether the state changed.
pub fn eyeblossom_try_change_state(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
) -> bool {
    let Some(is_open) = eyeblossom_is_open(state.block().name()) else { return false };
    // `level.environmentAttributes().getValue(EYEBLOSSOM_OPEN, pos).toBoolean(type.open)`
    // — an attribute-less dimension (nether/end name their own timelines)
    // keeps the flower's own type.
    if !server.dimension_spec().has_skylight {
        return false;
    }
    let should_be_open = eyeblossom_open_at(server.world().level_dat.time_of_day);
    if should_be_open == is_open {
        return false;
    }
    let twin = if is_open { "minecraft:closed_eyeblossom" } else { "minecraft:open_eyeblossom" };
    server.set_block(pos, named_default(twin), 3);
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        crate::game_event::GameEventCtx::of_state(Some(state)),
    );
    eyeblossom_transform_particle_draws(server);
    // `BlockPos.betweenClosed`-style box scan with `nearbyState == state` (the
    // *old* flower), then `scheduleTick(nearby, state.getBlock(), delay)`
    // (`EyeblossomBlock`). The 26.3 box scan is `findBlocksIn`,
    // i.e. `BlockScanUtils.findBlocksIn` (`BlockScanUtils`): chunk
    // x, then chunk z, then section y, then y, z, x inside the section. The
    // RNG delays are drawn in that order, so the matches are sorted by it.
    let mut matches: Vec<BlockPos> = Vec::new();
    for x in -3..=3 {
        for y in -2..=2 {
            for z in -3..=3 {
                let nearby = BlockPos::new(pos.x + x, pos.y + y, pos.z + z);
                if server.get_block(nearby) == state {
                    matches.push(nearby);
                }
            }
        }
    }
    matches.sort_by_key(|p| (p.x >> 4, p.z >> 4, p.y >> 4, p.y, p.z, p.x));
    let mut scheduled = Vec::with_capacity(matches.len());
    for nearby in matches {
        let (dx, dy, dz) = (nearby.x - pos.x, nearby.y - pos.y, nearby.z - pos.z);
        let dist = ((dx * dx + dy * dy + dz * dz) as f64).sqrt();
        let lo = (dist * 5.0) as i32;
        let hi = (dist * 10.0) as i32;
        // `RandomSource.nextIntBetweenInclusive(min, max)` = `nextInt(max - min + 1) + min` (`EyeblossomBlock`).
        let delay = lo + server.world_ticks_mut().random.next_int_bound(hi - lo + 1);
        scheduled.push((nearby, delay));
    }
    for (nearby, delay) in scheduled {
        server.schedule_block_tick(nearby, state.block(), delay, 0);
    }
    true
}

/// `EyeblossomBlock.randomTick`: a changed flower plays its
/// *transform* target's long switch sound.
pub fn eyeblossom_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if eyeblossom_try_change_state(server, pos, state) {
        let sound = match state.block().name() {
            "minecraft:open_eyeblossom" => "minecraft:block.eyeblossom.close_long",
            _ => "minecraft:block.eyeblossom.open_long",
        };
        server.broadcast_sound_at(pos, sound, 1.0, 1.0);
    }
}

/// `EyeblossomBlock.tick`: the short switch sound.
pub fn eyeblossom_scheduled_tick(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
) {
    if eyeblossom_try_change_state(server, pos, state) {
        let sound = match state.block().name() {
            "minecraft:open_eyeblossom" => "minecraft:block.eyeblossom.close",
            _ => "minecraft:block.eyeblossom.open",
        };
        server.broadcast_sound_at(pos, sound, 1.0, 1.0);
    }
}

/// `ButtonBlock.ticksToStayPressed` (`Blocks` = 20 for
/// the stone and polished-blackstone buttons; wooden, cherry, nether and
/// bamboo buttons use 30, `Blocks`).
pub fn button_ticks_to_stay_pressed(name: &str) -> i32 {
    match name {
        "minecraft:stone_button" | "minecraft:polished_blackstone_button" => 20,
        _ => 30,
    }
}

/// `ButtonBlock.playSound` (`ButtonBlock`) with the
/// `BlockSetType` click sounds: the stone set (stone, polished blackstone),
/// cherry, nether wood (crimson, warped) and bamboo have their own click,
/// every other button uses the wooden click.
pub fn button_click_sound(name: &str, pressed: bool) -> &'static str {
    let (on, off) = match name {
        "minecraft:stone_button" | "minecraft:polished_blackstone_button" => {
            ("minecraft:block.stone_button.click_on", "minecraft:block.stone_button.click_off")
        }
        "minecraft:cherry_button" => {
            ("minecraft:block.cherry_wood_button.click_on", "minecraft:block.cherry_wood_button.click_off")
        }
        "minecraft:crimson_button" | "minecraft:warped_button" => {
            ("minecraft:block.nether_wood_button.click_on", "minecraft:block.nether_wood_button.click_off")
        }
        "minecraft:bamboo_button" => {
            ("minecraft:block.bamboo_wood_button.click_on", "minecraft:block.bamboo_wood_button.click_off")
        }
        _ => ("minecraft:block.wooden_button.click_on", "minecraft:block.wooden_button.click_off"),
    };
    if pressed { on } else { off }
}

/// `ButtonBlock.updateNeighbours` (`ButtonBlock`): the `POWERED`
/// write, then the button cell and the cell in front of it, both notified.
fn set_button_powered(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, powered: bool) {
    let block = state.block();
    let value = if powered { "true" } else { "false" };
    server.set_block(pos, set(state, "powered", value), 3);
    let front = dir::opposite(super::attach::connected_dir(state));
    crate::behavior::update_neighbors_at(server, pos, block);
    crate::behavior::update_neighbors_at(server, offset(pos, front), block);
}

/// `ButtonBlock.press` (`ButtonBlock`) on the block state: powered,
/// neighbours, and the release tick. The click sound and `BLOCK_ACTIVATE`
/// are emitted by the caller, which knows the clicking player.
pub fn button_press(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    set_button_powered(server, pos, state, true);
    let ticks = button_ticks_to_stay_pressed(state.block().name());
    server.schedule_block_tick(pos, state.block(), ticks, 0);
}

/// `BlockSetType.canButtonBeActivatedByArrows` (`BlockSetType`): every wooden set
/// (the default constructor sets it true), but not the iron, gold, copper, stone and
/// polished blackstone sets. The 26.3 button blocks that are not arrow-activated are the two
/// stone-set buttons.
pub fn button_arrow_activated(name: &str) -> bool {
    name.ends_with("_button") && !matches!(name, "minecraft:stone_button" | "minecraft:polished_blackstone_button")
}

/// `ButtonBlock.checkPressed` (`ButtonBlock`): the first arrow whose box meets the
/// button's outline bounds (`state.getShape(level, pos).bounds().move(pos)`) presses it. A press
/// or release writes the powered state and both neighbours, plays the click (the player is null
/// on this path, so every press and release is the null-player sound), and posts
/// `BLOCK_ACTIVATE`/`BLOCK_DEACTIVATE` sourced from the arrow. A pressed button reschedules its
/// release tick.
fn button_check_pressed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let name = state.block().name();
    let first_arrow = if button_arrow_activated(name) {
        let bounds = outline_bounds(state);
        server.arrow_in_box(bounds.moved(pos.x as f64, pos.y as f64, pos.z as f64))
    } else {
        None
    };
    let should_be_pressed = first_arrow.is_some();
    let was_pressed = prop(state, "powered") == Some("true");
    if should_be_pressed != was_pressed {
        set_button_powered(server, pos, state, should_be_pressed);
        server.broadcast_sound_at(pos, button_click_sound(name, should_be_pressed), 1.0, 1.0);
        let event = if should_be_pressed {
            crate::game_event::GameEvent::BLOCK_ACTIVATE
        } else {
            crate::game_event::GameEvent::BLOCK_DEACTIVATE
        };
        server.game_event_at(event, pos, crate::game_event::GameEventCtx::of_source(first_arrow));
    }
    if should_be_pressed {
        let ticks = button_ticks_to_stay_pressed(name);
        server.schedule_block_tick(pos, state.block(), ticks, 0);
    }
}

/// The outline shape's bounds (`VoxelShape.bounds()`) of a button, block-local.
fn outline_bounds(state: BlockState) -> mc_data::math::Aabb {
    let boxes = state.outline_shape();
    let mut out = mc_data::math::Aabb::new(f64::MAX, f64::MAX, f64::MAX, f64::MIN, f64::MIN, f64::MIN);
    for b in boxes {
        out = mc_data::math::Aabb::new(
            out.min_x.min(b.min_x),
            out.min_y.min(b.min_y),
            out.min_z.min(b.min_z),
            out.max_x.max(b.max_x),
            out.max_y.max(b.max_y),
            out.max_z.max(b.max_z),
        );
    }
    out
}

/// `ButtonBlock.tick` (`ButtonBlock`): a powered button runs `checkPressed`.
pub fn button_scheduled_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if prop(state, "powered") != Some("true") {
        return;
    }
    button_check_pressed(server, pos, state);
}

/// `ButtonBlock.entityInside` (`ButtonBlock`): an arrow-activated, unpowered
/// button that an entity overlaps runs `checkPressed`.
pub fn button_entity_inside(server: &mut impl LevelAccess, pos: BlockPos) {
    let state = server.get_block(pos);
    if !button_arrow_activated(state.block().name()) || prop(state, "powered") == Some("true") {
        return;
    }
    button_check_pressed(server, pos, state);
}

// ---------------------------------------------------------------------------
// `BasePressurePlateBlock` family (`BasePressurePlateBlock`,
// `PressurePlateBlock`, `WeightedPressurePlateBlock`)
// ---------------------------------------------------------------------------

/// `WeightedPressurePlateBlock`'s `maxWeight` constructor argument: 15 for the light (gold) plate
/// (`Blocks`), 150 for the heavy (iron) one (`Blocks`).
fn weighted_plate_max_weight(name: &str) -> Option<usize> {
    match name {
        "minecraft:light_weighted_pressure_plate" => Some(15),
        "minecraft:heavy_weighted_pressure_plate" => Some(150),
        _ => None,
    }
}

/// `WeightedPressurePlateBlock.getSignalStrength` (`WeightedPressurePlateBlock`):
/// `int count = Math.min(getEntityCount(...), this.maxWeight); if (count > 0) { float percent =
/// (float)Math.min(this.maxWeight, count) / this.maxWeight; return Mth.ceil(percent * 15.0F); } else
/// return 0;`. The ceiling runs on the f32 product (`Mth.ceil(float)`, `Mth`), so the light
/// plate steps once per entity and the heavy one once per ten.
pub fn weighted_plate_power(count: usize, max_weight: usize) -> i32 {
    let count = count.min(max_weight);
    if count == 0 {
        return 0;
    }
    let percent = count as f32 / max_weight as f32;
    (percent * 15.0f32).ceil() as i32
}

/// `PressurePlateBlock.Sensitivity.MOBS` (`PressurePlateBlock`): the stone and polished blackstone
/// plates count only living entities; the wooden plates count every entity.
fn pressure_plate_mobs_only(name: &str) -> bool {
    matches!(name, "minecraft:stone_pressure_plate" | "minecraft:polished_blackstone_pressure_plate")
}

/// `BasePressurePlateBlock`'s `TOUCH_AABB` (`Block.column(14, 0, 4)`): the
/// 14x0.25x14 pixel volume on top of the plate cell, moved to `pos`.
fn pressure_plate_touch_box(pos: BlockPos) -> mc_data::math::Aabb {
    mc_data::math::Aabb::new(
        pos.x as f64 + 1.0 / 16.0,
        pos.y as f64,
        pos.z as f64 + 1.0 / 16.0,
        pos.x as f64 + 15.0 / 16.0,
        pos.y as f64 + 0.25,
        pos.z as f64 + 15.0 / 16.0,
    )
}

/// `PressurePlateBlock.getSignalStrength` (`PressurePlateBlock`): 15 while
/// any qualifying entity is in `TOUCH_AABB`; the stone plates count only living entities (`MOBS`).
/// `WeightedPressurePlateBlock.getSignalStrength` (`WeightedPressurePlateBlock`):
/// `Mth.ceil(min(count, maxWeight) / maxWeight * 15)`, counting every entity in `TOUCH_AABB`.
pub fn pressure_plate_signal_strength(server: &impl LevelAccess, pos: BlockPos, name: &str) -> i32 {
    let area = pressure_plate_touch_box(pos);
    if let Some(max) = weighted_plate_max_weight(name) {
        return weighted_plate_power(server.plate_entities_in_box(area, false), max);
    }
    if server.plate_entities_in_box(area, pressure_plate_mobs_only(name)) > 0 { 15 } else { 0 }
}

/// `PressurePlateBlock.setSignalForState` (`PressurePlateBlock`) and
/// `WeightedPressurePlateBlock.setSignalForState` (`WeightedPressurePlateBlock`):
/// the wooden and stone plates store `POWERED`, the weighted plates store the strength in `POWER`.
fn pressure_plate_with_signal(state: BlockState, name: &str, strength: i32) -> BlockState {
    if weighted_plate_max_weight(name).is_some() {
        set(state, "power", &strength.to_string())
    } else {
        set(state, "powered", if strength > 0 { "true" } else { "false" })
    }
}

/// `BasePressurePlateBlock.getPressedTickDelay`: 20 ticks for the wooden and stone plates, 10 for the weighted ones.
fn pressure_plate_delay(name: &str) -> i32 {
    if weighted_plate_max_weight(name).is_some() { 10 } else { 20 }
}

/// The plate's click sounds (`BasePressurePlateBlock.getSoundClickOn/Off`) by its `BlockSetType`: the weighted
/// plates are metal; the stone and polished blackstone sets use the stone click; cherry, nether wood (crimson,
/// warped) and bamboo have their own click; every other plate is wooden.
pub fn pressure_plate_click_sound(name: &str, pressed: bool) -> &'static str {
    let (on, off) = if weighted_plate_max_weight(name).is_some() {
        ("minecraft:block.metal_pressure_plate.click_on", "minecraft:block.metal_pressure_plate.click_off")
    } else {
        match name {
            "minecraft:stone_pressure_plate" | "minecraft:polished_blackstone_pressure_plate" => {
                ("minecraft:block.stone_pressure_plate.click_on", "minecraft:block.stone_pressure_plate.click_off")
            }
            "minecraft:cherry_pressure_plate" => {
                ("minecraft:block.cherry_wood_pressure_plate.click_on", "minecraft:block.cherry_wood_pressure_plate.click_off")
            }
            "minecraft:crimson_pressure_plate" | "minecraft:warped_pressure_plate" => {
                ("minecraft:block.nether_wood_pressure_plate.click_on", "minecraft:block.nether_wood_pressure_plate.click_off")
            }
            "minecraft:bamboo_pressure_plate" => {
                ("minecraft:block.bamboo_wood_pressure_plate.click_on", "minecraft:block.bamboo_wood_pressure_plate.click_off")
            }
            _ => ("minecraft:block.wooden_pressure_plate.click_on", "minecraft:block.wooden_pressure_plate.click_off"),
        }
    };
    if pressed { on } else { off }
}

/// `BasePressurePlateBlock.checkPressed` (`BasePressurePlateBlock`): recompute the signal
/// from the entities in the touch box. A change writes the new state (flag 2) and updates the plate cell and
/// the cell below it. A press plays the on click and posts `BLOCK_ACTIVATE`, a release the off click and
/// `BLOCK_DEACTIVATE`, both sourced from `source` (null on the scheduled path). A powered plate reschedules
/// its re-check.
fn pressure_plate_check_pressed(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    source: Option<crate::update::EntityId>,
) {
    let block = state.block();
    let name = block.name();
    let current = crate::blocks::redstone::own_signal(state);
    let strength = pressure_plate_signal_strength(&*server, pos, name);
    let was_on = current > 0;
    let is_on = strength > 0;
    if current != strength {
        let next = pressure_plate_with_signal(state, name, strength);
        server.set_block(pos, next, 2);
        crate::behavior::update_neighbors_at(server, pos, block);
        crate::behavior::update_neighbors_at(server, BlockPos::new(pos.x, pos.y - 1, pos.z), block);
    }
    // The release runs on a scheduled tick with no entity: the player whose step pressed the plate (kept at the press)
    // carries its click and its game event through `Level::acting`, as the press does.
    if !is_on && was_on {
        let presser = server.take_plate_actor(pos);
        let prev = server.set_acting(presser);
        server.broadcast_sound_at(pos, pressure_plate_click_sound(name, false), 1.0, 1.0);
        server.game_event_at(crate::game_event::GameEvent::BLOCK_DEACTIVATE, pos, crate::game_event::GameEventCtx::of_source(source));
        server.set_acting(prev);
    } else if is_on && !was_on {
        server.keep_plate_actor(pos);
        server.broadcast_sound_at(pos, pressure_plate_click_sound(name, true), 1.0, 1.0);
        server.game_event_at(crate::game_event::GameEvent::BLOCK_ACTIVATE, pos, crate::game_event::GameEventCtx::of_source(source));
    }
    if is_on {
        server.schedule_block_tick(pos, block, pressure_plate_delay(name), 0);
    }
}

/// `BasePressurePlateBlock.entityInside` (`BasePressurePlateBlock`): an unpowered plate
/// that an entity overlaps runs `checkPressed` with that entity as the game-event source. Players call this
/// too, from their block scan in `health.rs`.
pub fn pressure_plate_entity_inside(server: &mut impl LevelAccess, pos: BlockPos, source: Option<crate::update::EntityId>) {
    let state = server.get_block(pos);
    if !is_pressure_plate(state.block()) || crate::blocks::redstone::own_signal(state) != 0 {
        return;
    }
    pressure_plate_check_pressed(server, pos, state, source);
}

/// `BasePressurePlateBlock.tick` (`BasePressurePlateBlock`): a powered
/// entities on each scheduled tick, so it releases once the touch box is empty.
pub fn pressure_plate_scheduled_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if crate::blocks::redstone::own_signal(state) > 0 {
        pressure_plate_check_pressed(server, pos, state, None);
    }
}

/// Every pressure plate block name ends in `pressure_plate` (the `#pressure_plates` tag), so the entity scan matches by name.
pub fn is_pressure_plate_name(name: &str) -> bool {
    name.ends_with("pressure_plate")
}

// ---------------------------------------------------------------------------
// `BaseCoralPlantTypeBlock` (+ `BaseCoralPlantBlock`/`BaseCoralFanBlock`)
// (BaseCoralPlantTypeBlock)
// ---------------------------------------------------------------------------

/// The dead floor corals — `BaseCoralPlantBlock` (the 5 `dead_*_coral`
/// plants) and `BaseCoralFanBlock` (the 5 `dead_*_coral_fan` fans). Both
/// are bare `BaseCoralPlantTypeBlock` instances (only `getShape` differs —
/// data-side). The live `CoralPlantBlock`/`CoralFanBlock` die-tick arms
/// are keyed by [`is_live_coral_plant_type`].
pub fn is_dead_coral(name: &str) -> bool {
    matches!(
        name,
        "minecraft:dead_tube_coral"
            | "minecraft:dead_brain_coral"
            | "minecraft:dead_bubble_coral"
            | "minecraft:dead_fire_coral"
            | "minecraft:dead_horn_coral"
            | "minecraft:dead_tube_coral_fan"
            | "minecraft:dead_brain_coral_fan"
            | "minecraft:dead_bubble_coral_fan"
            | "minecraft:dead_fire_coral_fan"
            | "minecraft:dead_horn_coral_fan"
    )
}

/// `BaseCoralPlantTypeBlock.canSurvive`
/// (`BaseCoralPlantTypeBlock`):
/// `level.getBlockState(below).isFaceSturdy(level, below, Direction.UP)`.
pub fn coral_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP)
}

/// `BaseCoralPlantTypeBlock.updateShape`
/// (`BaseCoralPlantTypeBlock`): a waterlogged plant schedules
/// the `Fluids.WATER` retick (`Fluids.WATER.getTickDelay(level)` — water
/// 5, `FlowingFluid.getTickDelay`, fluid.rs:154-166) on every shape
/// update; a DOWN neighbour change that breaks `canSurvive` pops the plant
/// to air (`Blocks.AIR.defaultBlockState()`); anything else is the
/// identity `Block.updateShape` default.
pub fn coral_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    if dir_to_neighbor == dir::DOWN && !coral_survives(server, pos) {
        return BlockState::AIR;
    }
    state
}

/// `CactusBlock.canSurvive` (`CactusBlock`): no solid neighbour
/// and no lava beside it, a cactus or `supports_cactus` below, and no
/// liquid above.
pub fn cactus_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    for d in [dir::NORTH, dir::SOUTH, dir::WEST, dir::EAST] {
        let (dx, dy, dz) = dir::step(d);
        let side = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        // `neighbor.isSolid()` (`legacySolid`) || `getFluidState(side)
        // .is(FluidTags.LAVA)`.
        if at(server, side).physics().solid || super::is_lava_fluid(server, side) {
            return false;
        }
    }
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    if below.block().name() != "minecraft:cactus" && !below.block().is_in_tag("minecraft:supports_cactus") {
        return false;
    }
    // `!level.getBlockState(pos.above()).liquid()`.
    !at(server, BlockPos::new(pos.x, pos.y + 1, pos.z)).physics().liquid
}

/// `CactusFlowerBlock.mayPlaceOn` (`CactusFlowerBlock`) over
/// `VegetationBlock.canSurvive` (`VegetationBlock`): the cell
/// below is `#support_override_cactus_flower` or carries CENTER support
/// (`Block.canSupportCenter`) — the cactus top is a 14/16 column, so the
/// FULL sturdy bit alone would reject it.
pub fn cactus_flower_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    let b = at(server, below);
    b.block().is_in_tag("minecraft:support_override_cactus_flower")
        || super::sturdy_center(server, below, dir::UP)
}

/// `CactusBlock.randomTick` (`CactusBlock`), with the cell above
/// empty: the `ATTEMPT_GROW_CACTUS_FLOWER_AGE` (8) flower attempt at
/// `0.25`/`0.1` (`random.nextDouble() <= chance`, height ≥ 3), the
/// `MAX_AGE` (15) new-column growth under `MAX_CACTUS_GROWTH_HEIGHT` (3),
/// then the one-age increment (flag 260). A `MAX_AGE` cactus on a
/// `MAX_CACTUS_GROWTH_HEIGHT` column returns at the height walk.
pub fn cactus_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if !at(server, above).is_air() {
        return;
    }
    let mut height = 1;
    let age = state.property("age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    while at(server, BlockPos::new(pos.x, pos.y - height, pos.z)).block().name() == "minecraft:cactus" {
        height += 1;
        if height == 3 && age == 15 {
            return;
        }
    }
    if age == 8 && cactus_survives(server, above) {
        let chance = if height >= 3 { 0.25 } else { 0.1 };
        if level_next_f64(server) <= chance {
            if let Some(b) = Block::from_name("minecraft:cactus_flower") {
                // `level.setBlockAndUpdate` = flag 3.
                server.set_block(above, b.default_state(), 3);
            }
        }
    } else if age == 15 && height < 3 {
        if let Some(b) = Block::from_name("minecraft:cactus") {
            server.set_block(above, b.default_state(), 3);
        }
        // `level.setBlock(pos, state.setValue(AGE, 0), 260)`. The vanilla
        // `level.neighborChanged(...)` tail is a no-op: it reaches
        // `BlockBehaviour.neighborChanged`'s empty default
        // (`CactusBlock` does not override it).
        server.set_block(pos, set(state, "age", "0"), 260);
    }
    if age < 15 {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 260);
    }
}

/// `CakeBlock.canSurvive` (`CakeBlock`): `pos.below().isSolid()`.
pub fn cake_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    at(server, BlockPos::new(pos.x, pos.y - 1, pos.z)).physics().solid
}

// ---------------------------------------------------------------------------

/// `CarpetBlock` family (`CarpetBlock`): the 16 `WoolCarpetBlock`s
/// (`#wool_carpets`) and `Blocks.MOSS_CARPET` (`CarpetBlock::new`,
/// `Blocks`). Pale moss is `MossyCarpetBlock`, its own class.
pub fn is_carpet(block: Block) -> bool {
    mc_data::tags::block_contains("minecraft:wool_carpets", block.0) || block.name() == "minecraft:moss_carpet"
}

/// `BasePressurePlateBlock` family (`#pressure_plates`): the 14
/// `PressurePlateBlock`s and the 2 `WeightedPressurePlateBlock`s.
pub fn is_pressure_plate(block: Block) -> bool {
    static PRESSURE_PLATES: LazyLock<BlockTagSet> = LazyLock::new(|| BlockTagSet::new("minecraft:pressure_plates"));
    PRESSURE_PLATES.contains(block)
}

/// `CarpetBlock.canSurvive` (`CarpetBlock`): `!isEmptyBlock(pos.below())`.
pub fn carpet_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    !at(server, BlockPos::new(pos.x, pos.y - 1, pos.z)).is_air()
}

/// `MossyCarpetBlock.canSurvive` (`MossyCarpetBlock`): a base
/// carpet (`bottom=true` = `BASE`) needs any non-air block below; a
/// wall-side one needs the same carpet with `BASE` under it.
pub fn mossy_carpet_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    if prop(state, "bottom") == Some("false") {
        below.block() == state.block() && prop(below, "bottom") == Some("true")
    } else {
        !below.is_air()
    }
}

/// `BasePressurePlateBlock.canSurvive` (`BasePressurePlateBlock`):
/// `canSupportRigidBlock(below) || canSupportCenter(below, UP)` (`Block`).
pub fn pressure_plate_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    super::sturdy_rigid(server, below, dir::UP) || super::sturdy_center(server, below, dir::UP)
}

/// `HugeMushroomBlock` family (`Blocks`: brown and red mushroom blocks,
/// the mushroom stem). Six boolean faces, all `true` by default.
pub fn is_huge_mushroom(block: Block) -> bool {
    matches!(block.name(), "minecraft:brown_mushroom_block" | "minecraft:red_mushroom_block" | "minecraft:mushroom_stem")
}

/// `HugeMushroomBlock.getStateForPlacement` (`HugeMushroomBlock`):
/// each face is closed (`false`) when the neighbour in that direction is the
/// same block type.
pub fn huge_mushroom_place(server: &impl LevelAccess, me: BlockState, pos: BlockPos) -> BlockState {
    let mut state = me;
    for d in dir::ALL {
        let same = at(server, offset(pos, d)).block() == me.block();
        state = set(state, dir::name(d), if same { "false" } else { "true" });
    }
    state
}

/// `HugeMushroomBlock.updateShape` (`HugeMushroomBlock`): a
/// neighbour of the same block type closes the face toward it; anything else
/// leaves the state alone (`super.updateShape` is the identity).
pub fn huge_mushroom_shape(state: BlockState, dir_to_neighbor: u8, neighbor: BlockState) -> BlockState {
    if neighbor.block() == state.block() {
        set(state, dir::name(dir_to_neighbor), "false")
    } else {
        state
    }
}

/// `InfestedBlock` family (`InfestedBlock`): the six infested stone
/// blocks, and `InfestedRotatedPillarBlock` (infested deepslate,
/// `InfestedRotatedPillarBlock`), which extends `InfestedBlock`.
pub fn is_infested(block: Block) -> bool {
    matches!(
        block.name(),
        "minecraft:infested_stone"
            | "minecraft:infested_cobblestone"
            | "minecraft:infested_stone_bricks"
            | "minecraft:infested_mossy_stone_bricks"
            | "minecraft:infested_cracked_stone_bricks"
            | "minecraft:infested_chiseled_stone_bricks"
            | "minecraft:infested_deepslate"
    )
}

// `BigDripleafBlock`/`BigDripleafStemBlock`
// ({BigDripleafBlock,BigDripleafStemBlock})
// ---------------------------------------------------------------------------

/// `BigDripleafBlock.canSurvive` (`BigDripleafBlock`): the
/// cell below is a leaf, a stem, or `#supports_big_dripleaf`.
pub fn big_dripleaf_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let name = below.block().name();
    name == "minecraft:big_dripleaf"
        || name == "minecraft:big_dripleaf_stem"
        || below.block().is_in_tag("minecraft:supports_big_dripleaf")
}

/// `BigDripleafStemBlock.canSurvive` (`BigDripleafStemBlock`):
/// stem support (or `#supports_big_dripleaf`) below AND a stem or the leaf
/// above.
pub fn big_dripleaf_stem_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
    let b = below.block();
    let an = above.block().name();
    (b.name() == "minecraft:big_dripleaf_stem" || b.is_in_tag("minecraft:supports_big_dripleaf"))
        && (an == "minecraft:big_dripleaf_stem" || an == "minecraft:big_dripleaf")
}

/// `BigDripleafBlock.DELAY_UNTIL_NEXT_TILT_STATE`
/// (`BigDripleafBlock`): UNSTABLE/PARTIAL → 10, FULL → 100,
/// NONE → `NO_TICK` (-1).
fn tilt_delay(tilt: &str) -> Option<i32> {
    match tilt {
        "unstable" | "partial" => Some(10),
        "full" => Some(100),
        _ => None,
    }
}

/// `BigDripleafBlock.playTiltSound` (`BigDripleafBlock`):
/// `SoundSource.BLOCKS` at 1.0 volume, pitch `Mth.randomBetween(0.8F, 1.2F)`.
fn play_tilt_sound(server: &mut impl LevelAccess, pos: BlockPos, sound: &'static str) {
    let pitch = 0.8 + level_next_f32(server) * 0.4;
    server.broadcast_sound_at(pos, sound, 1.0, pitch);
}

/// `BigDripleafBlock.setTilt` (`BigDripleafBlock`):
/// `setBlock(pos, TILT, 2)` plus the `gameEvent(BLOCK_CHANGE)` vibration
/// (`Context.of(null)` — no source entity).
fn set_tilt(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, tilt: &str) {
    let _ = server.set_block(pos, set(state, "tilt", tilt), 2);
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_CHANGE,
        pos,
        crate::game_event::GameEventCtx::default(),
    );
}

/// `BigDripleafBlock.setTiltAndScheduleTick` (`BigDripleafBlock`)
/// — set the tilt, play the optional sound, and queue the next state's tick.
pub fn big_dripleaf_set_tilt_and_schedule_tick(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    tilt: &str,
    sound: Option<&'static str>,
) {
    set_tilt(server, pos, state, tilt);
    if let Some(s) = sound {
        play_tilt_sound(server, pos, s);
    }
    if let Some(delay) = tilt_delay(tilt)
        && let Some(b) = Block::from_name("minecraft:big_dripleaf")
    {
        server.schedule_block_tick(pos, b, delay, 0);
    }
}

/// `BigDripleafBlock.resetTilt` (`BigDripleafBlock`): NONE
/// first, then `TILT_UP` whenever the previous tilt was not NONE (the
/// `state` argument is the pre-update state).
pub fn big_dripleaf_reset_tilt(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    set_tilt(server, pos, state, "none");
    if state.property("tilt") != Some("none") {
        play_tilt_sound(server, pos, "minecraft:block.big_dripleaf.tilt_up");
    }
}

/// `BigDripleafBlock.tick` (`BigDripleafBlock`) — the TILT
/// state machine driver: signal → reset, else UNSTABLE → PARTIAL → FULL →
/// reset (sounds on PARTIAL/FULL and the reset).
pub fn big_dripleaf_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if has_neighbor_signal(server, pos) {
        big_dripleaf_reset_tilt(server, pos, state);
        return;
    }
    match state.property("tilt") {
        Some("unstable") => big_dripleaf_set_tilt_and_schedule_tick(
            server,
            pos,
            state,
            "partial",
            Some("minecraft:block.big_dripleaf.tilt_down"),
        ),
        Some("partial") => big_dripleaf_set_tilt_and_schedule_tick(
            server,
            pos,
            state,
            "full",
            Some("minecraft:block.big_dripleaf.tilt_down"),
        ),
        Some("full") => big_dripleaf_reset_tilt(server, pos, state),
        _ => {}
    }
}

/// `BigDripleafBlock.entityInside` (`BigDripleafBlock`) — a
/// grounded entity standing on the leaf starts the machine at UNSTABLE
/// (`canEntityTilt`, : `onGround() && y > pos.y + 0.6875F`).
pub fn big_dripleaf_entity_tilt(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    feet_y: f64,
    on_ground: bool,
) {
    let state = at(server, pos);
    if state.block().name() != "minecraft:big_dripleaf" || state.property("tilt") != Some("none") {
        return;
    }
    if !(on_ground && feet_y > pos.y as f64 + 0.6875) || has_neighbor_signal(server, pos) {
        return;
    }
    big_dripleaf_set_tilt_and_schedule_tick(server, pos, state, "unstable", None);
}

/// `BigDripleafBlock.onProjectileHit` (`BigDripleafBlock`) —
/// any projectile slams the leaf straight to FULL.
pub fn big_dripleaf_projectile_tilt(server: &mut impl LevelAccess, pos: BlockPos) {
    let state = at(server, pos);
    if state.block().name() != "minecraft:big_dripleaf" {
        return;
    }
    big_dripleaf_set_tilt_and_schedule_tick(
        server,
        pos,
        state,
        "full",
        Some("minecraft:block.big_dripleaf.tilt_down"),
    );
}

/// `BigDripleafBlock.updateShape` (`BigDripleafBlock`): the
/// DOWN support pop, the waterlogged fluid retick, and the UP
/// leaf → stem conversion (`BIG_DRIPLEAF_STEM.withPropertiesOf(state)`).
pub fn big_dripleaf_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if dir_to_neighbor == dir::DOWN && !big_dripleaf_survives(server, pos) {
        return BlockState::AIR;
    }
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    if dir_to_neighbor == dir::UP && neighbor_state.block().name() == "minecraft:big_dripleaf" {
        // `withPropertiesOf` copies the shared FACING/WATERLOGGED; the
        // leaf's TILT is dropped (the stem state has no tilt).
        let mut stem = match Block::from_name("minecraft:big_dripleaf_stem") {
            Some(b) => b.default_state(),
            None => return state,
        };
        if let Some(v) = prop(state, "facing") {
            stem = set(stem, "facing", v);
        }
        if let Some(v) = prop(state, "waterlogged") {
            stem = set(stem, "waterlogged", v);
        }
        return stem;
    }
    state
}

/// `BigDripleafStemBlock.updateShape` (`BigDripleafStemBlock`):
/// a delay-1 support tick on DOWN/UP changes (the scheduled `tick`
/// destroys with drops) + the waterlogged fluid retick.
pub fn big_dripleaf_stem_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    if (dir_to_neighbor == dir::DOWN || dir_to_neighbor == dir::UP) && !big_dripleaf_stem_survives(server, pos) {
        super::schedule_tick(server, pos, state.block(), 1);
    }
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    state
}

/// `BigDripleafBlock.neighborChanged` (`BigDripleafBlock`):
/// a neighbour signal (`blocks::redstone::has_neighbor_signal`) resets the tilt.
pub fn big_dripleaf_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if has_neighbor_signal(server, pos) {
        big_dripleaf_reset_tilt(server, pos, state);
    }
}

/// `BigDripleafStemBlock.tick` (`BigDripleafStemBlock`) —
/// `destroyBlock(pos, true)` once the support chain broke.
pub fn big_dripleaf_stem_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    if !big_dripleaf_stem_survives(server, pos) {
        server.destroy_block(pos, true, None);
    }
}

// ---------------------------------------------------------------------------
// `AbstractCandleBlock`/`CandleBlock`/`CandleCakeBlock`
// ({AbstractCandleBlock,CandleBlock,CandleCakeBlock})
// ---------------------------------------------------------------------------

/// `AbstractCandleBlock.isLit`'s family test (`AbstractCandleBlock`):
/// the `#candles` / `#candle_cakes` tags.
pub fn is_candle_block(block: Block) -> bool {
    static CANDLES: LazyLock<BlockTagSet> = LazyLock::new(|| BlockTagSet::new("minecraft:candles"));
    CANDLES.contains(block)
}

/// See [`is_candle_block`] — `#candle_cakes` (the 17 `*_candle_cake`s).
pub fn is_candle_cake(block: Block) -> bool {
    mc_data::tags::block_contains("minecraft:candle_cakes", block.0)
}

/// `AbstractCandleBlock.canBeLit` (`AbstractCandleBlock`:
/// `!LIT`) with the `CandleBlock.canBeLit` override
/// (`CandleBlock`): `!WATERLOGGED && !LIT`. The candle cakes
/// carry no `waterlogged` property (the `None != Some("true")` clause).
pub fn candle_can_be_lit(state: BlockState) -> bool {
    prop(state, "lit") == Some("false") && prop(state, "waterlogged") != Some("true")
}

/// `AbstractCandleBlock.setLit` (`AbstractCandleBlock`):
/// `level.setBlock(pos, state.setValue(LIT, lit), 11)` (UPDATE_ALL_IMMEDIATE).
pub fn candle_set_lit(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, lit: bool) {
    server.set_block(pos, set(state, "lit", if lit { "true" } else { "false" }), 11);
}

/// `AbstractCandleBlock.getParticleOffsets` (`AbstractCandleBlock`)
/// — `CandleBlock.PARTICLE_OFFSETS` (`CandleBlock`, ×1/16) per
/// `CANDLES` count, `CandleCakeBlock.PARTICLE_OFFSETS`
/// (`CandleCakeBlock`) for the cakes. Smoke-emitter cells relative
/// to the block origin (`AbstractCandleBlock.extinguish`).
pub fn candle_smoke_offsets(state: BlockState) -> &'static [(f64, f64, f64)] {
    const ONE: [(f64, f64, f64); 1] = [(0.5, 0.5, 0.5)];
    const TWO: [(f64, f64, f64); 2] = [(0.375, 0.4375, 0.5), (0.625, 0.5, 0.4375)];
    const THREE: [(f64, f64, f64); 3] = [
        (0.5, 0.3125, 0.625),
        (0.375, 0.4375, 0.5),
        (0.5625, 0.5, 0.4375),
    ];
    const FOUR: [(f64, f64, f64); 4] = [
        (0.4375, 0.3125, 0.5625),
        (0.625, 0.4375, 0.5625),
        (0.375, 0.4375, 0.375),
        (0.5625, 0.5, 0.375),
    ];
    const CAKE: [(f64, f64, f64); 1] = [(0.5, 1.0, 0.5)];
    if is_candle_cake(state.block()) {
        return &CAKE;
    }
    match prop(state, "candles").and_then(|c| c.parse::<u32>().ok()).unwrap_or(1) {
        2 => &TWO,
        3 => &THREE,
        4 => &FOUR,
        _ => &ONE,
    }
}

// ---------------------------------------------------------------------------
// `ChorusFlowerBlock` + `ChorusPlantBlock.getStateWithConnections`
// ({ChorusFlowerBlock,ChorusPlantBlock})
// ---------------------------------------------------------------------------

/// The stem `ChorusFlowerBlock.plant` is wired to (`Blocks`
/// `CHORUS_FLOWER` registration passes `CHORUS_PLANT`).
const CHORUS_PLANT: &str = "minecraft:chorus_plant";
/// The flower block itself (`this.defaultBlockState()` in
/// `placeGrownFlower`/`placeDeadFlower`).
const CHORUS_FLOWER: &str = "minecraft:chorus_flower";

fn chorus_is_plant_or_flower(state: BlockState) -> bool {
    matches!(state.block().name(), CHORUS_PLANT | CHORUS_FLOWER)
}

/// `ChorusPlantBlock.canSurvive` (`ChorusPlantBlock`): a horizontal chorus-plant neighbour lets this plant
/// stand when that neighbour's own below cell is a plant or `#supports_chorus_plant` (and this plant has no block both
/// above and below it); otherwise the cell below must be a plant or `#supports_chorus_plant`.
pub fn chorus_plant_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, offset(pos, dir::DOWN));
    let block_above_or_below = !at(server, offset(pos, dir::UP)).is_air() && !below.is_air();
    for d in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
        let neighbor = offset(pos, d);
        if at(server, neighbor).block().name() == CHORUS_PLANT {
            if block_above_or_below {
                return false;
            }
            let under = at(server, offset(neighbor, dir::DOWN));
            if under.block().name() == CHORUS_PLANT
                || mc_data::tags::block_contains("minecraft:supports_chorus_plant", under.block().0)
            {
                return true;
            }
        }
    }
    below.block().name() == CHORUS_PLANT
        || mc_data::tags::block_contains("minecraft:supports_chorus_plant", below.block().0)
}

/// `ChorusPlantBlock.updateShape` (`ChorusPlantBlock`): a plant that cannot survive schedules its delay-1 tick
/// (`ChorusPlantBlock.tick`, destroys it with drops) and keeps its state; otherwise the changed side connects
/// to a plant or flower neighbour (DOWN also to `#supports_chorus_plant`).
pub fn chorus_plant_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if !chorus_plant_survives(server, pos) {
        schedule_tick(server, pos, state.block(), 1);
        return state;
    }
    let connect = chorus_is_plant_or_flower(neighbor_state)
        || (dir_to_neighbor == dir::DOWN
            && mc_data::tags::block_contains("minecraft:supports_chorus_plant", neighbor_state.block().0));
    set(state, dir::name(dir_to_neighbor), if connect { "true" } else { "false" })
}

/// `ChorusPlantBlock.getStateWithConnections` (`ChorusPlantBlock`)
/// over the caller's `defaultState` (always `chorus_plant.defaultBlockState()`
/// in the flower paths — `ChorusFlowerBlock.randomTick`): the six
/// `PipeBlock` booleans; DOWN also accepts `#supports_chorus_plant`, the
/// other five connect to plant/flower only. Written with flag 2.
pub fn chorus_plant_with_connections(
    server: &impl LevelAccess,
    pos: BlockPos,
    default: BlockState,
) -> BlockState {
    let down = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let up = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
    let north = at(server, offset(pos, dir::NORTH));
    let south = at(server, offset(pos, dir::SOUTH));
    let west = at(server, offset(pos, dir::WEST));
    let east = at(server, offset(pos, dir::EAST));
    let b = |v: bool| if v { "true" } else { "false" };
    let mut st = default;
    st = set(
        st,
        "down",
        b(
            chorus_is_plant_or_flower(down)
                || mc_data::tags::block_contains("minecraft:supports_chorus_plant", down.block().0),
        ),
    );
    st = set(st, "up", b(chorus_is_plant_or_flower(up)));
    st = set(st, "north", b(chorus_is_plant_or_flower(north)));
    st = set(st, "east", b(chorus_is_plant_or_flower(east)));
    st = set(st, "south", b(chorus_is_plant_or_flower(south)));
    st = set(st, "west", b(chorus_is_plant_or_flower(west)));
    st
}

/// `ChorusFlowerBlock.canSurvive` (`ChorusFlowerBlock`):
/// below is the plant or `#supports_chorus_flower`, or the flower floats
/// with air below over exactly one horizontal plant neighbour (the side
/// attachment that lets a flower sit off a stem).
pub fn chorus_flower_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    // `belowState.is(this.plant)` — the stem only, never another flower.
    if below.block().name() == CHORUS_PLANT
        || mc_data::tags::block_contains("minecraft:supports_chorus_flower", below.block().0)
    {
        return true;
    }
    if !below.is_air() {
        return false;
    }
    let mut one_neighbour = false;
    for d in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
        let n = at(server, offset(pos, d));
        if n.block().name() == CHORUS_PLANT {
            if one_neighbour {
                return false;
            }
            one_neighbour = true;
        } else if !n.is_air() {
            return false;
        }
    }
    one_neighbour
}

/// `allNeighborsEmpty` (`ChorusFlowerBlock`) — every horizontal
/// neighbour of `pos` is air except `ignore`.
fn chorus_neighbors_empty(server: &impl LevelAccess, pos: BlockPos, ignore: Option<u8>) -> bool {
    for d in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
        if Some(d) != ignore && !at(server, offset(pos, d)).is_air() {
            return false;
        }
    }
    true
}

fn chorus_flower_state(age: i32) -> BlockState {
    let flower = Block::from_name(CHORUS_FLOWER).expect(CHORUS_FLOWER);
    set(flower.default_state(), "age", &age.to_string())
}

/// `ChorusFlowerBlock.placeGrownFlower` (`ChorusFlowerBlock`):
/// flower at `age` (flag 2) + `levelEvent(1033)` growth particles.
fn chorus_place_grown(server: &mut impl LevelAccess, pos: BlockPos, age: i32) {
    server.set_block(pos, chorus_flower_state(age), 2);
    server.broadcast_level_event_at(1033, pos, 0);
}

/// `ChorusFlowerBlock.placeDeadFlower` (`ChorusFlowerBlock`):
/// the DEAD_AGE 5 flower + `levelEvent(1034)` death particles.
fn chorus_place_dead(server: &mut impl LevelAccess, pos: BlockPos) {
    server.set_block(pos, chorus_flower_state(5), 2);
    server.broadcast_level_event_at(1034, pos, 0);
}

/// `ChorusFlowerBlock.randomTick` (`ChorusFlowerBlock`):
/// grow upward (age kept) into the cleared cell, else branch sideways at
/// `age + 1` (`age < 4`), else die at DEAD_AGE 5. `isRandomlyTicking`
/// (`age < 5`) is already the per-state `physics().randomly_ticking`
/// data flag. RNG order mirrors vanilla: one `nextInt(4|5)` for the
/// pillar-on-support growth roll, then `nextInt(4)` attempts each drawing
/// one `Direction.Plane.HORIZONTAL.getRandomDirection` (`nextInt(4)` over
/// N, E, S, W).
#[inline(always)]
pub fn chorus_flower_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    chorus_flower_random_tick_dyn(server, pos, state);
}

/// Non-generic core of [`chorus_flower_random_tick`], compiled once inside `libbeichen_world.rlib`.
#[inline(never)]
pub fn chorus_flower_random_tick_dyn(mut server: &mut dyn LevelAccess, pos: BlockPos, state: BlockState) {
    let server = &mut server;
    let age = prop(state, "age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    if age >= 5 {
        return;
    }
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    // `above.getY() <= level.getMaxY()` — vanilla `getMaxY()` is the
    // inclusive top, `LevelAccess::max_y` the exclusive ceiling.
    if !at(server, above).is_air() || above.y >= server.max_y() {
        return;
    }
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    let mut grow_upwards = false;
    let mut pillar_on_support = false;
    if mc_data::tags::block_contains("minecraft:supports_chorus_flower", below.block().0) {
        grow_upwards = true;
    } else if below.block().name() == CHORUS_PLANT {
        // Pillar scan: up to 4 more plant cells below; a
        // `#supports_chorus_flower` floor under the pillar sets the flag.
        let mut height = 1;
        for _ in 0..4 {
            let test = at(server, BlockPos::new(pos.x, pos.y - (height + 1), pos.z));
            if test.block().name() != CHORUS_PLANT {
                if mc_data::tags::block_contains("minecraft:supports_chorus_flower", test.block().0) {
                    pillar_on_support = true;
                }
                break;
            }
            height += 1;
        }
        if height < 2 || height <= level_next_int(server, if pillar_on_support { 5 } else { 4 }) {
            grow_upwards = true;
        }
    } else if below.is_air() {
        grow_upwards = true;
    }
    if grow_upwards
        && chorus_neighbors_empty(server, above, None)
        && at(server, BlockPos::new(pos.x, pos.y + 2, pos.z)).is_air()
    {
        // `ChorusFlowerBlock.randomTick`: the stem is written first, its connections read while the cell above
        // is still air, then the flower goes above it with `placeGrownFlower` (flag 2).
        let plant = chorus_plant_with_connections(server, pos, named_default(CHORUS_PLANT));
        server.set_block(pos, plant, 2);
        chorus_place_grown(server, above, age);
    } else if age < 4 {
        //  — up to `nextInt(4)` (+1 on a supported pillar) branch
        // attempts at `age + 1`; the stem write happens only when a branch
        // actually landed, else the flower dies.
        let mut attempts = level_next_int(server, 4);
        if pillar_on_support {
            attempts += 1;
        }
        let mut created_branch = false;
        for _ in 0..attempts {
            let d = [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST][level_next_int(server, 4) as usize];
            let target = offset(pos, d);
            if at(server, target).is_air()
                && at(server, BlockPos::new(target.x, target.y - 1, target.z)).is_air()
                && chorus_neighbors_empty(server, target, Some(dir::opposite(d)))
            {
                chorus_place_grown(server, target, age + 1);
                created_branch = true;
            }
        }
        if created_branch {
            let plant = chorus_plant_with_connections(server, pos, named_default(CHORUS_PLANT));
            server.set_block(pos, plant, 2);
        } else {
            chorus_place_dead(server, pos);
        }
    } else {
        chorus_place_dead(server, pos);
    }
}

/// `default_state` for a registry name (the `Blocks.*.defaultBlockState()`
/// stand-in for the stem/flower writes).
pub(crate) fn named_default(name: &str) -> BlockState {
    Block::from_name(name).expect(name).default_state()
}

// ---------------------------------------------------------------------------
// `VineBlock` (VineBlock)
// ---------------------------------------------------------------------------

/// `VineBlock.canSurvive` (`VineBlock`): `hasFaces(getUpdatedState)`.
pub fn vine_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    vine_has_faces(vine_updated_state(server, pos, state))
}

/// `VineBlock.getStateForPlacement` (`VineBlock`): over `getNearestLookingDirections`, the first non-DOWN
/// direction whose face is free and supported wins. A vine clicked at `pos` is extended; anything else starts from the
/// default vine, and no supported face refuses the placement. The support test is `canSupportAtFace` on `pos`.
pub fn vine_place(server: &impl crate::access::ShapeContext, pos: BlockPos, dirs: [u8; 6]) -> Option<BlockState> {
    let clicked = at(server, pos);
    let clicked_vine = clicked.block().name() == "minecraft:vine";
    let result = if clicked_vine {
        clicked
    } else {
        Block::from_name("minecraft:vine")?.default_state()
    };
    for d in dirs {
        if d == dir::DOWN {
            continue;
        }
        let name = dir::name(d);
        let occupied = clicked_vine && prop(clicked, name) == Some("true");
        if !occupied && vine_can_support_at_face(server, pos, d) {
            return Some(set(result, name, "true"));
        }
    }
    clicked_vine.then_some(result)
}

/// `VineBlock.canSupportAtFace` (`VineBlock`): the neighbour in `direction` accepts a vine, or, on a horizontal
/// face, the vine above carries that face.
fn vine_can_support_at_face(server: &impl crate::access::ShapeContext, pos: BlockPos, direction: u8) -> bool {
    if vine_attaches(server, offset(pos, direction), direction) {
        return true;
    }
    if dir::axis(direction) == "y" {
        return false;
    }
    let above = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
    above.block().name() == "minecraft:vine" && prop(above, dir::name(direction)) == Some("true")
}

/// A vine has no DOWN face, so a change below cannot detach it. Other
/// directions recompute support and remove the vine if no face remains.
pub fn vine_shape(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState, dir_to_neighbor: u8) -> BlockState {
    if dir_to_neighbor == dir::DOWN {
        return state;
    }
    let updated = vine_updated_state(server, pos, state);
    if vine_has_faces(updated) {
        updated
    } else {
        BlockState::AIR
    }
}

/// `VineBlock.getUpdatedState` (`VineBlock`): `up` stays only while
/// `isAcceptableNeighbour` holds above; a horizontal face stays while
/// `canSupportAtFace` (`VineBlock`) holds.
fn vine_updated_state(server: &impl crate::access::ShapeContext, pos: BlockPos, mut state: BlockState) -> BlockState {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if prop(state, "up") == Some("true") {
        let attached = vine_attaches(server, above, dir::DOWN);
        state = set(state, "up", if attached { "true" } else { "false" });
    }
    for face in [dir::NORTH, dir::SOUTH, dir::WEST, dir::EAST] {
        let name = dir::name(face);
        if prop(state, name) == Some("true") {
            // The side block supports the face, or the vine above carries the same face.
            let above_state = at(server, above);
            let above_carries = above_state.block().name() == "minecraft:vine"
                && prop(above_state, name) == Some("true");
            let supported = vine_attaches(server, crate::sculk_spreader::step(pos, face), face) || above_carries;
            state = set(state, name, if supported { "true" } else { "false" });
        }
    }
    state
}

use crate::multiface::can_attach_to as vine_attaches;

/// `VineBlock.countFaces > 0` over `PROPERTY_BY_DIRECTION` (`VineBlock`).
fn vine_has_faces(state: BlockState) -> bool {
    ["up", "north", "east", "south", "west"]
        .iter()
        .any(|&name| prop(state, name) == Some("true"))
}

/// `VineBlock.randomTick` (`VineBlock`), under the `spread_vines` rule. A one-in-four roll picks a
/// direction (`Direction.getRandom`: `nextInt(6)` over `Direction.values()`). A horizontal face the vine lacks grows
/// sideways; anything else may climb, hang or copy its faces. Draws come in vanilla's order: the roll, the direction,
/// then each branch's own rolls.
pub fn vine_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if server.gamerule_int("spread_vines") == 0 || server.world_ticks_mut().random.next_int_bound(4) != 0 {
        return;
    }
    let test = dir::ALL[server.world_ticks_mut().random.next_int_bound(6) as usize];
    if is_horizontal_dir(test) && !vine_face(state, test) {
        vine_spread_sideways(server, pos, state, test);
    } else {
        vine_grow_vertically(server, pos, state, test);
    }
}

/// The `testDirection.getAxis().isHorizontal()` branch of `VineBlock.randomTick` (`VineBlock`).
fn vine_spread_sideways(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, test: u8) {
    if !vine_can_spread(server, pos) {
        return;
    }
    let test_pos = crate::neighbor::relative(pos, test);
    if !server.get_block(test_pos).is_air() {
        if vine_attaches(server, test_pos, test) {
            server.set_block(pos, set(state, dir::name(test), "true"), crate::update::flags::UPDATE_CLIENTS);
        }
        return;
    }
    let cw = dir::clockwise(test);
    let ccw = dir::counter_clockwise(test);
    let (cw_face, ccw_face) = (vine_face(state, cw), vine_face(state, ccw));
    let cw_test = crate::neighbor::relative(test_pos, cw);
    let ccw_test = crate::neighbor::relative(test_pos, ccw);
    if cw_face && vine_attaches(server, cw_test, cw) {
        server.set_block(test_pos, vine_with(cw), crate::update::flags::UPDATE_CLIENTS);
    } else if ccw_face && vine_attaches(server, ccw_test, ccw) {
        server.set_block(test_pos, vine_with(ccw), crate::update::flags::UPDATE_CLIENTS);
    } else {
        let opposite = dir::opposite(test);
        let cw_side = crate::neighbor::relative(pos, cw);
        let ccw_side = crate::neighbor::relative(pos, ccw);
        if cw_face && server.get_block(cw_test).is_air() && vine_attaches(server, cw_side, opposite) {
            server.set_block(cw_test, vine_with(opposite), crate::update::flags::UPDATE_CLIENTS);
        } else if ccw_face && server.get_block(ccw_test).is_air() && vine_attaches(server, ccw_side, opposite) {
            server.set_block(ccw_test, vine_with(opposite), crate::update::flags::UPDATE_CLIENTS);
        } else if (server.world_ticks_mut().random.next_float() as f64) < 0.05
            && vine_attaches(server, crate::neighbor::relative(test_pos, dir::UP), dir::UP)
        {
            server.set_block(test_pos, vine_with(dir::UP), crate::update::flags::UPDATE_CLIENTS);
        }
    }
}

/// The rest of `VineBlock.randomTick` (`VineBlock`): an UP roll climbs or grows a new top, and any roll
/// may copy faces onto the vine below.
fn vine_grow_vertically(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, test: u8) {
    if test == dir::UP && pos.y < server.max_y() {
        if vine_can_support_at_face(server, pos, dir::UP) {
            server.set_block(pos, set(state, "up", "true"), crate::update::flags::UPDATE_CLIENTS);
            return;
        }
        let above = crate::neighbor::relative(pos, dir::UP);
        if server.get_block(above).is_air() {
            if !vine_can_spread(server, pos) {
                return;
            }
            let mut above_state = state;
            for d in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
                if server.world_ticks_mut().random.next_boolean() || !vine_attaches(server, crate::neighbor::relative(above, d), d) {
                    above_state = set(above_state, dir::name(d), "false");
                }
            }
            if vine_has_horizontal(above_state) {
                server.set_block(above, above_state, crate::update::flags::UPDATE_CLIENTS);
            }
            return;
        }
    }
    if pos.y > server.min_y() {
        let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
        let below_state = server.get_block(below);
        if below_state.is_air() || below_state.block().name() == "minecraft:vine" {
            let before = if below_state.is_air() { vine_default() } else { below_state };
            let after = vine_copy_random_faces(server, state, before);
            if before != after && vine_has_horizontal(after) {
                server.set_block(below, after, crate::update::flags::UPDATE_CLIENTS);
            }
        }
    }
}

/// `VineBlock.copyRandomFaces` (`VineBlock`): one `nextBoolean` per horizontal face, in N, E, S, W order.
fn vine_copy_random_faces(server: &mut impl LevelAccess, from: BlockState, mut to: BlockState) -> BlockState {
    for d in [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST] {
        if server.world_ticks_mut().random.next_boolean() && vine_face(from, d) {
            to = set(to, dir::name(d), "true");
        }
    }
    to
}

/// `VineBlock.canSpread` (`VineBlock`): `findBlocksIn` over `pos ± (4, 1, 4)` with `atMostMatched(4)`,
/// i.e. at most four vines in that box (`BlockMatcher.atMostMatched`, `BlockMatcher`).
fn vine_can_spread(server: &impl LevelAccess, pos: BlockPos) -> bool {
    // `atMostMatched(4)` = `!atLeastMatched(5)` (`BlockMatcher`): the scan stops at the fifth vine.
    let mut vines = 0;
    for dx in -4..=4 {
        for dy in -1..=1 {
            for dz in -4..=4 {
                if server.get_block(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)).block().name() == "minecraft:vine" {
                    vines += 1;
                    if vines > 4 {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn vine_default() -> BlockState {
    Block::from_name("minecraft:vine").map(|b| b.default_state()).unwrap_or(BlockState::AIR)
}

fn vine_with(face: u8) -> BlockState {
    set(vine_default(), dir::name(face), "true")
}

fn vine_face(state: BlockState, d: u8) -> bool {
    prop(state, dir::name(d)) == Some("true")
}

fn vine_has_horizontal(state: BlockState) -> bool {
    [dir::NORTH, dir::EAST, dir::SOUTH, dir::WEST].into_iter().any(|d| vine_face(state, d))
}

fn is_horizontal_dir(d: u8) -> bool {
    matches!(d, dir::NORTH | dir::SOUTH | dir::EAST | dir::WEST)
}

// ---------------------------------------------------------------------------
// `GrowingPlantHeadBlock`/`GrowingPlantBodyBlock` — `CaveVinesBlock`/
// `CaveVinesPlantBlock` (block
// {GrowingPlantBlock,GrowingPlantHeadBlock,GrowingPlantBodyBlock,CaveVines,CaveVinesBlock,CaveVinesPlantBlock})
// ---------------------------------------------------------------------------

const VINE_HEAD: &str = "minecraft:cave_vines";
const VINE_BODY: &str = "minecraft:cave_vines_plant";

fn is_vine(state: BlockState) -> bool {
    matches!(state.block().name(), VINE_HEAD | VINE_BODY)
}

/// Whether `name` is the cave-vine head or body (`CaveVinesBlock` /
/// `CaveVinesPlantBlock`).
pub fn cave_vines(name: &str) -> bool {
    matches!(name, VINE_HEAD | VINE_BODY)
}

/// `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`) with the
/// cave-vine growth axis (DOWN — the plant hangs from its ceiling): the
/// cell ABOVE must hold a vine or present a sturdy DOWN face
/// (`canAttachTo` is the default `true`).
pub fn cave_vines_survive(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let up = at(server, BlockPos::new(pos.x, pos.y + 1, pos.z));
    is_vine(up) || sturdy(server, BlockPos::new(pos.x, pos.y + 1, pos.z), dir::DOWN)
}

/// `GrowingPlantBlock.getStateForPlacement` (`GrowingPlantBlock`)
/// over `GrowingPlantHeadBlock.getStateForPlacement(random)`
/// (`GrowingPlantHeadBlock`) for the cave-vine family
/// (`CaveVinesBlock`: growth DOWN, body
/// `minecraft:cave_vines_plant`). The cell in the growth direction decides:
/// a head or body there writes the body's default state, else a fresh head
/// with `AGE = random.nextInt(25)` and `BERRIES` false (placement never sets
/// a berry, `CaveVinesBlock.registerDefaultState`).
pub fn cave_vines_place(server: &mut impl LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    let below = at(server, BlockPos::new(ctx.pos.x, ctx.pos.y - 1, ctx.pos.z));
    if is_vine(below) {
        return Some(named_default(VINE_BODY));
    }
    Some(set(named_default(VINE_HEAD), "age", &level_next_int(server, 25).to_string()))
}

/// `GrowingPlantHeadBlock.randomTick` (`GrowingPlantHeadBlock`)
/// for `cave_vines` (`CaveVinesBlock` passes `growPerTickProbability` = 0.1,
/// `CaveVinesBlock`): at `AGE < 25` a `nextDouble() < 0.1` roll grows
/// one cell down — `canGrowInto` = air (`CaveVinesBlock`) — with
/// `getGrowIntoState` (`GrowingPlantHeadBlock` +
/// `CaveVinesBlock`): `cycle(AGE)` and a fresh
/// `BERRIES = nextFloat() < 0.11` roll. `isRandomlyTicking`
/// (`GrowingPlantHeadBlock`, `age < 25`) is already the per-state
/// `physics().randomly_ticking` data flag.
pub fn cave_vines_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let age = prop(state, "age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    if age >= 25 {
        return;
    }
    if level_next_f64(server) >= 0.1 {
        return;
    }
    let below = BlockPos::new(pos.x, pos.y - 1, pos.z);
    if !at(server, below).is_air() {
        return;
    }
    let grown = set(
        set(state, "age", &(age + 1).to_string()),
        "berries",
        if level_next_f32(server) < 0.11 { "true" } else { "false" },
    );
    // `level.setBlockAndUpdate` = flag 3; the shape-update pass converts the
    // old head above into `cave_vines_plant` (`update_shape` below).
    server.set_block(below, grown, 3);
}

/// `CaveVinesBlock.updateBodyAfterConvertedFromHead`
/// (`CaveVinesBlock`): the body keeps the head's `BERRIES`.
fn cave_vines_body_from_head(head: BlockState) -> BlockState {
    set(
        named_default(VINE_BODY),
        "berries",
        prop(head, "berries").unwrap_or("false"),
    )
}

/// `GrowingPlantHeadBlock.updateShape` (`GrowingPlantHeadBlock`)
/// for the DOWN-growing head: a UP-neighbour change that breaks `canSurvive`
/// schedules the delay-1 destroy tick; a vine below converts the head to a
/// body (berries carried over). `scheduleFluidTicks` is false for cave vines
/// (no water retick) and `super.updateShape` is the identity state.
pub fn cave_vines_head_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if dir_to_neighbor == dir::UP {
        if !cave_vines_survive(server, pos) {
            schedule_tick(server, pos, state.block(), 1);
        } else if is_vine(at(server, BlockPos::new(pos.x, pos.y - 1, pos.z))) {
            return cave_vines_body_from_head(state);
        }
    }
    if dir_to_neighbor != dir::DOWN || !is_vine(neighbor_state) {
        return state;
    }
    cave_vines_body_from_head(state)
}

/// `GrowingPlantBodyBlock.updateShape`
/// (`GrowingPlantBodyBlock`) for the body: the UP-neighbour
/// break schedules the delay-1 tick, and when the cell below stops being a
/// vine the body becomes the new head —
/// `updateHeadAfterConvertedFromBody` (`CaveVinesPlantBlock`)
/// carries `BERRIES` onto a fresh `getStateForPlacement(random)` head
/// (`GrowingPlantHeadBlock`: `AGE = random.nextInt(25)`).
pub fn cave_vines_body_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if dir_to_neighbor == dir::UP && !cave_vines_survive(server, pos) {
        schedule_tick(server, pos, state.block(), 1);
    }
    if dir_to_neighbor == dir::DOWN && !is_vine(neighbor_state) {
        let age = level_next_int(server, 25);
        return set(
            set(named_default(VINE_HEAD), "age", &age.to_string()),
            "berries",
            prop(state, "berries").unwrap_or("false"),
        );
    }
    state
}

// ---------------------------------------------------------------------------
// `GrowingPlantHeadBlock`/`GrowingPlantBodyBlock` — `KelpBlock`/
// `KelpPlantBlock` (block
// {GrowingPlantBlock,GrowingPlantHeadBlock,GrowingPlantBodyBlock,KelpBlock,
// KelpPlantBlock} Java) — the UP-growing twin of the cave vines above.
// ---------------------------------------------------------------------------

const KELP_HEAD: &str = "minecraft:kelp";
const KELP_BODY: &str = "minecraft:kelp_plant";

fn is_kelp(state: BlockState) -> bool {
    matches!(state.block().name(), KELP_HEAD | KELP_BODY)
}

/// `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`) with the
/// kelp growth axis (UP) and `canAttachTo` (`KelpBlock`,
/// `KelpPlantBlock`): the cell BELOW must not be
/// `#cannot_support_kelp` (data: `magma_block`) and must present the kelp
/// family or a sturdy UP face (`isFaceSturdy(level, below, UP)`).
pub fn kelp_survive(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    if below.block().is_in_tag("minecraft:cannot_support_kelp") {
        return false;
    }
    is_kelp(below) || sturdy(server, BlockPos::new(pos.x, pos.y - 1, pos.z), dir::UP)
}

/// `GrowingPlantHeadBlock.randomTick` (`GrowingPlantHeadBlock`)
/// for `kelp` (`KelpBlock` passes `growPerTickProbability` = 0.14,
/// `KelpBlock`): at `AGE < 25` a `nextDouble() < 0.14` roll grows
/// one cell up — `canGrowInto` is a water *block* (`KelpBlock`)
/// — with `getGrowIntoState` (`GrowingPlantHeadBlock`):
/// `cycle(AGE)`, so the new cell is another head one age older and this one
/// becomes `kelp_plant` through the shape pass (`kelp_head_shape` below).
/// `isRandomlyTicking` (`age < 25`) is the per-state
/// `physics().randomly_ticking` data flag.
pub fn kelp_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let age = prop(state, "age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    if age >= 25 {
        return;
    }
    if level_next_f64(server) >= 0.14 {
        return;
    }
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if at(server, above).block().name() != "minecraft:water" {
        return;
    }
    // `state.cycle(AGE)` = `age + 1` (the wrap to 0 needs age 25, which never
    // random-ticks); flag 3 runs the shape pass that converts this cell.
    server.set_block(above, set(state, "age", &(age + 1).to_string()), 3);
}

/// `GrowingPlantHeadBlock.updateShape` (`GrowingPlantHeadBlock`)
/// for the UP-growing head: a DOWN-neighbour change that breaks `canSurvive`
/// schedules the delay-1 destroy tick, else a kelp cell above converts the
/// head to `kelp_plant` (`updateBodyAfterConvertedFromHead` = the body
/// default state); an UP neighbour of the family converts the same way.
/// `scheduleFluidTicks` is true for kelp (`KelpBlock`), so every
/// non-converting update reschedules the cell's water tick.
pub fn kelp_head_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if dir_to_neighbor == dir::DOWN {
        if !kelp_survive(server, pos) {
            schedule_tick(server, pos, state.block(), 1);
        } else if is_kelp(at(server, BlockPos::new(pos.x, pos.y + 1, pos.z))) {
            return named_default(KELP_BODY);
        }
    }
    if dir_to_neighbor != dir::UP || !is_kelp(neighbor_state) {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
        return state;
    }
    named_default(KELP_BODY)
}

/// `GrowingPlantBodyBlock.updateShape`
/// (`GrowingPlantBodyBlock`) for the body: a DOWN-neighbour change
/// that breaks `canSurvive` schedules the delay-1 tick, and when the cell
/// above stops being kelp-family the body becomes a fresh head
/// (`updateHeadAfterConvertedFromBody` =
/// `getHeadBlock().getStateForPlacement(random)`,
/// `GrowingPlantHeadBlock`: `AGE = random.nextInt(25)`).
/// `scheduleFluidTicks` is true (`KelpPlantBlock`).
pub fn kelp_body_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if dir_to_neighbor == dir::DOWN && !kelp_survive(server, pos) {
        schedule_tick(server, pos, state.block(), 1);
    }
    if dir_to_neighbor == dir::UP && !is_kelp(neighbor_state) {
        return set(named_default(KELP_HEAD), "age", &level_next_int(server, 25).to_string());
    }
    let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
    server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    state
}

/// `KelpBlock.getStateForPlacement` (`KelpBlock`): only over a
/// full water cell — `fluidState.is(FluidTags.WATER) && fluidState.isFull()`
/// (`FluidState.isFull` is `getAmount() == 8`, `FluidState`) —
/// else no placement. The surviving branch is
/// `GrowingPlantBlock.getStateForPlacement` (`GrowingPlantBlock`):
/// kelp-family above the place cell writes `kelp_plant`, else a fresh head
/// with `AGE = random.nextInt(25)` (`GrowingPlantHeadBlock`).
pub fn kelp_place(server: &mut impl LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    if !(is_water_fluid(server, ctx.pos) && at(server, ctx.pos).physics().fluid_amount == 8) {
        return None;
    }
    if is_kelp(at(server, BlockPos::new(ctx.pos.x, ctx.pos.y + 1, ctx.pos.z))) {
        return Some(named_default(KELP_BODY));
    }
    Some(set(named_default(KELP_HEAD), "age", &level_next_int(server, 25).to_string()))
}

// ---------------------------------------------------------------------------
// `GrowingPlantHeadBlock`/`GrowingPlantBodyBlock` — `TwistingVinesBlock`/
// `TwistingVinesPlantBlock`/`WeepingVinesBlock`/`WeepingVinesPlantBlock`
// ({GrowingPlantBlock,
// GrowingPlantHeadBlock,GrowingPlantBodyBlock,TwistingVinesBlock,
// TwistingVinesPlantBlock,WeepingVinesBlock,WeepingVinesPlantBlock,
// NetherVines} Java) — the nether vines: the UP- and DOWN-growing twins of
// the kelp/cave-vines machinery with `NetherVines` parameters (air growth
// cells, 0.1 grow-per-tick, no fluid-tick rescheduling).
// ---------------------------------------------------------------------------

/// `(head, body, grows_up)` for the two nether vine families.
const NETHER_VINES: &[(&str, &str, bool)] = &[
    ("minecraft:twisting_vines", "minecraft:twisting_vines_plant", true),
    ("minecraft:weeping_vines", "minecraft:weeping_vines_plant", false),
];

/// The vine row `(head, body, growth direction)` any of the four vine
/// names belongs to.
pub fn nether_vines(name: &str) -> Option<(&'static str, &'static str, u8)> {
    NETHER_VINES
        .iter()
        .find(|(h, b, _)| *h == name || *b == name)
        .map(|(h, b, up)| (*h, *b, if *up { dir::UP } else { dir::DOWN }))
}

fn nether_vines_is(name: &str, head: &str, body: &str) -> bool {
    name == head || name == body
}

/// `GrowingPlantBlock.canSurvive` (`GrowingPlantBlock`): the
/// cell opposite the growth direction must hold the head, the body, or a
/// sturdy face toward the growth direction (`canAttachTo` is the default
/// `true` for the nether vines).
pub fn nether_vines_survive(
    server: &impl crate::access::ShapeContext,
    pos: BlockPos,
    head: &str,
    body: &str,
    growth_dir: u8,
) -> bool {
    let (dx, dy, dz) = dir::step(dir::opposite(growth_dir));
    let attach = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let st = at(server, attach);
    nether_vines_is(st.block().name(), head, body) || sturdy(server, attach, growth_dir)
}

/// `GrowingPlantHeadBlock.randomTick` (`GrowingPlantHeadBlock`)
/// with `NetherVines.GROW_PER_TICK_PROBABILITY` = 0.1
/// (`NetherVines`): at `AGE < 25` a `nextDouble() < 0.1` roll grows
/// one cell along the growth direction into an air cell
/// (`NetherVines.isValidGrowthState`) — the new cell is the head
/// one age older (`getGrowIntoState` = `cycle(AGE)`) and the
/// shape pass converts this cell to the body. `isRandomlyTicking`
/// (`age < 25`) is the per-state `randomly_ticking` data flag.
pub fn nether_vines_head_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some((head, body, growth_dir)) = nether_vines(state.block().name()) else { return };
    let age = prop(state, "age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    if age >= 25 {
        return;
    }
    if level_next_f64(server) >= 0.1 {
        return;
    }
    let (dx, dy, dz) = dir::step(growth_dir);
    let growth_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    if !at(server, growth_pos).is_air() {
        return;
    }
    let _ = (head, body);
    server.set_block(growth_pos, set(state, "age", &(age + 1).to_string()), 3);
}

/// `GrowingPlantHeadBlock.updateShape` (`GrowingPlantHeadBlock`)
/// for the nether vines (`scheduleFluidTicks = false`): a change opposite
/// the growth direction that breaks `canSurvive` schedules the delay-1
/// destroy tick, else a family cell in the growth direction converts the
/// head to its body (`updateBodyAfterConvertedFromHead` is the identity);
/// a family neighbour in the growth direction converts the same way.
pub fn nether_vines_head_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let Some((head, body, growth_dir)) = nether_vines(state.block().name()) else { return state };
    if dir_to_neighbor == dir::opposite(growth_dir) {
        if !nether_vines_survive(server, pos, head, body, growth_dir) {
            schedule_tick(server, pos, state.block(), 1);
        } else {
            let (dx, dy, dz) = dir::step(growth_dir);
            let ahead = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            if nether_vines_is(at(server, ahead).block().name(), head, body) {
                return named_default(body);
            }
        }
    }
    if dir_to_neighbor != growth_dir || !nether_vines_is(neighbor_state.block().name(), head, body) {
        return state;
    }
    named_default(body)
}

/// `GrowingPlantBodyBlock.updateShape` (`GrowingPlantBodyBlock`):
/// an opposite-direction change breaking `canSurvive` schedules the
/// delay-1 destroy tick; a non-family neighbour in the growth direction
/// converts the body to a fresh head (`updateHeadAfterConvertedFromBody` is
/// the identity over `getStateForPlacement(random)` = `AGE =
/// random.nextInt(25)`, `GrowingPlantHeadBlock`).
pub fn nether_vines_body_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    let Some((head, body, growth_dir)) = nether_vines(state.block().name()) else { return state };
    if dir_to_neighbor == dir::opposite(growth_dir) && !nether_vines_survive(server, pos, head, body, growth_dir) {
        schedule_tick(server, pos, state.block(), 1);
    }
    if dir_to_neighbor == growth_dir && !nether_vines_is(neighbor_state.block().name(), head, body) {
        return set(named_default(head), "age", &level_next_int(server, 25).to_string());
    }
    state
}

/// `GrowingPlantBlock.getStateForPlacement` (`GrowingPlantBlock`)
/// over `GrowingPlantHeadBlock.getStateForPlacement(random)`
/// (`GrowingPlantHeadBlock`): a family cell in the growth
/// direction writes the body default state, else a fresh head with
/// `AGE = random.nextInt(25)`.
pub fn nether_vines_place(server: &mut impl LevelAccess, ctx: &PlaceContext) -> Option<BlockState> {
    let Some((head, body, growth_dir)) = nether_vines(ctx.block.name()) else { return None };
    let (dx, dy, dz) = dir::step(growth_dir);
    let ahead = at(server, BlockPos::new(ctx.pos.x + dx, ctx.pos.y + dy, ctx.pos.z + dz));
    if nether_vines_is(ahead.block().name(), head, body) {
        return Some(named_default(body));
    }
    Some(set(named_default(head), "age", &level_next_int(server, 25).to_string()))
}

/// `NetherVines.getBlocksToGrowWhenBonemealed` (`NetherVines`):
/// a geometric count over `nextDouble() < p` with `p` decaying ×0.826 from
/// 1.0 — at least 1 block.
pub fn nether_vines_bonemeal_blocks(mut next_f64: impl FnMut() -> f64) -> i32 {
    let mut prob = 1.0f64;
    let mut count = 0;
    while next_f64() < prob {
        count += 1;
        prob *= 0.826;
    }
    count
}

/// `GrowingPlantHeadBlock.performBonemeal`
/// (`GrowingPlantHeadBlock`) with
/// `NetherVines.getBlocksToGrowWhenBonemealed` (`NetherVines`):
/// walk the growth direction over air cells inside build height, writing
/// the head state with the age ladder `min(age + 1 + i, 25)` (flag 3 — the
/// shape pass converts the covered cells to the body).
pub fn nether_vines_head_bonemeal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some((_, _, growth_dir)) = nether_vines(state.block().name()) else { return };
    let blocks = nether_vines_bonemeal_blocks(|| level_next_f64(server));
    let age = prop(state, "age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    let (dx, dy, dz) = dir::step(growth_dir);
    let mut at_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
    let mut next_age = (age + 1).min(25);
    for _ in 0..blocks {
        if !at(server, at_pos).is_air()
            || at_pos.y < server.min_y()
            || at_pos.y >= server.max_y()
        {
            break;
        }
        server.set_block(at_pos, set(state, "age", &next_age.to_string()), 3);
        at_pos = BlockPos::new(at_pos.x + dx, at_pos.y + dy, at_pos.z + dz);
        next_age = (next_age + 1).min(25);
    }
}

/// `GrowingPlantBodyBlock.getHeadPos` (`GrowingPlantBodyBlock`)
/// over `BlockUtil.getTopConnectedBlock` (`BlockUtil`): the
/// vine head at the end of the connected body column along the growth
/// direction (bounded by the build height).
pub fn nether_vines_head(
    server: &impl LevelAccess,
    pos: BlockPos,
    head: &str,
    body: &str,
    growth_dir: u8,
) -> Option<BlockPos> {
    let (dx, dy, dz) = dir::step(growth_dir);
    let mut at_pos = pos;
    loop {
        at_pos = BlockPos::new(at_pos.x + dx, at_pos.y + dy, at_pos.z + dz);
        if at_pos.y < server.min_y() || at_pos.y >= server.max_y() {
            return None;
        }
        let name = at(server, at_pos).block().name();
        if name == body {
            continue;
        }
        return (name == head).then_some(at_pos);
    }
}

/// `GrowingPlantHeadBlock.isValidBonemealTarget`
/// (`GrowingPlantHeadBlock`) with the body delegate
/// (`GrowingPlantBodyBlock`): the growth cell beyond the head
/// must be air (`NetherVines.isValidGrowthState`, `NetherVines`)
/// and inside build height.
pub fn nether_vines_bonemeal_target(server: &impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let Some((head, body, growth_dir)) = nether_vines(state.block().name()) else { return false };
    let at_pos = if state.block().name() == head {
        pos
    } else {
        match nether_vines_head(server, pos, head, body, growth_dir) {
            Some(h) => h,
            None => return false,
        }
    };
    let (dx, dy, dz) = dir::step(growth_dir);
    let growth_pos = BlockPos::new(at_pos.x + dx, at_pos.y + dy, at_pos.z + dz);
    at(server, growth_pos).is_air() && growth_pos.y >= server.min_y() && growth_pos.y < server.max_y()
}

/// `GrowingPlantBodyBlock.performBonemeal`
/// (`GrowingPlantBodyBlock`) delegates to the head at the
/// column end; the head runs [`nether_vines_head_bonemeal`].
pub fn nether_vines_perform_bonemeal(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some((head, body, growth_dir)) = nether_vines(state.block().name()) else { return };
    let at_pos = if state.block().name() == head {
        Some(pos)
    } else {
        nether_vines_head(server, pos, head, body, growth_dir)
    };
    if let Some(h) = at_pos {
        let st = at(server, h);
        nether_vines_head_bonemeal(server, h, st);
    }
}

// ---------------------------------------------------------------------------
// `HoneyBlock` (HoneyBlock) — the
// sticky-slide helpers. Pure math: the `entityInside` sweep
// (`gameplay::entities`) owns the entity writes.
// ---------------------------------------------------------------------------

/// `HoneyBlock.getOldDeltaY` (`HoneyBlock`): the y delta as it
/// was before the previous tick's 0.98 drag and 0.08 gravity.
pub fn honey_old_delta_y(delta_y: f64) -> f64 {
    delta_y / 0.9800000190734863 + 0.08
}

/// `HoneyBlock.getNewDeltaY` (`HoneyBlock`).
fn honey_new_delta_y(delta_y: f64) -> f64 {
    (delta_y - 0.08) * 0.9800000190734863
}

/// `HoneyBlock.isSlidingDown` (`HoneyBlock`): not on ground,
/// below the 15/16 column top, still falling after the drag unwind
/// (`getOldDeltaY(deltaY) < -0.08`, `MIN_FALL_SPEED_TO_BE_CONSIDERED_SLIDING`)
/// and hanging over the 14/16-wide column's edge
/// (`dx + 1e-7 > 0.4375 + width/2` on either axis).
pub fn honey_is_sliding_down(
    pos: BlockPos,
    feet_y: f64,
    x: f64,
    z: f64,
    on_ground: bool,
    vel_y: f64,
    bb_width: f64,
) -> bool {
    if on_ground {
        return false;
    }
    if feet_y > pos.y as f64 + 0.9375 - 1.0e-7 {
        return false;
    }
    if honey_old_delta_y(vel_y) >= -0.08 {
        return false;
    }
    let dx = (pos.x as f64 + 0.5 - x).abs();
    let dz = (pos.z as f64 + 0.5 - z).abs();
    let overlap = 0.4375 + bb_width / 2.0;
    dx + 1.0e-7 > overlap || dz + 1.0e-7 > overlap
}

/// `HoneyBlock.doSlideMovement` (`HoneyBlock`) — the new delta
/// movement: the vertical speed throttled to `THROTTLE_SLIDE_SPEED_TO =
/// 0.05` (`getNewDeltaY(-0.05)`), the horizontal scaled by
/// `-0.05 / getOldDeltaY(y)` when the fall was faster than
/// `SLIDE_STARTS_WHEN_VERTICAL_SPEED_IS_AT_LEAST = 0.13`.
/// The caller runs `entity.resetFallDistance()`.
pub fn honey_slide_velocity(vel: Vec3) -> Vec3 {
    let old_y = honey_old_delta_y(vel.y);
    let y = honey_new_delta_y(-0.05);
    if old_y < -0.13 {
        let f = -0.05 / old_y;
        Vec3::new(vel.x * f, y, vel.z * f)
    } else {
        Vec3::new(vel.x, y, vel.z)
    }
}

// ---------------------------------------------------------------------------
// Live corals: `CoralBlock` + `CoralFanBlock`
// ({CoralBlock,CoralFanBlock,BaseCoralPlantTypeBlock})
// ---------------------------------------------------------------------------

/// The 5 live `*_coral_block`s (`CoralBlock` in `blocks.json`).
pub fn is_coral_block(name: &str) -> bool {
    name.starts_with("minecraft:") && name.ends_with("_coral_block") && !name.starts_with("minecraft:dead_")
}

/// The 5 live `*_coral` plants (`CoralPlantBlock`) and the 5 live
/// `*_coral_fan` fans (`CoralFanBlock`): both sit on
/// `BaseCoralPlantTypeBlock`, so they share the die/shape arms. The wall
/// fans are `*_coral_wall_fan` and belong to `BaseCoralWallFanBlock`.
pub fn is_live_coral_plant_type(name: &str) -> bool {
    name.starts_with("minecraft:")
        && (name.ends_with("_coral") || name.ends_with("_coral_fan"))
        && !name.starts_with("minecraft:dead_")
}

/// The dead variant registry name (`CoralBlock.DEAD_CORAL_FIELD` wiring —
/// `tube_coral_block` → `dead_tube_coral_block`).
fn dead_coral_name(name: &str) -> String {
    let path = name.strip_prefix("minecraft:").unwrap_or(name);
    format!("minecraft:dead_{path}")
}

/// `BaseCoralPlantTypeBlock.scanForWater` (`BaseCoralPlantTypeBlock`):
/// `WATERLOGGED` or any neighbour's `FluidState.is(FluidTags.WATER)`.
fn coral_plant_in_water(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    if prop(state, "waterlogged") == Some("true") {
        return true;
    }
    for d in dir::ALL {
        if super::is_water_fluid(server, offset(pos, d)) {
            return true;
        }
    }
    false
}

/// `CoralBlock.scanForWater` (`CoralBlock`) — the blocks carry
/// no `WATERLOGGED` property, so only the six neighbour fluids count.
fn coral_block_in_water(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    for d in dir::ALL {
        if super::is_water_fluid(server, offset(pos, d)) {
            return true;
        }
    }
    false
}

/// The die tick's `60 + nextInt(40)` (`CoralBlock`, `BaseCoralPlantTypeBlock`) draws from the level's
/// `Level.random`, the same stream the shape update's `random` parameter is. A worldgen region has no level stream and
/// keeps the game stream.
fn coral_die_delay(server: &mut impl crate::access::ShapeContext) -> i32 {
    60 + match server.level_random() {
        Some(random) => random.next_int_bound(40),
        None => server.game_rng().next_int(40),
    }
}

/// `BaseCoralPlantTypeBlock.tryScheduleDieTick`
/// (`BaseCoralPlantTypeBlock`): the delay-`60 + nextInt(40)`
/// die tick while out of water.
fn coral_schedule_die(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) {
    if !coral_plant_in_water(server, state, pos) {
        let delay = coral_die_delay(server);
        schedule_tick(server, pos, state.block(), delay);
    }
}

/// `CoralFanBlock.onPlace` (`CoralFanBlock`) and
/// `CoralPlantBlock.onPlace` (`CoralPlantBlock`): every write
/// re-arms the die tick (the scheduled queue coalesces per block).
pub fn coral_plant_on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    coral_schedule_die(server, pos, state);
}

/// `CoralFanBlock.updateShape` (`CoralFanBlock`) and
/// `CoralPlantBlock.updateShape` (`CoralPlantBlock`): the DOWN
/// pop, the `tryScheduleDieTick` re-arm, then the `Fluids.WATER` retick
/// while waterlogged (`BaseCoralPlantTypeBlock.updateShape`).
pub fn coral_plant_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    if dir_to_neighbor == dir::DOWN && !coral_survives(server, pos) {
        return BlockState::AIR;
    }
    coral_schedule_die(server, pos, state);
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    state
}

/// `CoralFanBlock.tick` (`CoralFanBlock`) and
/// `CoralPlantBlock.tick` (`CoralPlantBlock`): out of water the
/// plant or fan becomes its dead variant with `WATERLOGGED` forced off
/// (flag 2, no drops).
pub fn coral_plant_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if coral_plant_in_water(server, state, pos) {
        return;
    }
    if let Some(dead) = Block::from_name(&dead_coral_name(state.block().name())) {
        server.set_block(pos, set(dead.default_state(), "waterlogged", "false"), 2);
    }
}

/// The live `*_coral_wall_fan`s (`CoralWallFanBlock`). The dead variants are routed by [`is_dead_coral`].
pub fn is_live_coral_wall_fan(name: &str) -> bool {
    name.starts_with("minecraft:") && name.ends_with("_coral_wall_fan") && !name.starts_with("minecraft:dead_")
}

/// Every `*_coral_wall_fan`, live or dead: both are `BaseCoralWallFanBlock` (`DeadCoralWallFanBlock` extends it), so the
/// support pop and the survival check apply to both (`BaseCoralWallFanBlock`).
pub fn is_coral_wall_fan(name: &str) -> bool {
    name.starts_with("minecraft:") && name.ends_with("_coral_wall_fan")
}

/// The standing `*_banner` and `*_sign` blocks (not the wall or hanging variants). Both use `canSurvive = below.isSolid()`
/// and pop on a DOWN update (`BannerBlock`; `StandingSignBlock` the same shape).
pub fn is_standing_banner_or_sign(name: &str) -> bool {
    name.starts_with("minecraft:")
        && (name.ends_with("_banner") || name.ends_with("_sign"))
        && !name.contains("wall")
        && !name.contains("hanging")
}

/// `BannerBlock.updateShape` (BannerBlock): `direction == DOWN && !canSurvive` → air, where `canSurvive` is
/// `level.getBlockState(pos.below()).isSolid()` (BannerBlock). Any other direction keeps the state.
pub fn standing_banner_or_sign_shape(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos, dir_to_neighbor: u8) -> BlockState {
    if dir_to_neighbor == dir::DOWN && !at(server, BlockPos::new(pos.x, pos.y - 1, pos.z)).physics().solid {
        return BlockState::AIR;
    }
    state
}

/// `BaseCoralWallFanBlock.canSurvive` (`BaseCoralWallFanBlock`): the cell opposite FACING is sturdy on the
/// FACING face.
pub fn coral_wall_fan_survives(server: &impl crate::access::ShapeContext, state: BlockState, pos: BlockPos) -> bool {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    sturdy(server, offset(pos, dir::opposite(facing)), facing)
}

/// `CoralWallFanBlock.updateShape` (`CoralWallFanBlock`): losing the support on the FACING side pops the fan
/// a waterlogged fan reschedules its water tick; the die tick is re-armed. The
/// `BaseCoralWallFanBlock.updateShape` tail repeats the water tick and the same pop, which change nothing here.
pub fn coral_wall_fan_shape(
    server: &mut impl crate::access::ShapeContext,
    state: BlockState,
    pos: BlockPos,
    dir_to_neighbor: u8,
) -> BlockState {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    if dir_to_neighbor == dir::opposite(facing) && !coral_wall_fan_survives(server, state, pos) {
        return BlockState::AIR;
    }
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), crate::fluid::FluidKind::WATER);
        server.schedule_fluid_tick(pos, crate::fluid::FluidKind::WATER, delay);
    }
    // `CoralWallFanBlock.updateShape` (CoralWallFanBlock) re-arms the die tick; the dead fans
    // (`BaseCoralWallFanBlock` only) have no such tick.
    if is_live_coral_wall_fan(state.block().name()) {
        coral_schedule_die(server, pos, state);
    }
    state
}

/// `CoralWallFanBlock.tick` (`CoralWallFanBlock`): out of water the fan becomes its dead variant, keeping
/// FACING, with WATERLOGGED off (flag 2, no drops).
pub fn coral_wall_fan_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if coral_plant_in_water(server, state, pos) {
        return;
    }
    if let Some(dead) = Block::from_name(&dead_coral_name(state.block().name())) {
        let facing = prop(state, "facing").unwrap_or("north");
        server.set_block(pos, set(set(dead.default_state(), "waterlogged", "false"), "facing", facing), 2);
    }
}

/// `CoralBlock.updateShape` (`CoralBlock`): every shape update
/// re-arms the die tick; the state itself never changes inline.
pub fn coral_block_shape(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if !coral_block_in_water(server, pos) {
        let delay = coral_die_delay(server);
        schedule_tick(server, pos, state.block(), delay);
    }
    state
}

/// `CoralBlock.getStateForPlacement` (`CoralBlock`) — the
/// placement-time arm of the same schedule (vanilla hooks
/// `getStateForPlacement`; the port schedules from `set_placed_by`).
pub fn coral_block_placed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if !coral_block_in_water(server, pos) {
        let delay = coral_die_delay(server);
        schedule_tick(server, pos, state.block(), delay);
    }
}

/// `CoralBlock.tick` (`CoralBlock`): out of water the block
/// becomes its dead variant (flag 2, no drops).
pub fn coral_block_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if coral_block_in_water(server, pos) {
        return;
    }
    if let Some(dead) = Block::from_name(&dead_coral_name(state.block().name())) {
        server.set_block(pos, dead.default_state(), 2);
    }
}

// ---------------------------------------------------------------------------
// `CocoaBlock` (CocoaBlock)
// ---------------------------------------------------------------------------

/// `CocoaBlock.canSurvive` (`CocoaBlock`): the cell in the
/// FACING direction must be `#supports_cocoa` (jungle logs).
pub fn cocoa_survives(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    mc_data::tags::block_contains("minecraft:supports_cocoa", at(server, offset(pos, facing)).block().0)
}

/// `CocoaBlock.updateShape` (`CocoaBlock`): losing the FACING
/// support pops the pod inline (no scheduled tick — the `super` tail is
/// the identity state).
pub fn cocoa_shape(
    server: &impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
) -> BlockState {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    if dir_to_neighbor == facing && !cocoa_survives(server, pos, state) {
        BlockState::AIR
    } else {
        state
    }
}

/// `CocoaBlock.randomTick` (`CocoaBlock`): a 1/5 roll grows
/// one `AGE` step (`MAX_AGE` 2) with flag 2. `isRandomlyTicking`
/// (`age < 2`) is the per-state `physics().randomly_ticking`
/// data flag.
pub fn cocoa_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if level_next_int(server, 5) != 0 {
        return;
    }
    let age = prop(state, "age").and_then(|a| a.parse::<u32>().ok()).unwrap_or(0);
    if age < 2 {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
    }
}

// ---------------------------------------------------------------------------
// `ComposterBlock` (ComposterBlock)
// ---------------------------------------------------------------------------

/// `Compostable` (`DataComponents.COMPOSTABLE`, `Compostable`): the `layers` provider of an
/// item's `minecraft:compostable` component (`items.json`), a `minecraft:compostable/*` context
/// int provider (`ContextIntProviders`). `None` for an item without the component. 26.3
/// reads the component in place of the 26.2 bootstrap chance table (parked `.vanilla-26.2`).
pub fn compostable_layers(item_name: &str) -> Option<mc_loot::NumberProvider> {
    let item = mc_data::item::Item::from_name(item_name)?;
    let Ok(mc_nbt::Tag::Compound(c)) = mc_nbt::snbt::parse(item.components_snbt()?) else { return None };
    let Some(mc_nbt::Tag::Compound(compostable)) = c.get("minecraft:compostable") else { return None };
    let id = compostable.get_str("layers")?;
    mc_loot::parse_context_provider(&serde_json::Value::String(id.to_owned())).ok()
}

/// `ComposterBlock.LEVEL` (`BlockStateProperties.LEVEL_COMPOSTER`, 0-8).
pub fn composter_level(state: BlockState) -> u32 {
    prop(state, "level").and_then(|l| l.parse().ok()).unwrap_or(0)
}

/// `ComposterBlock.addLayer` (`ComposterBlock`): `layersToAdd` is the item's
/// `layers` provider evaluated against the pre-insert state, so `match_block` `level=0` yields 1
/// (`ContextIntProviders`). A positive count writes `clamp(LEVEL + layers, 0, 7)`
/// with flag 3 and schedules the READY tick (20) at level 7. Zero leaves the state unchanged.
pub fn composter_add_item(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    layers: &mc_loot::NumberProvider,
    source: Option<i32>,
) -> BlockState {
    // `addLayer` builds its context with `create(Optional.empty())` (`ComposterBlock`): the level random.
    let layers_to_add = crate::access::with_loot_stream(server, None, |rng| {
        mc_loot::number_get_int_for_block_state(layers, state, rng)
    });
    if layers_to_add <= 0 {
        return state;
    }
    let new_level = (composter_level(state) as i32 + layers_to_add).clamp(0, 7) as u32;
    let new_state = set(state, "level", &new_level.to_string());
    server.set_block(pos, new_state, 3);
    // `level.gameEvent(GameEvent.BLOCK_CHANGE, pos, GameEvent.Context.of(sourceEntity, newState))` (`ComposterBlock`).
    server.game_event_at(crate::game_event::GameEvent::BLOCK_CHANGE, pos, crate::game_event::GameEventCtx::of(source, Some(new_state)));
    if new_level == 7 {
        schedule_tick(server, pos, state.block(), 20);
    }
    new_state
}

/// `ComposterBlock.empty` (`ComposterBlock`): `LEVEL = 0` with `setBlockAndUpdate`, then the `BLOCK_CHANGE`
/// game event with the new state and the source entity.
fn composter_empty(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, source: Option<i32>) -> BlockState {
    let new_state = set(state, "level", "0");
    server.set_block(pos, new_state, 3);
    server.game_event_at(crate::game_event::GameEvent::BLOCK_CHANGE, pos, crate::game_event::GameEventCtx::of(source, Some(new_state)));
    new_state
}

/// `ComposterBlock.extractProduce` (`ComposterBlock`): the bone
/// meal pop position `atLowerCornerWithOffset(pos, 0.5, 1.01, 0.5)
/// .offsetRandomXZ(random, 0.7F)` (`Vec3.offsetRandomXZ`), drawn
/// before the caller spawns the stack and empties the composter. The server
/// owns the fractional-position spawn (`gameplay::entities::spawn_item_entity`).
pub fn composter_produce_pos(server: &mut impl LevelAccess, pos: BlockPos) -> mc_data::math::Vec3 {
    let ox = (level_next_f32(server) - 0.5) * 0.7;
    let oz = (level_next_f32(server) - 0.5) * 0.7;
    mc_data::math::Vec3::new(pos.x as f64 + 0.5 + ox as f64, pos.y as f64 + 1.01, pos.z as f64 + 0.5 + oz as f64)
}

/// The empty half of `ComposterBlock.extractProduce` (`ComposterBlock:
/// 306-308`): `COMPOSTER_EMPTY` at the block (`BLOCKS`, 1.0, 1.0) after
/// `empty()` wrote `LEVEL = 0`.
pub fn composter_extract_produce(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, source: Option<i32>) -> BlockState {
    let emptied = composter_empty(server, pos, state, source);
    server.broadcast_sound_at(pos, "minecraft:block.composter.empty", 1.0, 1.0);
    emptied
}

/// `OutputContainer.setChanged` → `ComposterBlock.empty(null, state, level, pos)` (`ComposterBlock`): a hopper
/// that takes the bone meal out empties the composter with no sound (the sound belongs to `extractProduce`).
pub fn composter_output_emptied(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> BlockState {
    composter_empty(server, pos, state, None)
}

/// `ComposterBlock.tick` (`ComposterBlock`): the READY hop at
/// level 7 (`state.cycle(LEVEL)` → 8, flag 3) and its sound.
pub fn composter_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if composter_level(state) == 7 {
        server.set_block(pos, set(state, "level", "8"), 3);
        server.broadcast_sound_at(pos, "minecraft:block.composter.ready", 1.0, 1.0);
    }
}

// ---------------------------------------------------------------------------
// `FrostedIceBlock` (`FrostedIceBlock`)
// over `IceBlock` (`IceBlock`)
// ---------------------------------------------------------------------------

/// `FrostedIceBlock.MAX_AGE` (`FrostedIceBlock`) — the `AGE_3`
/// ladder (`getMaxAge` is the base `CropBlock`-style constant, 3 here).
const FROSTED_ICE_MAX_AGE: i32 = 3;

/// `IceBlock.meltsInto()` (`IceBlock`) = `Blocks.WATER`, and
/// `IceBlock.melt` (`IceBlock`), the path shared by the random
/// tick (`IceBlock`) and `FrostedIceBlock.slightlyMelt` /
/// `neighborChanged` (`FrostedIceBlock`): a `water_evaporates`
/// dimension removes the block outright; everyone else gets water
/// (`setBlockAndUpdate`), the `neighborChanged` pulse, and a `BLOCK_DESTROY`
/// game event carrying the melted state (`IceBlock`,
/// `GameEvent.Context.of(state)`).
fn ice_melt(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let evaporates = server
        .fluid_rules_at(pos)
        .map_or_else(|| server.dimension_spec().water_evaporates, |r| r.evaporate_water);
    if evaporates {
        server.set_block(pos, BlockState::AIR, 0);
        return;
    }
    if let Some(water) = Block::from_name("minecraft:water") {
        server.set_block(pos, water.default_state(), crate::update::flags::UPDATE_ALL);
    }
    server.game_event_at(
        crate::game_event::GameEvent::BLOCK_DESTROY,
        pos,
        crate::game_event::GameEventCtx::of(None, Some(state)),
    );
}

/// The melt branch of `IceBlock.playerDestroy` (`IceBlock`):
/// plain `setBlockAndUpdate(pos, meltsInto())`, with no game event.
fn ice_set_water(server: &mut impl LevelAccess, pos: BlockPos) {
    if let Some(water) = Block::from_name("minecraft:water") {
        server.set_block(pos, water.default_state(), crate::update::flags::UPDATE_ALL);
    }
}

/// `IceBlock.randomTick` (`IceBlock`): `level.getBrightness(
/// LightLayer.BLOCK, pos) > 11 - state.getLightDampening()` melts the block.
/// Block light only, so ice under open sky never melts from daylight.
pub fn ice_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if block_light(server, pos) > 11 - state.physics().light_dampening as i32 {
        ice_melt(server, pos, state);
    }
}

/// `SnowLayerBlock.randomTick` (`SnowLayerBlock`): block light
/// above 11 drops the layers (`dropResources`), removes the cell
/// (`removeBlock(pos, false)`, flag 3) and emits `BLOCK_DESTROY` with the
/// snow state (`SnowLayerBlock`). Snow is never waterlogged, so the
/// cell's legacy fluid state is air.
pub fn snow_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if block_light(server, pos) > 11 {
        crate::update::drop_block_resources(server, pos, state, None);
        server.set_block(pos, BlockState::AIR, crate::update::flags::UPDATE_ALL);
        server.game_event_at(
            crate::game_event::GameEvent::BLOCK_DESTROY,
            pos,
            crate::game_event::GameEventCtx::of(None, Some(state)),
        );
    }
}

/// `IceBlock.playerDestroy` (`IceBlock`), run once the block is
/// gone: unless the tool has silk touch (`#prevents_ice_melting`,
/// `EnchantmentTags.PREVENTS_ICE_MELTING`), a `water_evaporates` dimension
/// removes the cell, and otherwise the cell melts into water when the block
/// below is in `#ice_melts_when_destroyed_above` or is a liquid.
pub fn ice_player_destroy(server: &mut impl LevelAccess, pos: BlockPos, silk_touch: bool) {
    if silk_touch {
        return;
    }
    let evaporates = server
        .fluid_rules_at(pos)
        .map_or_else(|| server.dimension_spec().water_evaporates, |r| r.evaporate_water);
    if evaporates {
        server.set_block(pos, BlockState::AIR, 0);
        return;
    }
    let below_state = at(server, BlockPos::new(pos.x, pos.y - 1, pos.z));
    // `IceBlock`: `belowState.is(ICE_MELTS_WHEN_DESTROYED_ABOVE)`
    // or `belowState.liquid()`.
    if below_state.block().is_in_tag("minecraft:ice_melts_when_destroyed_above") || below_state.physics().liquid {
        ice_set_water(server, pos);
    }
}

/// `FrostedIceBlock.slightlyMelt` (`FrostedIceBlock`): age <
/// `MAX_AGE` bumps `AGE` with flag 2 and answers "still frosted"; at max age
/// the ice melts (`IceBlock.melt`) and answers "it is gone", which is what
/// tells [`frosted_ice_tick`] to stop and reschedule rather than spread.
fn frosted_ice_slightly_melt(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    let age = prop(state, "age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    if age < FROSTED_ICE_MAX_AGE {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
        false
    } else {
        ice_melt(server, pos, state);
        true
    }
}

/// `FrostedIceBlock.fewerNeigboursThan` (`FrostedIceBlock`):
/// the count of the six neighbours that are also frosted ice, bailing out
/// as soon as it reaches `limit` (so "fewer than 2" and "fewer than 4" share
/// one scan, and the answer is `count < limit`).
fn frosted_ice_fewer_neighbours_than(server: &impl crate::access::ShapeContext, pos: BlockPos, limit: i32) -> bool {
    let me = server.get_block(pos).block().name();
    let mut result = 0;
    for d in dir::ALL {
        if at(server, offset(pos, d)).block().name() == me {
            result += 1;
            if result >= limit {
                return false;
            }
        }
    }
    true
}

/// `FrostedIceBlock.onPlace` (`FrostedIceBlock`) — every write
/// arms the first melt tick, `Mth.nextInt(level.getRandom(), 60, 120)`.
pub fn frosted_ice_on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let delay = 60 + level_next_int(server, 61);
    schedule_tick(server, pos, state.block(), delay);
}

/// `FrostedIceBlock.tick` (`FrostedIceBlock`): a 1-in-3 roll or a
/// sparse neighbourhood opens the melt branch, which ages the ice one step
/// (or melts it at max age) and pushes delay-`20..=40` ticks onto the
/// frosted neighbours it just aged; anything else reschedules this cell.
///
/// The brightness gate is `> 11 - AGE - getLightDampening()`; the END reads
/// the block-light layer only, every other dimension the max local raw
/// brightness.
pub fn frosted_ice_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let age = prop(state, "age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    if level_next_int(server, 3) == 0 || frosted_ice_fewer_neighbours_than(server, pos, 4) {
        let dim = server.dimension();
        let brightness = if dim.namespace == "minecraft" && dim.path == "the_end" {
            block_light(server, pos)
        } else {
            max_local_raw_brightness(server, pos)
        };
        let damp = state.physics().light_dampening as i32;
        if brightness > 11 - age - damp && frosted_ice_slightly_melt(server, pos, state) {
            for d in dir::ALL {
                let np = offset(pos, d);
                let neighbour = server.get_block(np);
                if neighbour.block().name() == state.block().name()
                    && !frosted_ice_slightly_melt(server, np, neighbour)
                {
                    let delay = 20 + level_next_int(server, 21);
                    schedule_tick(server, np, neighbour.block(), delay);
                }
            }
            return;
        }
    }
    let delay = 20 + level_next_int(server, 21);
    schedule_tick(server, pos, state.block(), delay);
}

/// `FrostedIceBlock.neighborChanged` (`FrostedIceBlock`): a
/// frosted-ice neighbour whose own update leaves this cell with fewer than
/// two frosted neighbours melts it at once (`super.neighborChanged` is the
/// `BlockBehaviour` no-op).
pub fn frosted_ice_neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos) {
    if frosted_ice_fewer_neighbours_than(server, pos, 2) {
        ice_melt(server, pos, at(server, pos));
    }
}

/// `BrittleIceBlock.stepOn` (`BrittleIceBlock`): the pure gates in
/// `step_on::try_step_on_pure` already kept out careful, non-living
/// and `#does_not_break_brittle_ice` steppers. A cracking step ages
/// the cell one `AGE` step (the shared `AGE_3` ladder, flag 2); at
/// max age the ice melts through the same `IceBlock.melt` path
/// frosted ice uses ([`ice_melt`]).
pub fn brittle_ice_step_on(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let age = prop(state, "age").and_then(|a| a.parse::<i32>().ok()).unwrap_or(0);
    if age < FROSTED_ICE_MAX_AGE {
        server.set_block(pos, set(state, "age", &(age + 1).to_string()), 2);
    } else {
        ice_melt(server, pos, state);
    }
}

/// `HoneycombItem.WAXABLES` (`HoneycombItem`): the 15
/// `WeatheringCopperCollection`s (`WeatheringCopper`) with
/// `zipUnwaxedWaxed` (`WeatheringCopperCollection`) pairing
/// each unwaxed oxidation stage to its same-stage waxed block. The
/// `copper_block` family alone breaks the `"" | exposed_ | weathered_ |
/// oxidized_` prefix rule (`WeatheringCopperCollection`):
/// `copper_block`/`exposed_copper`/`weathered_copper`/`oxidized_copper`.
pub const WAXABLES: &[(&str, &str)] = &[
    // COPPER_BLOCK.
    ("minecraft:copper_block", "minecraft:waxed_copper_block"),
    ("minecraft:exposed_copper", "minecraft:waxed_exposed_copper"),
    ("minecraft:weathered_copper", "minecraft:waxed_weathered_copper"),
    ("minecraft:oxidized_copper", "minecraft:waxed_oxidized_copper"),
    // CUT_COPPER.
    ("minecraft:cut_copper", "minecraft:waxed_cut_copper"),
    ("minecraft:exposed_cut_copper", "minecraft:waxed_exposed_cut_copper"),
    ("minecraft:weathered_cut_copper", "minecraft:waxed_weathered_cut_copper"),
    ("minecraft:oxidized_cut_copper", "minecraft:waxed_oxidized_cut_copper"),
    // CHISELED_COPPER.
    ("minecraft:chiseled_copper", "minecraft:waxed_chiseled_copper"),
    ("minecraft:exposed_chiseled_copper", "minecraft:waxed_exposed_chiseled_copper"),
    ("minecraft:weathered_chiseled_copper", "minecraft:waxed_weathered_chiseled_copper"),
    ("minecraft:oxidized_chiseled_copper", "minecraft:waxed_oxidized_chiseled_copper"),
    // CUT_COPPER_SLAB.
    ("minecraft:cut_copper_slab", "minecraft:waxed_cut_copper_slab"),
    ("minecraft:exposed_cut_copper_slab", "minecraft:waxed_exposed_cut_copper_slab"),
    ("minecraft:weathered_cut_copper_slab", "minecraft:waxed_weathered_cut_copper_slab"),
    ("minecraft:oxidized_cut_copper_slab", "minecraft:waxed_oxidized_cut_copper_slab"),
    // CUT_COPPER_STAIRS.
    ("minecraft:cut_copper_stairs", "minecraft:waxed_cut_copper_stairs"),
    ("minecraft:exposed_cut_copper_stairs", "minecraft:waxed_exposed_cut_copper_stairs"),
    ("minecraft:weathered_cut_copper_stairs", "minecraft:waxed_weathered_cut_copper_stairs"),
    ("minecraft:oxidized_cut_copper_stairs", "minecraft:waxed_oxidized_cut_copper_stairs"),
    // COPPER_DOOR.
    ("minecraft:copper_door", "minecraft:waxed_copper_door"),
    ("minecraft:exposed_copper_door", "minecraft:waxed_exposed_copper_door"),
    ("minecraft:weathered_copper_door", "minecraft:waxed_weathered_copper_door"),
    ("minecraft:oxidized_copper_door", "minecraft:waxed_oxidized_copper_door"),
    // COPPER_TRAPDOOR.
    ("minecraft:copper_trapdoor", "minecraft:waxed_copper_trapdoor"),
    ("minecraft:exposed_copper_trapdoor", "minecraft:waxed_exposed_copper_trapdoor"),
    ("minecraft:weathered_copper_trapdoor", "minecraft:waxed_weathered_copper_trapdoor"),
    ("minecraft:oxidized_copper_trapdoor", "minecraft:waxed_oxidized_copper_trapdoor"),
    // COPPER_BARS.
    ("minecraft:copper_bars", "minecraft:waxed_copper_bars"),
    ("minecraft:exposed_copper_bars", "minecraft:waxed_exposed_copper_bars"),
    ("minecraft:weathered_copper_bars", "minecraft:waxed_weathered_copper_bars"),
    ("minecraft:oxidized_copper_bars", "minecraft:waxed_oxidized_copper_bars"),
    // COPPER_GRATE.
    ("minecraft:copper_grate", "minecraft:waxed_copper_grate"),
    ("minecraft:exposed_copper_grate", "minecraft:waxed_exposed_copper_grate"),
    ("minecraft:weathered_copper_grate", "minecraft:waxed_weathered_copper_grate"),
    ("minecraft:oxidized_copper_grate", "minecraft:waxed_oxidized_copper_grate"),
    // COPPER_BULB.
    ("minecraft:copper_bulb", "minecraft:waxed_copper_bulb"),
    ("minecraft:exposed_copper_bulb", "minecraft:waxed_exposed_copper_bulb"),
    ("minecraft:weathered_copper_bulb", "minecraft:waxed_weathered_copper_bulb"),
    ("minecraft:oxidized_copper_bulb", "minecraft:waxed_oxidized_copper_bulb"),
    // COPPER_CHEST.
    ("minecraft:copper_chest", "minecraft:waxed_copper_chest"),
    ("minecraft:exposed_copper_chest", "minecraft:waxed_exposed_copper_chest"),
    ("minecraft:weathered_copper_chest", "minecraft:waxed_weathered_copper_chest"),
    ("minecraft:oxidized_copper_chest", "minecraft:waxed_oxidized_copper_chest"),
    // COPPER_GOLEM_STATUE.
    ("minecraft:copper_golem_statue", "minecraft:waxed_copper_golem_statue"),
    ("minecraft:exposed_copper_golem_statue", "minecraft:waxed_exposed_copper_golem_statue"),
    ("minecraft:weathered_copper_golem_statue", "minecraft:waxed_weathered_copper_golem_statue"),
    ("minecraft:oxidized_copper_golem_statue", "minecraft:waxed_oxidized_copper_golem_statue"),
    // LIGHTNING_ROD.
    ("minecraft:lightning_rod", "minecraft:waxed_lightning_rod"),
    ("minecraft:exposed_lightning_rod", "minecraft:waxed_exposed_lightning_rod"),
    ("minecraft:weathered_lightning_rod", "minecraft:waxed_weathered_lightning_rod"),
    ("minecraft:oxidized_lightning_rod", "minecraft:waxed_oxidized_lightning_rod"),
    // COPPER_LANTERN.
    ("minecraft:copper_lantern", "minecraft:waxed_copper_lantern"),
    ("minecraft:exposed_copper_lantern", "minecraft:waxed_exposed_copper_lantern"),
    ("minecraft:weathered_copper_lantern", "minecraft:waxed_weathered_copper_lantern"),
    ("minecraft:oxidized_copper_lantern", "minecraft:waxed_oxidized_copper_lantern"),
    // COPPER_CHAIN.
    ("minecraft:copper_chain", "minecraft:waxed_copper_chain"),
    ("minecraft:exposed_copper_chain", "minecraft:waxed_exposed_copper_chain"),
    ("minecraft:weathered_copper_chain", "minecraft:waxed_weathered_copper_chain"),
    ("minecraft:oxidized_copper_chain", "minecraft:waxed_oxidized_copper_chain"),
];

// ---------------------------------------------------------------------------
// `ChestBlock` family: plain and trapped chests and the copper chests
// (ChestBlock, CopperChestBlock,
// WeatheringCopperChestBlock), with the `ChangeOverTimeBlock` oxidation
// tick (ChangeOverTimeBlock) they share with the `WeatheringCopper` blocks.
// ---------------------------------------------------------------------------

/// The copper chest family as `(WeatherState ordinal, waxed)`: the unwaxed
/// rows are `WeatheringCopperChestBlock`, the waxed rows `CopperChestBlock`
/// (`WeatheringCopper`, `WeatheringCopper.WeatherState`).
pub fn copper_chest_stage(name: &str) -> Option<(u8, bool)> {
    let bare = name.strip_prefix("minecraft:")?;
    let (waxed, bare) = match bare.strip_prefix("waxed_") {
        Some(rest) => (true, rest),
        None => (false, bare),
    };
    let stage = match bare {
        "copper_chest" => 0,
        "exposed_copper_chest" => 1,
        "weathered_copper_chest" => 2,
        "oxidized_copper_chest" => 3,
        _ => return None,
    };
    Some((stage, waxed))
}

/// The copper chest block for `stage` (0..=3) and `waxed`.
fn copper_chest_name(stage: u8, waxed: bool) -> &'static str {
    match (stage, waxed) {
        (0, false) => "minecraft:copper_chest",
        (1, false) => "minecraft:exposed_copper_chest",
        (2, false) => "minecraft:weathered_copper_chest",
        (3, false) => "minecraft:oxidized_copper_chest",
        (0, true) => "minecraft:waxed_copper_chest",
        (1, true) => "minecraft:waxed_exposed_copper_chest",
        (2, true) => "minecraft:waxed_weathered_copper_chest",
        _ => "minecraft:waxed_oxidized_copper_chest",
    }
}

/// The `ChestBlock` subclasses: plain, trapped and the copper chests.
pub fn is_chest_family(name: &str) -> bool {
    matches!(name, "minecraft:chest" | "minecraft:trapped_chest") || copper_chest_stage(name).is_some()
}

/// `Block.withPropertiesOf` over the chest properties (`facing`, `type`,
/// `waterlogged`): `target` carrying `src`'s values for those keys.
fn chest_with_props(target: BlockState, src: BlockState) -> BlockState {
    let mut out = target;
    for key in ["facing", "type", "waterlogged"] {
        if let Some(v) = prop(src, key) {
            out = set(out, key, v);
        }
    }
    out
}

/// `ChestBlock.chestCanConnectTo` (`ChestBlock`): a plain chest
/// pairs with its own block. `CopperChestBlock.chestCanConnectTo`
/// (`CopperChestBlock`) takes any `#copper_chests` block that has a
/// `type` property.
fn chest_can_connect_to(me: Block, other: BlockState) -> bool {
    if copper_chest_stage(me.name()).is_some() {
        mc_data::tags::block_contains("minecraft:copper_chests", other.block().0) && other.property("type").is_some()
    } else {
        other.block() == me
    }
}

/// `ChestBlock.getConnectedDirection` (`ChestBlock`): a LEFT half
/// pairs to the clockwise side of its facing, the other types to the
/// counter-clockwise side.
pub fn chest_connected_dir(state: BlockState) -> u8 {
    let facing = prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    if prop(state, "type") == Some("left") {
        dir::clockwise(facing)
    } else {
        dir::counter_clockwise(facing)
    }
}

/// `ChestBlock.candidatePartnerFacing` (`ChestBlock`): the facing
/// of the single, connectable chest beside `pos` in direction `d`.
fn candidate_partner_facing(server: &impl crate::access::ShapeContext, me: Block, pos: BlockPos, d: u8) -> Option<u8> {
    let st = at(server, offset(pos, d));
    if chest_can_connect_to(me, st) && prop(st, "type") == Some("single") {
        prop(st, "facing").and_then(dir::from_name)
    } else {
        None
    }
}

/// `ChestBlock.getChestType` (`ChestBlock`).
fn chest_type_at(server: &impl crate::access::ShapeContext, me: Block, pos: BlockPos, facing: u8) -> &'static str {
    if Some(facing) == candidate_partner_facing(server, me, pos, dir::clockwise(facing)) {
        "left"
    } else if Some(facing) == candidate_partner_facing(server, me, pos, dir::counter_clockwise(facing)) {
        "right"
    } else {
        "single"
    }
}

/// `ChestBlock.getStateForPlacement` (`ChestBlock`) for `me` already carrying the
/// player facing (`getHorizontalDirection().getOpposite()`). A sneaking player on a horizontal
/// face pairs with a single chest beside the clicked cell (`candidatePartnerFacing` on the
/// opposite of the clicked face): that chest's facing wins, and the type follows
/// from it. Otherwise the type comes from the neighbouring singles. `pos` is the
/// placement cell (`context.getClickedPos()` on a `BlockPlaceContext`). Waterlogging is the
/// caller's.
pub fn chest_place(
    server: &impl LevelAccess,
    me: BlockState,
    pos: BlockPos,
    clicked_face: u8,
    secondary_use: bool,
) -> BlockState {
    let mut facing = prop(me, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH);
    let mut ty = "single";
    if dir::is_horizontal(clicked_face) && secondary_use {
        if let Some(partner) = candidate_partner_facing(server, me.block(), pos, dir::opposite(clicked_face)) {
            if dir::axis(partner) != dir::axis(clicked_face) {
                facing = partner;
                ty = if dir::counter_clockwise(facing) == dir::opposite(clicked_face) { "right" } else { "left" };
            }
        }
    }
    if ty == "single" && !secondary_use {
        ty = chest_type_at(server, me.block(), pos, facing);
    }
    set(set(me, "facing", dir::name(facing)), "type", ty)
}

/// `CopperChestBlock.getLeastOxidizedChestOfConnectedBlocks`
/// (`CopperChestBlock`): a paired copper chest takes the less
/// oxidized stage of its two halves. When the waxed flags differ both halves
/// are unwaxed first (`unwaxBlock`).
pub fn copper_chest_least_oxidized(server: &impl LevelAccess, state: BlockState, pos: BlockPos) -> BlockState {
    let Some((stage, waxed)) = copper_chest_stage(state.block().name()) else {
        return state;
    };
    if prop(state, "type") == Some("single") {
        return state;
    }
    let other = at(server, offset(pos, chest_connected_dir(state)));
    let Some((other_stage, other_waxed)) = copper_chest_stage(other.block().name()) else {
        return state;
    };
    let (waxed, other_waxed) = if waxed != other_waxed { (false, false) } else { (waxed, other_waxed) };
    let (stage, waxed) = if stage <= other_stage { (stage, waxed) } else { (other_stage, other_waxed) };
    chest_with_props(named_default(copper_chest_name(stage, waxed)), state)
}

/// The `COPPER_TO_COPPER_CHEST_MAPPING` key set (`CopperChestBlock:
/// 45-49`): the eight `COPPER_BLOCK` family rows as `(WeatherState, waxed)`.
/// Every other block of the `#copper` tag is not a key (the caller falls
/// back to plain `copper_chest`).
fn copper_block_family_stage(name: &str) -> Option<(u8, bool)> {
    let bare = name.strip_prefix("minecraft:")?;
    let (waxed, bare) = match bare.strip_prefix("waxed_") {
        Some(rest) => (true, rest),
        None => (false, bare),
    };
    let stage = match bare {
        "copper_block" => 0,
        "exposed_copper" => 1,
        "weathered_copper" => 2,
        "oxidized_copper" => 3,
        _ => return None,
    };
    Some((stage, waxed))
}

/// `CopperChestBlock.getFromCopperBlock` (`CopperChestBlock`):
/// the copper chest for `copper`'s oxidation stage and waxedness
/// (`COPPER_TO_COPPER_CHEST_MAPPING`; blocks outside the
/// `COPPER_BLOCK` weather family fall back to plain `copper_chest`,
/// ), with the chest `type` resolved against the neighbours
/// (`getChestType`, `ChestBlock`) and the pair taking the less
/// oxidized stage (`getLeastOxidizedChestOfConnectedBlocks`).
pub fn copper_chest_from_copper_block(
    server: &impl LevelAccess,
    copper: Block,
    facing: u8,
    pos: BlockPos,
) -> BlockState {
    let (stage, waxed) = copper_block_family_stage(copper.name()).unwrap_or((0, false));
    let me = named_default(copper_chest_name(stage, waxed));
    let chest_type = chest_type_at(server, me.block(), pos, facing);
    let state = set(set(me, "facing", dir::name(facing)), "type", chest_type);
    copper_chest_least_oxidized(server, state, pos)
}

/// `ChestBlock.updateShape` (`ChestBlock`) with
/// `CopperChestBlock.updateShape` (`CopperChestBlock`): a single
/// chest beside a connectable single neighbour facing the same way pairs with
/// it; a paired half whose partner side is gone goes SINGLE; a copper half
/// takes its partner's block when the partner sits on its connected side.
pub fn chest_update_shape(me: Block, state: BlockState, dir_to_neighbour: u8, neighbour: BlockState) -> BlockState {
    let mut out = state;
    if chest_can_connect_to(me, neighbour) && dir::is_horizontal(dir_to_neighbour) {
        let nty = prop(neighbour, "type").unwrap_or("single");
        if prop(state, "type") == Some("single")
            && nty != "single"
            && prop(state, "facing") == prop(neighbour, "facing")
            && chest_connected_dir(neighbour) == dir::opposite(dir_to_neighbour)
        {
            out = set(out, "type", if nty == "left" { "right" } else { "left" });
        }
    } else if chest_connected_dir(state) == dir_to_neighbour {
        out = set(out, "type", "single");
    }
    if copper_chest_stage(me.name()).is_some()
        && chest_can_connect_to(me, neighbour)
        && prop(out, "type") != Some("single")
        && chest_connected_dir(out) == dir_to_neighbour
    {
        return chest_with_props(neighbour.block().default_state(), out);
    }
    out
}

/// The `WeatheringCopper` stage of an unwaxed weathering block: the
/// `WeatheringCopperCollection` rows of [`WAXABLES`] by name prefix
/// (`WeatheringCopperCollection`). Waxed blocks are not
/// `ChangeOverTimeBlock`s, so they never count as neighbours.
pub fn weathering_stage_of(name: &str) -> Option<u8> {
    if !WAXABLES.iter().any(|(unwaxed, _)| *unwaxed == name) {
        return None;
    }
    let bare = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(if bare.starts_with("oxidized_") {
        3
    } else if bare.starts_with("weathered_") {
        2
    } else if bare.starts_with("exposed_") {
        1
    } else {
        0
    })
}

/// `WeatheringCopper.getPrevious(block)` by name (`WeatheringCopper`): the next less oxidized unwaxed block
/// of its collection. [`WAXABLES`] lists each collection's four stages in order, so the previous row is the one before.
pub fn weathering_previous_name(name: &str) -> Option<&'static str> {
    let index = WAXABLES.iter().position(|(unwaxed, _)| *unwaxed == name)?;
    (index % 4 != 0).then(|| WAXABLES[index - 1].0)
}

/// `WeatheringCopper.getFirst(block)` by name (`WeatheringCopper`): the unaffected block of its collection.
pub fn weathering_first_name(name: &str) -> Option<&'static str> {
    let index = WAXABLES.iter().position(|(unwaxed, _)| *unwaxed == name)?;
    Some(WAXABLES[index - index % 4].0)
}

/// `HoneycombItem.WAX_OFF_BY_BLOCK` by name (`HoneycombItem`): the unwaxed block of a waxed copper block.
pub fn wax_off_name(name: &str) -> Option<&'static str> {
    WAXABLES.iter().find(|(_, waxed)| *waxed == name).map(|(unwaxed, _)| *unwaxed)
}

/// `WeatheringCopperChestBlock.randomTick` (`WeatheringCopperChestBlock`)
/// over `ChangeOverTimeBlock.changeOverTime` (`ChangeOverTimeBlock`):
/// an unwaxed copper chest that is not the RIGHT half and has no chest menu
/// open rolls the once-a-day gate `0.05688889`; then a less oxidized neighbour
/// within Manhattan 4 blocks the step, otherwise the chance is
/// `((older+1)/(older+same+1))^2 * getChanceModifier` (0.75 unaffected, else 1).
/// The menu guard approximates `getEntitiesWithContainerOpen` by the pair's
/// cells (see [`LevelAccess::chest_open_at`]).
pub fn copper_chest_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some((stage, false)) = copper_chest_stage(state.block().name()) else {
        return;
    };
    if prop(state, "type") == Some("right") || server.chest_open_at(pos) {
        return;
    }
    if let Some(next) = weathering_next_stage(server, pos, stage) {
        if next <= 3 {
            let next = chest_with_props(named_default(copper_chest_name(next, false)), state);
            server.set_block(pos, next, 3);
        }
    }
}

/// `ChangeOverTimeBlock.getNextState`/`changeOverTime`
/// (`ChangeOverTimeBlock`) shared by the copper chests and the
/// copper lanterns: the once-a-day gate `0.05688889`; then a less oxidized
/// neighbour within Manhattan 4 blocks the step, otherwise the chance is
/// `((older+1)/(older+same+1))^2 * getChanceModifier` (0.75 unaffected, else
/// 1) rolls the step. Returns the next stage on success (`WeatheringCopper
/// .getNext`'s `withPropertiesOf` is the caller's).
fn weathering_next_stage(server: &mut impl LevelAccess, pos: BlockPos, stage: u8) -> Option<u8> {
    if level_next_f32(server) >= 0.05688889 {
        return None;
    }
    let (mut same, mut older) = (0u32, 0u32);
    for dx in -4i32..=4 {
        for dy in -4i32..=4 {
            for dz in -4i32..=4 {
                if (dx, dy, dz) == (0, 0, 0) || dx.abs() + dy.abs() + dz.abs() > 4 {
                    continue;
                }
                let p = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
                let Some(other) = weathering_stage_of(at(server, p).block().name()) else {
                    continue;
                };
                if other < stage {
                    return None;
                }
                if other > stage {
                    older += 1;
                } else {
                    same += 1;
                }
            }
        }
    }
    let chance = (older + 1) as f32 / (older + same + 1) as f32;
    let modifier = if stage == 0 { 0.75f32 } else { 1.0 };
    let actual = chance * chance * modifier;
    (level_next_f32(server) < actual).then_some(stage + 1)
}

/// The copper lantern family as `(WeatherState ordinal, waxed)`: the unwaxed
/// rows are `WeatheringLanternBlock`, the waxed rows plain `LanternBlock`
/// (`WeatheringCopper`, the COPPER_LANTERN rows of [`WAXABLES`]).
pub fn copper_lantern_stage(name: &str) -> Option<(u8, bool)> {
    let bare = name.strip_prefix("minecraft:")?;
    let (waxed, bare) = match bare.strip_prefix("waxed_") {
        Some(rest) => (true, rest),
        None => (false, bare),
    };
    let stage = match bare {
        "copper_lantern" => 0,
        "exposed_copper_lantern" => 1,
        "weathered_copper_lantern" => 2,
        "oxidized_copper_lantern" => 3,
        _ => return None,
    };
    Some((stage, waxed))
}

/// `WeatheringCopper.getNext` (`WeatheringCopper`) — the next-stage
/// block in the same collection. The [`WAXABLES`] rows are grouped four per
/// collection in stage order, so the successor is the next row's unwaxed
/// name while the stage ordinal ticks over.
fn weathering_next_name(name: &str) -> Option<&'static str> {
    let idx = WAXABLES.iter().position(|(unwaxed, _)| *unwaxed == name)?;
    if idx % 4 == 3 {
        return None;
    }
    Some(WAXABLES[idx + 1].0)
}

/// `ChangeOverTimeBlock.randomTick` (`ChangeOverTimeBlock`) for
/// the unwaxed `WeatheringCopper` families beyond the chests and lanterns
/// (`WeatheringCopper`: full copper, cut copper, chiseled
/// copper, the grates): the shared [`weathering_next_stage`] step writes
/// the successor with `withPropertiesOf` (`WeatheringCopper.getNext`).
/// `isRandomlyTicking` (`ChangeOverTimeBlock.isRandomlyTicking` — not fully
/// oxidized) is the per-state `randomly_ticking` data flag.
pub fn weathering_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    // `WeatheringCopperDoorBlock.randomTick` (`WeatheringCopperDoorBlock`): only the LOWER half is changed over
    // time; the upper half returns before `changeOverTime`, so it draws nothing.
    if prop(state, "half") == Some("upper") {
        return;
    }
    let Some(stage) = weathering_stage_of(state.block().name()) else { return };
    if stage >= 3 {
        return;
    }
    let Some(next_stage) = weathering_next_stage(server, pos, stage) else { return };
    let _ = next_stage;
    let Some(next_name) = weathering_next_name(state.block().name()) else { return };
    let Some(next_block) = Block::from_name(next_name) else { return };
    let next = crate::blocks::place::with_properties_of(state, next_block);
    server.set_block(pos, next, 3);
}

/// The copper lantern block for `stage` (0..=3) and `waxed`.
fn copper_lantern_name(stage: u8, waxed: bool) -> &'static str {
    match (stage, waxed) {
        (0, false) => "minecraft:copper_lantern",
        (1, false) => "minecraft:exposed_copper_lantern",
        (2, false) => "minecraft:weathered_copper_lantern",
        (3, false) => "minecraft:oxidized_copper_lantern",
        (0, true) => "minecraft:waxed_copper_lantern",
        (1, true) => "minecraft:waxed_exposed_copper_lantern",
        (2, true) => "minecraft:waxed_weathered_copper_lantern",
        _ => "minecraft:waxed_oxidized_copper_lantern",
    }
}

/// `WeatheringLanternBlock.randomTick` (`WeatheringLanternBlock`)
/// over `ChangeOverTimeBlock.changeOverTime` (`ChangeOverTimeBlock`):
/// the shared [`weathering_next_stage`] step written back with the lantern's
/// `hanging`/`waterlogged` (`WeatheringCopper.getNext`'s `withPropertiesOf`).
/// No chest holds — a lantern has no RIGHT half and no menu.
pub fn copper_lantern_random_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let Some((stage, false)) = copper_lantern_stage(state.block().name()) else {
        return;
    };
    // `isRandomlyTicking` (`WeatheringLanternBlock`) — only the
    // stages with a `getNext` target tick.
    if stage >= 3 {
        return;
    }
    if let Some(next) = weathering_next_stage(server, pos, stage) {
        if let Some(nb) = mc_data::block::Block::from_name(copper_lantern_name(next, false)) {
            let next = crate::blocks::place::with_properties_of(state, nb);
            server.set_block(pos, next, 3);
        }
    }
}

// ---------------------------------------------------------------------------
// `SpongeBlock` (`minecraft:sponge`) — water absorption.
// ---------------------------------------------------------------------------

/// `SpongeBlock`'s `BucketPickup`/plant arms of `removeWaterBreadthFirstSearch`
/// (`SpongeBlock`) for one BFS cell: `true` = `ACCEPT` (the cell
/// was drained and the search spreads through it), `false` = `SKIP`.
fn sponge_absorb_node(server: &mut impl LevelAccess, start: BlockPos, pos: BlockPos) -> bool {
    if pos == start {
        // The start node is always `ACCEPT` and never written.
        return true;
    }
    let state = at(server, pos);
    // `FluidState.is(FluidTags.WATER)`.
    if !is_water_fluid(server, pos) {
        return false;
    }
    let name = state.block().name();
    // `state.getBlock() instanceof BucketPickup`:
    if state.property("waterlogged") == Some("true") {
        // `SimpleWaterloggedBlock.pickupBlock` (`SimpleWaterloggedBlock`)
        // — un-waterlog, then the canSurvive re-check destroys it.
        let dry = set(state, "waterlogged", "false");
        server.set_block(pos, dry, 3);
        if !super::can_survive_state(server, dry, pos) {
            server.destroy_block(pos, true, None);
        }
        return true;
    }
    if name == "minecraft:bubble_column" {
        // `BubbleColumnBlock.pickupBlock` (`BubbleColumnBlock`).
        server.set_block(pos, BlockState::AIR, 11);
        return true;
    }
    if name == "minecraft:water" {
        if prop(state, "level") == Some("0") {
            // `LiquidBlock.pickupBlock` (`LiquidBlock`) — only
            // the source level returns a bucket.
            server.set_block(pos, BlockState::AIR, 11);
        } else {
            // The `instanceof LiquidBlock` arm (`SpongeBlock`).
            server.set_block(pos, BlockState::AIR, 3);
        }
        return true;
    }
    // The water-plant arm (`SpongeBlock`): drop the plant, then
    // clear the cell (`dropResources` + `setBlock(air, 3)` — no 2001 event).
    if matches!(
        name,
        "minecraft:kelp" | "minecraft:kelp_plant" | "minecraft:seagrass" | "minecraft:tall_seagrass"
    ) {
        crate::update::drop_block_resources_with_tool(server, pos, state, None, None);
        server.set_block(pos, BlockState::AIR, 3);
        return true;
    }
    false
}

/// `SpongeBlock.removeWaterBreadthFirstSearch` (`SpongeBlock`)
/// over `BlockPos.breadthFirstTraversal` (`BlockPos`): BFS from
/// `start`, `MAX_DEPTH` 6, `MAX_COUNT` 65 accepted nodes, spreading only
/// through `ACCEPT`ed cells (`SKIP` cells enqueue nothing). Returns the
/// accepted count.
fn sponge_remove_water_bfs(server: &mut impl LevelAccess, start: BlockPos) -> u32 {
    const MAX_DEPTH: u32 = 6;
    const MAX_COUNT: u32 = 65;
    // Direction.values(): DOWN, UP, NORTH, SOUTH, WEST, EAST.
    const NEIGHBORS: [(i32, i32, i32); 6] =
        [(0, -1, 0), (0, 1, 0), (0, 0, -1), (0, 0, 1), (-1, 0, 0), (1, 0, 0)];
    let mut visited: Vec<BlockPos> = Vec::new();
    let mut queue: std::collections::VecDeque<(BlockPos, u32)> = std::collections::VecDeque::new();
    queue.push_back((start, 0));
    let mut count = 0u32;
    while let Some((pos, depth)) = queue.pop_front() {
        if visited.contains(&pos) {
            continue;
        }
        visited.push(pos);
        if !sponge_absorb_node(server, start, pos) {
            continue;
        }
        count += 1;
        if count >= MAX_COUNT {
            return count;
        }
        if depth < MAX_DEPTH {
            for (dx, dy, dz) in NEIGHBORS {
                queue.push_back((BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz), depth + 1));
            }
        }
    }
    count
}

/// `SpongeBlock.tryAbsorbWater` (`SpongeBlock`): more than one
/// accepted node (the start always is) means water went away — the sponge
/// becomes a `wet_sponge` (flag 2) and plays `block.sponge.absorb`.
pub fn sponge_try_absorb(server: &mut impl LevelAccess, pos: BlockPos) {
    if sponge_remove_water_bfs(server, pos) > 1 {
        if let Some(wet) = Block::from_name("minecraft:wet_sponge") {
            server.set_block(pos, wet.default_state(), 2);
        }
        server.broadcast_sound_at(pos, "minecraft:block.sponge.absorb", 1.0, 1.0);
    }
}

// ---------------------------------------------------------------------------
// `WetSpongeBlock` (`minecraft:wet_sponge`) — evaporation on placement.
// ---------------------------------------------------------------------------

/// `WetSpongeBlock.onPlace` (`WetSpongeBlock`): where
/// `EnvironmentAttributes.WATER_EVAPORATES` is set (the nether dimension
/// type) a placed wet sponge dries at once — `setBlock(sponge, 3)`, steam
/// level event 2009 and `block.wet_sponge.dries` at pitch
/// `(1 + Level.getRandom().nextFloat() * 0.2) * 0.7`. `animateTick`
///  is client-side dripping particles and has no server half.
pub fn wet_sponge_on_place(server: &mut impl LevelAccess, pos: BlockPos) {
    let evaporates = server
        .fluid_rules_at(pos)
        .map_or_else(|| server.dimension_spec().water_evaporates, |r| r.evaporate_water);
    if !evaporates {
        return;
    }
    if let Some(dry) = Block::from_name("minecraft:sponge") {
        server.set_block(pos, dry.default_state(), 3);
    }
    server.broadcast_level_event_at(2009, pos, 0);
    let r = server.world_ticks_mut().random.next_float();
    server.broadcast_sound_at(pos, "minecraft:block.wet_sponge.dries", 1.0, (1.0 + r * 0.2) * 0.7);
}

/// `Block.handlePrecipitation` (`Block`, the no-op base) with the
/// two overrides that matter (`CauldronBlock`,
/// `LayeredCauldronBlock`).
///
/// `shouldHandlePrecipitation` draws exactly ONE `nextFloat` when the block
/// handles precipitation at all — and only for a cauldron, so the level's
/// random stream stays bit-exact for every other block.
pub fn handle_precipitation(
    server: &mut impl LevelAccess,
    pos: BlockPos,
    snow: bool,
) {
    let name = at(server, pos).block().name();
    let is_cauldron = name == "minecraft:cauldron";
    // Only the two layered cauldrons carry a `precipitationType`; `LavaCauldronBlock` inherits
    // the no-op `Block.handlePrecipitation` (`Block`) and draws no roll.
    let layered = name == "minecraft:water_cauldron" || name == "minecraft:powder_snow_cauldron";
    if !is_cauldron && !layered {
        return;
    }
    // `CauldronBlock.shouldHandlePrecipitation`: RAIN 0.05,
    // SNOW 0.1, one `nextFloat`.
    let roll = {
        let rng = &mut server.world_ticks_mut().random;
        rng.next_float()
    };
    let threshold = if snow { 0.1 } else { 0.05 };
    if !(roll < threshold) {
        return;
    }
    if is_cauldron {
        // `CauldronBlock.handlePrecipitation`: a plain cauldron
        // becomes a full water (rain) or powder-snow (snow) cauldron.
        let target = if snow {
            "minecraft:powder_snow_cauldron"
        } else {
            "minecraft:water_cauldron"
        };
        if let Some(block) = Block::from_name(target) {
            server.set_block(pos, block.default_state(), crate::update::flags::UPDATE_ALL);
        }
        return;
    }
    // `LayeredCauldronBlock.handlePrecipitation`: the layer of a
    // matching cauldron rises, capped at 3.
    let state = at(server, pos);
    let level = state.property("level").and_then(|l| l.parse::<i32>().ok()).unwrap_or(1);
    if level >= 3 {
        return;
    }
    // The precipitation type must match the cauldron's own.
    let matches = (snow && name == "minecraft:powder_snow_cauldron") || (!snow && name == "minecraft:water_cauldron");
    if !matches {
        return;
    }
    if let Some(new_state) = state.with_property("level", &(level + 1).to_string()) {
        server.set_block(pos, new_state, crate::update::flags::UPDATE_ALL);
    }
}

#[cfg(test)]
mod plate_button_signal_tests {
    use super::*;

    /// `WeightedPressurePlateBlock.getSignalStrength` (`WeightedPressurePlateBlock`):
    /// `int count = Math.min(getEntityCount(...), this.maxWeight); if (count > 0) { float percent =
    /// (float)Math.min(this.maxWeight, count) / this.maxWeight; return Mth.ceil(percent * 15.0F); } else
    /// return 0;`. The light plate's `maxWeight` is 15 (`Blocks`) and the heavy plate's 150
    /// the ceiling runs on the f32 product.
    #[test]
    fn weighted_plate_signal_matches_the_java_ceiling() {
        // Light (gold, maxWeight 15): one entity is one step, 15 saturates, a larger count clamps first.
        assert_eq!(weighted_plate_power(0, 15), 0, "count 0 returns 0 before dividing");
        assert_eq!(weighted_plate_power(1, 15), 1, "ceil(1 / 15 * 15) = 1");
        assert_eq!(weighted_plate_power(3, 15), 3, "ceil(3 / 15 * 15) = 3");
        assert_eq!(weighted_plate_power(15, 15), 15, "ceil(15 / 15 * 15) = 15");
        assert_eq!(weighted_plate_power(20, 15), 15, "Math.min(count, maxWeight) saturates at maxWeight");
        // Heavy (iron, maxWeight 150): one step per ten entities.
        assert_eq!(weighted_plate_power(1, 150), 1, "ceil(1 / 150 * 15) = ceil(0.1) = 1");
        assert_eq!(weighted_plate_power(10, 150), 1, "ceil(10 / 150 * 15) = ceil(1.0) = 1");
        assert_eq!(weighted_plate_power(11, 150), 2, "ceil(11 / 150 * 15) = ceil(1.1) = 2");
        assert_eq!(weighted_plate_power(150, 150), 15, "ceil(150 / 150 * 15) = 15");
        assert_eq!(weighted_plate_power(200, 150), 15, "Math.min(count, maxWeight) saturates at maxWeight");
    }

    /// `PressurePlateBlock.getSignalStrength` (`PressurePlateBlock`):
    /// `Class<Entity> entityClass = switch (this.type.pressurePlateSensitivity()) { case EVERYTHING ->
    /// Entity.class; case MOBS -> LivingEntity.class; }`. `MOBS` is the stone (`BlockSetType`)
    /// and polished blackstone sets; the record's default constructor is `EVERYTHING`
    /// which every wooden set uses (`OAK` through `POPLAR`).
    #[test]
    fn only_the_stone_sets_count_living_entities() {
        for name in ["minecraft:stone_pressure_plate", "minecraft:polished_blackstone_pressure_plate"] {
            assert!(pressure_plate_mobs_only(name), "{name} is BlockSetType.MOBS: LivingEntity.class");
        }
        for name in [
            "minecraft:oak_pressure_plate",
            "minecraft:spruce_pressure_plate",
            "minecraft:birch_pressure_plate",
            "minecraft:jungle_pressure_plate",
            "minecraft:acacia_pressure_plate",
            "minecraft:cherry_pressure_plate",
            "minecraft:dark_oak_pressure_plate",
            "minecraft:pale_oak_pressure_plate",
            "minecraft:mangrove_pressure_plate",
            "minecraft:poplar_pressure_plate",
            "minecraft:bamboo_pressure_plate",
            "minecraft:crimson_pressure_plate",
            "minecraft:warped_pressure_plate",
        ] {
            assert!(!pressure_plate_mobs_only(name), "{name} is EVERYTHING: Entity.class");
        }
    }

    /// `maxWeight` and the press delays: `BasePressurePlateBlock.getPressedTime` is 20
    /// (`BasePressurePlateBlock`) and `WeightedPressurePlateBlock.getPressedTime` is 10
    /// (`WeightedPressurePlateBlock`); the weights come from the registrations
    /// (`Blocks`).
    #[test]
    fn plate_weights_and_press_delays_follow_the_registration() {
        assert_eq!(weighted_plate_max_weight("minecraft:light_weighted_pressure_plate"), Some(15));
        assert_eq!(weighted_plate_max_weight("minecraft:heavy_weighted_pressure_plate"), Some(150));
        assert_eq!(weighted_plate_max_weight("minecraft:oak_pressure_plate"), None);
        assert_eq!(pressure_plate_delay("minecraft:oak_pressure_plate"), 20);
        assert_eq!(pressure_plate_delay("minecraft:stone_pressure_plate"), 20);
        assert_eq!(pressure_plate_delay("minecraft:polished_blackstone_pressure_plate"), 20);
        assert_eq!(pressure_plate_delay("minecraft:light_weighted_pressure_plate"), 10);
        assert_eq!(pressure_plate_delay("minecraft:heavy_weighted_pressure_plate"), 10);
    }
}

#[cfg(test)]
mod hopper_placement_tests {
    use super::*;

    /// Vanilla facing comes from the clicked face only. A horizontal click on the east face faces west, and a vertical
    /// click (top or bottom) always faces `DOWN`, regardless of the player's look direction.
    #[test]
    fn hopper_faces_opposite_the_clicked_horizontal_face_or_down() {
        let hopper = Block::from_name("minecraft:hopper").expect("minecraft:hopper").default_state();
        assert_eq!(prop(hopper_place(hopper, dir::EAST), "facing"), Some("west"));
        assert_eq!(prop(hopper_place(hopper, dir::NORTH), "facing"), Some("south"));
        assert_eq!(prop(hopper_place(hopper, dir::UP), "facing"), Some("down"));
        assert_eq!(prop(hopper_place(hopper, dir::DOWN), "facing"), Some("down"));
        assert_eq!(prop(hopper_place(hopper, dir::EAST), "enabled"), Some("true"));
    }
}

#[cfg(test)]
mod copper_stage_table_tests {
    use super::*;

    /// `WeatheringCopperCollection.PREFIXES` (`WeatheringCopperCollection`) gives every collection the
    /// stages unaffected, exposed, weathered, oxidized. `WAXABLES` lists each collection's four unwaxed rows in that
    /// order, so a row's stage is its index mod 4 and the waxed partner unwaxes back to it.
    #[test]
    fn waxables_rows_run_each_collection_in_stage_order() {
        assert_eq!(WAXABLES.len() % 4, 0);
        for (index, (unwaxed, waxed)) in WAXABLES.iter().enumerate() {
            assert_eq!(weathering_stage_of(unwaxed), Some((index % 4) as u8), "{unwaxed}");
            assert_eq!(wax_off_name(waxed), Some(*unwaxed), "{waxed}");
        }
    }

    /// `WeatheringCopper.getPrevious` / `getFirst` (`WeatheringCopper`): the copper block family is the
    /// one that breaks the prefix rule, so it is checked by its full names.
    #[test]
    fn previous_and_first_stay_inside_the_collection() {
        assert_eq!(weathering_previous_name("minecraft:oxidized_copper"), Some("minecraft:weathered_copper"));
        assert_eq!(weathering_previous_name("minecraft:exposed_copper"), Some("minecraft:copper_block"));
        assert_eq!(weathering_previous_name("minecraft:copper_block"), None);
        assert_eq!(
            weathering_first_name("minecraft:oxidized_cut_copper_stairs"),
            Some("minecraft:cut_copper_stairs")
        );
    }
}

#[cfg(test)]
mod smp_ice_and_wax_tests {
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

    /// `BrittleIceBlock.stepOn`: each cracking step ages the cell one
    /// `AGE` step (flag 2 writes only); at max age the next step melts
    /// it through the ice-melt path (water in the overworld).
    #[test]
    fn brittle_ice_ages_per_step_and_melts_at_max_age() {
        let pos = BlockPos::new(0, 201, 0);
        let mut level = offline_with(&[(pos, named("minecraft:brittle_ice"))]);
        for expected_age in ["1", "2", "3"] {
            let state = level.get_block(pos);
            brittle_ice_step_on(&mut level, pos, state);
            assert_eq!(
                prop(level.get_block(pos), "age"),
                Some(expected_age),
                "step ages brittle ice to {expected_age}"
            );
        }
        let state = level.get_block(pos);
        brittle_ice_step_on(&mut level, pos, state);
        assert_eq!(
            level.get_block(pos).block().name(),
            "minecraft:water",
            "at max age the next step melts the cell to water"
        );
    }

    /// The waxed copper grates are survival blocks, not technical
    /// ones: honeycomb waxes through the `WAXABLES` pair and a waxed
    /// grate never weathers — it has no stage and its physics row is
    /// not randomly ticking, unlike every unwaxed grate.
    #[test]
    fn waxed_copper_grates_hold_against_weathering() {
        for (unwaxed, waxed) in WAXABLES.iter().filter(|(u, _)| u.ends_with("copper_grate")) {
            assert_eq!(
                wax_off_name(waxed),
                Some(*unwaxed),
                "{waxed} waxes from {unwaxed}"
            );
            assert_eq!(
                weathering_stage_of(waxed),
                None,
                "{waxed} has no weathering stage"
            );
            assert!(
                !named(waxed).physics().randomly_ticking,
                "{waxed} never random-ticks"
            );
            assert_eq!(
                named(unwaxed).physics().randomly_ticking,
                *unwaxed != "minecraft:oxidized_copper_grate",
                "only unfinished grates can oxidize: {unwaxed}"
            );
        }
    }

    /// Blue ice is a plain data-row block: the slipperiest friction
    /// in the game, fully light-damping, and never melting on a
    /// random tick (unlike `ice`, its `AGE`-less sibling).
    #[test]
    fn blue_ice_physics_row_is_slippery_opaque_and_still() {
        let blue = named("minecraft:blue_ice");
        assert!((blue.physics().friction - 0.989).abs() < 1e-6, "blue ice friction 0.989");
        assert_eq!(blue.physics().light_dampening, 15, "blue ice damps all light");
        assert!(!blue.physics().randomly_ticking, "blue ice never random-ticks");
        assert_eq!(blue.physics().push_reaction, mc_data::block::PushReaction::PushPull);
    }

    /// `IceCrystalBlock` rides the cluster kind: `facing = up` with a
    /// sturdy stone below survives; the same crystal over air pops.
    #[test]
    fn ice_crystal_survives_on_sturdy_support_only() {
        let pos = BlockPos::new(0, 201, 0);
        let below = BlockPos::new(0, 200, 0);
        let crystal = set(named("minecraft:ice_crystal"), "facing", "up");
        let supported = offline_with(&[(pos, crystal), (below, named("minecraft:stone"))]);
        assert!(cluster_survives(&supported, pos, crystal), "stone below holds the crystal");
        let unsupported = offline_with(&[(pos, crystal)]);
        assert!(
            !cluster_survives(&unsupported, pos, crystal),
            "air below drops the crystal"
        );
    }
}
