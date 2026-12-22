//! `FlowingFluid` port (water + lava) + `LiquidBlock` hooks + bucket pickup,
//! owned by slice W2.
//!
//! Vanilla anchors:
//! - `FlowingFluid` — `spread`,
//!   `spreadToSides`, `getNewLiquid`, `getSpread` + `getSlopeDistance`
//!   (slope finding), `canPassThroughWall` (occlusion crossing test),
//!   `canHoldAnyFluid`/`canHoldSpecificFluid`, `tick` (re-stabilize +
//!   `spread`), `getLegacyLevel`.
//! - `WaterFluid` — tick delay 5,
//!   drop-off 1, slope find 4, `canConvertToSource` = gamerule
//!   `water_source_conversion`, spread displacement drops resources.
//! - `LavaFluid` — tick delay 30
//!   (overworld; `FAST_LAVA` env attr is nether-only so always 30 here),
//!   drop-off 2, slope find 2, `canConvertToSource` = gamerule
//!   `lava_source_conversion`, `spreadTo` DOWN onto water → stone + fizz,
//!   `beforeDestroyingBlock` = fizz, `randomTick` lava ignition,
//!   `getSpreadDelay` x4 penalty when rising.
//! - `LiquidBlock` — `getFluidState`
//!   (`stateCache`: level 0 = source, 1..7 = flowing 8-level..1, 8+ =
//!   falling), `onPlace`/`neighborChanged` → `shouldSpreadLiquid` +
//!   schedule, `updateShape` → schedule when either side is a source,
//!   `pickupBlock` (level 0 only), `shouldSpreadLiquid` interactions
//!   (obsidian/cobblestone/basalt + fizz 1501), bubble-column scheduling.
//! - `SimpleWaterloggedBlock` —
//!   waterlogged place/pickup (`canPlaceLiquid` water-only,
//!   `placeLiquid` sets `waterlogged=true` + schedules tick, `pickupBlock`
//!   clears + `canSurvive` fallback destroy).
//! - `BubbleColumnBlock` —
//!   `updateColumn` (soul sand/magma → column state propagation upward).

use std::sync::LazyLock;

use mc_data::block::{Block, BlockState};
use mc_data::math::{Aabb, BlockPos, ChunkPos};
use mc_data::tags;

use crate::access::LevelAccess;
use crate::update::flags;

// ---------------------------------------------------------------------------
// FluidKind — `minecraft:fluid` registry id wrapper
// ---------------------------------------------------------------------------

/// `minecraft:fluid` registry ids (vanilla `Fluids`: source + flowing are
/// distinct `Fluid` objects; `isSame` unites them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FluidKind(pub u16);

impl FluidKind {
    // 26.4 collapsed `minecraft:fluid` to 3 entries: 0=empty, 1=water, 2=lava.
    // `FLOWING_WATER`/`FLOWING_LAVA` remain as aliases for callers while source
    // vs flowing is tracked via `BlockStatePhysics::fluid_source` / block level.
    pub const FLOWING_WATER: FluidKind = FluidKind(1);
    pub const WATER: FluidKind = FluidKind(1);
    pub const FLOWING_LAVA: FluidKind = FluidKind(2);
    pub const LAVA: FluidKind = FluidKind(2);

    /// Registry id backing (`fluid_type` in `BlockStatePhysics` is this).
    #[inline]
    pub fn id(self) -> u16 {
        self.0
    }

    /// `Some(kind)` for water/lava (`1`/`2`), else `None` (empty / custom).
    pub fn from_id(id: u16) -> Option<FluidKind> {
        match id {
            1 => Some(FluidKind::WATER),
            2 => Some(FluidKind::LAVA),
            _ => None,
        }
    }

    /// `Fluids.fromRegistry` name lookup (for id reuse on pickup/place).
    #[inline]
    pub fn name(self) -> Option<&'static str> {
        mc_data::registry::entry_name("minecraft:fluid", self.0 as i32)
    }

    /// `WaterFluid.isSame` / `LavaFluid.isSame`.
    #[inline]
    pub fn is_same(self, other: FluidKind) -> bool {
        self.0 == other.0 && matches!(self.0, 1 | 2)
    }

    #[inline]
    pub fn is_water(self) -> bool {
        self.0 == 1
    }

    #[inline]
    pub fn is_lava(self) -> bool {
        self.0 == 2
    }

    /// Registry-level source check (in 26.4 both source and flowing share the
    /// same `minecraft:fluid` id; inspect `phys.fluid_source` for state-level).
    #[inline]
    pub fn is_source(self) -> bool {
        matches!(self.0, 1 | 2)
    }
    /// `FlowingFluid.getFlowing()` — the flowing member of this fluid's
    /// family (`WaterFluid.Flowing.getFlowing()` = `FLOWING_WATER`).
    #[inline]
    pub fn flowing(self) -> FluidKind {
        if self.is_water() {
            FluidKind::FLOWING_WATER
        } else {
            FluidKind::FLOWING_LAVA
        }
    }

    /// `FlowingFluid.getSource()` — the source member of this fluid's
    /// family (`WaterFluid.Flowing.getSource()` = `WATER`).
    #[inline]
    pub fn source(self) -> FluidKind {
        if self.is_water() {
            FluidKind::WATER
        } else {
            FluidKind::LAVA
        }
    }

    /// Registry id from a block state's fluid (`phys.fluid_type`).
    pub fn of(state: BlockState) -> Option<FluidKind> {
        let ft = state.physics().fluid_type;
        if ft == 0 {
            None
        } else {
            FluidKind::from_id(ft)
        }
    }

    /// Whether this exact fluid runs `LiquidBlock.onPlace` style behavior —
    /// water/lava liquid blocks only (waterlogged/seagrass cells return
    /// their own block kinds, not liquids).
    #[inline]
    pub fn is_liquid(self) -> bool {
        self.is_water() || self.is_lava()
    }
}

// ---------------------------------------------------------------------------
// Per-fluid constants (WaterFluid / LavaFluid overrides)
// ---------------------------------------------------------------------------

/// `LavaFluid.isFastLava` (`LavaFluid`) — the dimension-type
/// `FAST_LAVA` env attribute (`the_nether.json` only in vanilla data);
/// callers pass `server.dimension_spec().fast_lava`.
#[inline]
fn is_fast_lava(spec: crate::dimension::DimensionSpec, kind: FluidKind) -> bool {
    kind.is_lava() && spec.fast_lava
}

/// `FlowingFluid.getTickDelay` — water 5, lava 30
/// (`LavaFluid.getTickDelay`, `LavaFluid`: 10 when the
/// dimension's `FAST_LAVA` attribute is set — the nether).
#[inline]
pub fn tick_delay(spec: crate::dimension::DimensionSpec, kind: FluidKind) -> i32 {
    if kind.is_water() {
        5
    } else if is_fast_lava(spec, kind) {
        10
    } else {
        30
    }
}

/// `FlowingFluid.getDropOff` — water 1, lava 2
/// (`LavaFluid.getDropOff`, `LavaFluid`: 1 under `FAST_LAVA`).
#[inline]
fn drop_off(spec: crate::dimension::DimensionSpec, kind: FluidKind) -> i32 {
    if kind.is_water() || is_fast_lava(spec, kind) {
        1
    } else {
        2
    }
}

/// `FlowingFluid.getSlopeFindDistance` — water 4, lava 2
/// (`LavaFluid.getSlopeFindDistance`, `LavaFluid`: 4 under
/// `FAST_LAVA`).
#[inline]
fn slope_find_distance(spec: crate::dimension::DimensionSpec, kind: FluidKind) -> i32 {
    if kind.is_water() || is_fast_lava(spec, kind) {
        4
    } else {
        2
    }
}

#[inline]
fn water_evaporates_at(server: &impl LevelAccess, pos: BlockPos) -> bool {
    server
        .fluid_rules_at(pos)
        .map_or_else(|| server.dimension_spec().water_evaporates, |r| r.evaporate_water)
}

#[inline]
fn tick_delay_at(server: &impl crate::access::ShapeContext, pos: BlockPos, kind: FluidKind) -> i32 {
    if kind.is_lava()
        && let Some(rules) = server.fluid_rules_at(pos)
    {
        return i32::from(rules.lava_delay);
    }
    tick_delay(server.dimension_spec(), kind)
}

#[inline]
fn drop_off_at(server: &impl LevelAccess, pos: BlockPos, kind: FluidKind) -> i32 {
    if kind.is_lava()
        && let Some(rules) = server.fluid_rules_at(pos)
    {
        return i32::from(rules.lava_drop);
    }
    drop_off(server.dimension_spec(), kind)
}

#[inline]
fn slope_find_distance_at(server: &impl LevelAccess, pos: BlockPos, kind: FluidKind) -> i32 {
    if kind.is_lava()
        && let Some(rules) = server.fluid_rules_at(pos)
    {
        return i32::from(rules.lava_slope);
    }
    slope_find_distance(server.dimension_spec(), kind)
}

/// `FlowingFluid.canConvertToSource` — gamerule-gated infinite sources.
fn can_convert_to_source(server: &impl LevelAccess, kind: FluidKind) -> bool {
    if kind.is_water() {
        server.gamerule_int(crate::gamerules::rules::WATER_SOURCE_CONVERSION) != 0
    } else {
        server.gamerule_int(crate::gamerules::rules::LAVA_SOURCE_CONVERSION) != 0
    }
}

// ---------------------------------------------------------------------------
// Directions (`Direction.values()` ordinals: down=0 up=1 north=2 south=3
// west=4 east=5); horizontal plane order matters (vanilla `EnumMap`
// iteration: NORTH, SOUTH, WEST, EAST).
// ---------------------------------------------------------------------------

const DOWN: u8 = 0;
const UP: u8 = 1;

const HORIZONTAL: [(u8, i32, i32, i32); 4] = [
    (2, 0, 0, -1), // NORTH
    (3, 0, 0, 1),  // SOUTH
    (4, -1, 0, 0), // WEST
    (5, 1, 0, 0),  // EAST
];

#[inline]
fn step(pos: BlockPos, face: u8) -> BlockPos {
    match face {
        0 => BlockPos::new(pos.x, pos.y - 1, pos.z),
        1 => BlockPos::new(pos.x, pos.y + 1, pos.z),
        2 => BlockPos::new(pos.x, pos.y, pos.z - 1),
        3 => BlockPos::new(pos.x, pos.y, pos.z + 1),
        4 => BlockPos::new(pos.x - 1, pos.y, pos.z),
        _ => BlockPos::new(pos.x + 1, pos.y, pos.z),
    }
}

// ---------------------------------------------------------------------------
// Fluid-state view over a block state (no separate fluid graph —
// `BlockStatePhysics.fluid_*` carries the extractor-evaluated fluid state,
// including waterlogged cells and kelp/seagrass).
// ---------------------------------------------------------------------------

/// Resolved fluid at a position: liquid block, or the `waterlogged` overlay.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The fluid that flows/ticks here: source/flowing id.
    kind: FluidKind,
    /// `FluidState.getAmount` (8 = source or falling, 1..=7 flowing).
    amount: i32,
    /// `FlowingFluid.FALLING`.
    falling: bool,
    /// `FluidState.isSource()`.
    source: bool,
    /// True when the fluid lives in a `waterlogged` overlay (not a liquid
    /// block) — affects `createLegacyBlock` writes on dry-up.
    waterlogged: bool,
}

/// `FluidState.isFull()` at `pos` (amount 8: a source or a falling column; `FlowingFluid`).
pub(crate) fn is_full_fluid_at(server: &impl LevelAccess, pos: BlockPos) -> bool {
    cell_at(server, pos).is_some_and(|c| c.amount == 8)
}

/// `FluidState.is(FluidTags.WATER)` at `pos`: any water, source or flowing.
pub(crate) fn is_water_fluid_at(server: &impl LevelAccess, pos: BlockPos) -> bool {
    cell_at(server, pos).is_some_and(|c| c.kind.is_water())
}

fn cell_at(server: &impl LevelAccess, pos: BlockPos) -> Option<Cell> {
    cell_of_state(server.get_block(pos))
}

/// Compact 2-byte per-`BlockState` fluid & wall-occlusion LUT (~56 KiB total,
/// L2-resident). Eliminates per-call `state.physics()`, `block().name()`,
/// `property("level").parse()`, `property("waterlogged")`, tag lookups, and
/// full/empty collision-shape slice inspections in fluid ticking.
///
/// Bit layout:
/// - bits 0..2: fluid kind (`0=none, 1=water, 2=lava`)
/// - bits 2..6: fluid amount (`0..=8`)
/// - bit 6: falling
/// - bit 7: source
/// - bit 8: waterlogged overlay (fluid lives on non-liquid block)
/// - bit 9: `is_liquid_block_container`
/// - bit 10: `is_rejecting_container` (kelp/seagrass)
/// - bit 11: `has_waterlogged_prop`
/// - bit 12: `can_hold_any_fluid`
/// - bit 13: `is_full_collision` (single 0..1 cube)
/// - bit 14: `is_empty_collision` (no collision boxes)
const FL_FALLING: u16 = 1 << 6;
const FL_SOURCE: u16 = 1 << 7;
const FL_WATERLOGGED: u16 = 1 << 8;
const FL_CONTAINER: u16 = 1 << 9;
const FL_REJECTING: u16 = 1 << 10;
const FL_HAS_WL_PROP: u16 = 1 << 11;
const FL_CAN_HOLD_ANY: u16 = 1 << 12;
const FL_FULL_COLLISION: u16 = 1 << 13;
const FL_EMPTY_COLLISION: u16 = 1 << 14;

static FLUID_CELL_LUT: LazyLock<Box<[u16]>> = LazyLock::new(|| {
    let washed_away = crate::blocks::BlockTagSet::new("minecraft:washed_away_by_fluids");
    let n = BlockState::count();
    let mut lut = Vec::with_capacity(n);
    for id in 0..n {
        let state = BlockState(id as u16);
        let block = state.block();
        let name = block.name();
        let mut bits = 0u16;

        let phys = state.physics();
        if phys.has_fluid {
            if let Some(kind) = FluidKind::from_id(phys.fluid_type) {
                let (amount, falling, source, waterlogged) = match name {
                    "minecraft:water" | "minecraft:lava" => {
                        if let Some(level) = state.property("level").and_then(|v| v.parse::<i32>().ok()) {
                            if level == 0 {
                                (8u16, false, true, false)
                            } else if level <= 7 {
                                ((8 - level) as u16, false, false, false)
                            } else {
                                (8u16, true, false, false)
                            }
                        } else {
                            (0, false, false, false)
                        }
                    }
                    _ => (8u16, false, true, true),
                };
                if amount > 0 {
                    bits |= kind.0 & 3;
                    bits |= (amount & 0xF) << 2;
                    if falling {
                        bits |= FL_FALLING;
                    }
                    if source {
                        bits |= FL_SOURCE;
                    }
                    if waterlogged {
                        bits |= FL_WATERLOGGED;
                    }
                }
            }
        }

        let has_wl = state.property("waterlogged").is_some();
        let rejecting = is_rejecting_container(name);
        let container = has_wl || rejecting;
        if container {
            bits |= FL_CONTAINER;
        }
        if rejecting {
            bits |= FL_REJECTING;
        }
        if has_wl {
            bits |= FL_HAS_WL_PROP;
        }
        if container || washed_away.contains(block) {
            bits |= FL_CAN_HOLD_ANY;
        }

        let shape = state.collision_shape();
        if shape.is_empty() {
            bits |= FL_EMPTY_COLLISION;
        } else if shape.len() == 1
            && shape[0].min_x == 0.0
            && shape[0].min_y == 0.0
            && shape[0].min_z == 0.0
            && shape[0].max_x == 1.0
            && shape[0].max_y == 1.0
            && shape[0].max_z == 1.0
        {
            bits |= FL_FULL_COLLISION;
        }

        lut.push(bits);
    }
    lut.into_boxed_slice()
});

#[inline(always)]
fn fluid_lut_bits(state: BlockState) -> u16 {
    FLUID_CELL_LUT.get(state.0 as usize).copied().unwrap_or(0)
}

/// Precomputed `minecraft:water[level=0..15]` and `minecraft:lava[level=0..15]` states.
static LEGACY_FLUID_STATES: LazyLock<([BlockState; 16], [BlockState; 16])> = LazyLock::new(|| {
    let mut water = [BlockState::AIR; 16];
    let mut lava = [BlockState::AIR; 16];
    for lvl in 0..16usize {
        let s = lvl.to_string();
        water[lvl] = mc_data::block::state_from_name_and_props("minecraft:water", &[("level", &s)])
            .unwrap_or(BlockState::AIR);
        lava[lvl] = mc_data::block::state_from_name_and_props("minecraft:lava", &[("level", &s)])
            .unwrap_or(BlockState::AIR);
    }
    (water, lava)
});

/// The fluid cell a block state holds via O(1) `FLUID_CELL_LUT`.
#[inline(always)]
fn cell_of_state(state: BlockState) -> Option<Cell> {
    let bits = fluid_lut_bits(state);
    let kind_id = bits & 3;
    if kind_id == 0 {
        return None;
    }
    Some(Cell {
        kind: FluidKind(kind_id),
        amount: ((bits >> 2) & 0xF) as i32,
        falling: (bits & FL_FALLING) != 0,
        source: (bits & FL_SOURCE) != 0,
        waterlogged: (bits & FL_WATERLOGGED) != 0,
    })
}

/// `FluidState.getHeight` — 1.0 when the same fluid sits above, else
/// `amount/9`. Needed for lava's `canBeReplacedWith` height gate.
fn fluid_height(server: &impl LevelAccess, pos: BlockPos, cell: &Cell) -> f32 {
    if let Some(above) = cell_at(server, step(pos, UP)) {
        if above.kind.is_same(cell.kind) {
            return 1.0;
        }
    }
    cell.amount as f32 / 9.0
}

// ---------------------------------------------------------------------------
// Entity fluid pushing: `FlowingFluid.getFlow` (`FlowingFluid`) and
// `EntityFluidInteraction.update` (`EntityFluidInteraction`) over the
// block states of one level. `block_at` is the level's block getter.
// ---------------------------------------------------------------------------

/// Fluid cell summary for entity queries (`FluidState` view).
#[derive(Clone, Copy, Debug)]
pub struct FluidCell {
    pub kind: FluidKind,
    /// `FluidState.getAmount` (8 = source or falling, 1..=7 flowing).
    pub amount: i32,
    /// `FlowingFluid.FALLING`.
    pub falling: bool,
}

/// The fluid cell of a block state, `None` when the state holds no fluid.
pub fn fluid_cell(state: BlockState) -> Option<FluidCell> {
    cell_of_state(state).map(|c| FluidCell { kind: c.kind, amount: c.amount, falling: c.falling })
}

/// `FlowingFluid.getOwnHeight` (`FlowingFluid`): `amount / 9`.
#[inline]
pub fn own_height(amount: i32) -> f32 {
    amount as f32 / 9.0
}

/// `FlowingFluid.getHeight` (`FlowingFluid`): 1.0 when the same
/// fluid sits above, else the own height.
pub fn fluid_surface_height(block_at: &dyn Fn(BlockPos) -> BlockState, pos: BlockPos, cell: FluidCell) -> f32 {
    let above = BlockPos::new(pos.x, pos.y + 1, pos.z);
    if cell_of_state(block_at(above)).is_some_and(|a| a.kind.is_same(cell.kind)) {
        return 1.0;
    }
    own_height(cell.amount)
}

// ---------------------------------------------------------------------------
// `canHoldAnyFluid` / `canHoldSpecificFluid` + `LiquidBlockContainer`
// ---------------------------------------------------------------------------

/// Block names that are `LiquidBlockContainer`s but reject placement
/// (kelp/seagrass families: `canPlaceLiquid = false`, `placeLiquid = false`).
fn is_rejecting_container(name: &str) -> bool {
    matches!(
        name,
        "minecraft:kelp"
            | "minecraft:kelp_plant"
            | "minecraft:seagrass"
            | "minecraft:tall_seagrass"
    )
}

/// `state.getBlock() instanceof LiquidBlockContainer` — waterloggable
/// (`waterlogged` property) plus kelp/seagrass (container interface with
/// rejecting placement).
/// `LiquidBlockContainer`/`SimpleWaterloggedBlock` marker (waterloggable or
/// kelp/seagrass) — bucket placement targets these in place.
#[inline(always)]
pub fn is_liquid_block_container(state: BlockState) -> bool {
    (fluid_lut_bits(state) & FL_CONTAINER) != 0
}

#[inline(always)]
pub fn can_place_liquid(state: BlockState, kind: FluidKind) -> bool {
    let bits = fluid_lut_bits(state);
    (bits & FL_HAS_WL_PROP) != 0 && (bits & FL_REJECTING) == 0 && kind == FluidKind::WATER
}

#[inline(always)]
fn can_hold_any_fluid(state: BlockState) -> bool {
    (fluid_lut_bits(state) & FL_CAN_HOLD_ANY) != 0
}

#[inline(always)]
fn can_hold_specific_fluid(state: BlockState, kind: FluidKind, is_source: bool) -> bool {
    let bits = fluid_lut_bits(state);
    if (bits & FL_CONTAINER) != 0 {
        // `LiquidBlockContainer.canPlaceLiquid`: kelp/seagrass reject every
        // fluid (false), waterloggables accept only the WATER source
        // singleton. A rejecting cell below a target therefore never makes
        // that target a slope hole, and lava/water never spread DOWN into
        // a kelp/seagrass cell (the cell keeps its source-water fluid).
        (bits & FL_REJECTING) == 0
            && is_source
            && (bits & FL_HAS_WL_PROP) != 0
            && kind == FluidKind::WATER
    } else {
        true
    }
}

/// `FluidState.canBeReplacedWith(level, pos, other, direction)`:
/// - empty → true (any).
/// - water → `direction == DOWN && !other.is(WATER)`.
/// - lava → `height >= 0.44444445 && other.is(WATER)`.
/// - waterlogged cells (kelp/seagrass/rejecting): false (they're full
///   blocks for replacement purposes — vanilla `getFluidState` cells still
///   report water, but `canBeReplacedWith` on the *block's* state governs;
///   kelp returns its own block fluid impl which is water-source-like →
///   treat as water rules). Waterlogged containers (slabs etc.): the block
///   state's fluid is water → water rules apply.
fn can_be_replaced_with(
    server: &impl LevelAccess,
    pos: BlockPos,
    state: BlockState,
    cell: Option<&Cell>,
    other: FluidKind,
    dir: u8,
) -> bool {
    let Some(cell) = cell else {
        return true; // `EmptyFluid.canBeReplacedWith` → true.
    };
    if cell.waterlogged && (fluid_lut_bits(state) & FL_REJECTING) != 0 {
        // Kelp/seagrass hold source-water: same rules as source water.
        return dir == DOWN && !other.is_water();
    }
    if cell.kind.is_water() {
        dir == DOWN && !other.is_water()
    } else {
        fluid_height(server, pos, cell) >= 0.44444445 && other.is_water()
    }
}

// ---------------------------------------------------------------------------
// `canPassThroughWall` — `Shapes.mergedFaceOccludes` over collision shapes
// ---------------------------------------------------------------------------

/// `Shapes.mergedFaceOccludes`' `SliceShape` (`Shapes`): the cross-section, on the face plane, of the
/// boxes that reach the face. `max_side` takes the boxes at the shape's max along `axis` (vanilla's `first`, which must
/// reach 1.0); otherwise the boxes at its min (`second`, which must reach 0.0). Empty when the shape does not reach its
/// face, exactly as vanilla replaces `first`/`second` with `Shapes.empty()`.
fn push_face_slice(
    shape: &[Aabb],
    axis: usize,
    max_side: bool,
    out: &mut smallvec::SmallVec<[(f64, f64, f64, f64); 8]>,
) {
    let span = |a: &Aabb| match axis {
        0 => (a.min_x, a.max_x),
        1 => (a.min_y, a.max_y),
        _ => (a.min_z, a.max_z),
    };
    let (face, reach) = if max_side {
        (1.0, shape.iter().map(|a| span(a).1).fold(f64::NEG_INFINITY, f64::max))
    } else {
        (0.0, shape.iter().map(|a| span(a).0).fold(f64::INFINITY, f64::min))
    };
    if (reach - face).abs() > 1e-7 {
        return;
    }
    for a in shape {
        let (lo, hi) = span(a);
        let edge = if max_side { hi } else { lo };
        if (edge - face).abs() <= 1e-7 {
            out.push(match axis {
                0 => (a.min_z, a.min_y, a.max_z, a.max_y),
                1 => (a.min_x, a.min_z, a.max_x, a.max_z),
                _ => (a.min_x, a.min_y, a.max_x, a.max_y),
            });
        }
    }
}

/// `Shapes.mergedFaceOccludes(shape, occluder, direction)` for two shapes that are not the full block (the caller
/// returns early for those): true when the two face slices cover the whole unit face, i.e. the union of the source's
/// slice on its exit face and the target's slice on its entry face fills the block cross-section.
fn merged_face_occludes(source: &[Aabb], target: &[Aabb], dir: u8) -> bool {
    let axis = match dir {
        0 | 1 => 1,
        2 | 3 => 2,
        _ => 0,
    };
    // POSITIVE: first = source, second = target; NEGATIVE: first = target, second = source.
    let positive = matches!(dir, 1 | 3 | 5);
    let (first, second) = if positive { (source, target) } else { (target, source) };
    let mut rects: smallvec::SmallVec<[(f64, f64, f64, f64); 8]> = smallvec::SmallVec::new();
    push_face_slice(first, axis, true, &mut rects);
    push_face_slice(second, axis, false, &mut rects);
    if rects.is_empty() {
        return false;
    }
    rects_cover_unit_square(&rects)
}

/// Exact cover test: discretize at rectangle edges, check every cell (stack-backed, zero heap allocs).
fn rects_cover_unit_square(rects: &[(f64, f64, f64, f64)]) -> bool {
    let mut xs: smallvec::SmallVec<[f64; 16]> = smallvec::smallvec![0.0f64, 1.0];
    let mut ys: smallvec::SmallVec<[f64; 16]> = smallvec::smallvec![0.0f64, 1.0];
    for &(x0, y0, x1, y1) in rects {
        xs.push(x0.clamp(0.0, 1.0));
        xs.push(x1.clamp(0.0, 1.0));
        ys.push(y0.clamp(0.0, 1.0));
        ys.push(y1.clamp(0.0, 1.0));
    }
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    xs.dedup();
    ys.dedup();
    for w in xs.windows(2) {
        if w[1] <= w[0] {
            continue;
        }
        let cx = (w[0] + w[1]) * 0.5;
        for h in ys.windows(2) {
            if h[1] <= h[0] {
                continue;
            }
            let cy = (h[0] + h[1]) * 0.5;
            let covered = rects
                .iter()
                .any(|&(x0, y0, x1, y1)| cx >= x0 && cx <= x1 && cy >= y0 && cy <= y1);
            if !covered {
                return false;
            }
        }
    }
    true
}

/// `FlowingFluid.canPassThroughWall(direction, level, source, sourceState,
/// target, targetState)` — collision-shape occlusion test.
#[inline]
fn can_pass_through_wall(source_state: BlockState, target_state: BlockState, dir: u8) -> bool {
    let sb = fluid_lut_bits(source_state);
    let tb = fluid_lut_bits(target_state);
    if ((sb | tb) & FL_FULL_COLLISION) != 0 {
        return false;
    }
    if ((sb & tb) & FL_EMPTY_COLLISION) != 0 {
        return true;
    }
    !merged_face_occludes(source_state.collision_shape(), target_state.collision_shape(), dir)
}

// ---------------------------------------------------------------------------
// Directional helpers over the world
// ---------------------------------------------------------------------------

fn is_source_of(server: &impl LevelAccess, pos: BlockPos, kind: FluidKind) -> bool {
    cell_at(server, pos).is_some_and(|c| c.source && c.kind.is_same(kind))
}

fn can_pass_through(
    server: &impl LevelAccess,
    kind: FluidKind,
    source_pos: BlockPos,
    source_state: BlockState,
    dir: u8,
    target_pos: BlockPos,
    target_state: BlockState,
    target_cell: Option<&Cell>,
) -> bool {
    // A slope search can cross an existing stream without replacing it.
    // No container accepts a flowing fluid, including aquatic plants.
    can_maybe_pass_through(
        server,
        kind,
        source_pos,
        source_state,
        dir,
        target_pos,
        target_state,
        target_cell,
    ) && !is_liquid_block_container(target_state)
}

fn can_maybe_pass_through(
    server: &impl LevelAccess,
    kind: FluidKind,
    _source_pos: BlockPos,
    source_state: BlockState,
    dir: u8,
    target_pos: BlockPos,
    target_state: BlockState,
    target_cell: Option<&Cell>,
) -> bool {
    let _ = (server, target_pos);
    if target_cell.is_some_and(|c| c.source && c.kind.is_same(kind)) {
        return false;
    }
    if !can_hold_any_fluid(target_state) {
        return false;
    }
    can_pass_through_wall(source_state, target_state, dir)
}

fn source_neighbor_count(server: &impl LevelAccess, pos: BlockPos, kind: FluidKind) -> i32 {
    let mut count = 0;
    for &(_, dx, dy, dz) in &HORIZONTAL {
        let np = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        if is_source_of(server, np, kind) {
            // Vanilla `getNewLiquid` additionally requires
            // `canPassThroughWall` to count the neighbor — `sourceNeighborCount`
            // (the `spread()` fast path) does NOT.
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// `createLegacyBlock` — fluid cell → liquid block state
// ---------------------------------------------------------------------------

/// `FlowingFluid.getLegacyLevel`: source → 0; `8 - min(amount,8)`; falling
/// forces level 8. (`FlowingFluid` `getLegacyLevel`.)
fn legacy_level(cell_amount: i32, falling: bool, source: bool) -> i32 {
    if source {
        0
    } else if falling {
        8
    } else {
        8 - cell_amount.min(8)
    }
}

#[inline]
fn legacy_block_for(kind: FluidKind, amount: i32, falling: bool, source: bool) -> BlockState {
    let level = (legacy_level(amount, falling, source) as usize).min(15);
    let states = &*LEGACY_FLUID_STATES;
    if kind.is_water() {
        states.0[level]
    } else {
        states.1[level]
    }
}

// ---------------------------------------------------------------------------
// `getNewLiquid`
// ---------------------------------------------------------------------------

/// `FlowingFluid.getNewLiquid(level, pos, state)` → `(kind-id, amount,
/// falling, source)`. `None` = empty.
fn get_new_liquid(server: &impl LevelAccess, kind: FluidKind, pos: BlockPos) -> Option<(i32, bool, bool)> {
    let state = server.get_block(pos);
    let mut highest = 0i32;
    let mut sources = 0i32;
    for &(face, dx, dy, dz) in &HORIZONTAL {
        let np = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let nstate = server.get_block(np);
        let ncell = cell_of_state(nstate);
        if ncell.is_some_and(|c| c.kind.is_same(kind))
            && can_pass_through_wall(state, nstate, face)
        {
            let c = ncell.unwrap();
            if c.source {
                sources += 1;
            }
            highest = highest.max(c.amount);
        }
    }

    // Infinite source formation: 2+ adjacent sources + solid/source below
    // (`canConvertToSource` = the source-conversion gamerule).
    if sources >= 2 && can_convert_to_source(server, kind) {
        let below = server.get_block(step(pos, DOWN));
        let below_fluid_source =
            cell_of_state(below).is_some_and(|c| c.source && c.kind.is_same(kind));
        if below.physics().solid || below_fluid_source {
            return Some((8, false, true));
        }
    }

    // Flowing from above → falling.
    let above_pos = step(pos, UP);
    let above_state = server.get_block(above_pos);
    if cell_of_state(above_state).is_some_and(|c| c.kind.is_same(kind))
        && can_pass_through_wall(state, above_state, UP)
    {
        return Some((8, true, false));
    }

    let amount = highest - drop_off_at(server, pos, kind);
    if amount <= 0 {
        None
    } else {
        Some((amount, false, false))
    }
}

/// Extracted `FlowingFluid` tick-delay constants for tests/tools.
pub fn fluid_tick_delay(spec: crate::dimension::DimensionSpec, kind: FluidKind) -> i32 {
    tick_delay(spec, kind)
}

// ---------------------------------------------------------------------------
// Slope finding — `getSpread` + `getSlopeDistance` + `SpreadContext`
// ---------------------------------------------------------------------------

/// Cached `(blockstate, is-hole)` lookups within 128 of the origin
/// (`FlowingFluid.SpreadContext`).
struct SpreadContext<'s, S: LevelAccess> {
    server: &'s S,
    kind: FluidKind,
    origin: BlockPos,
    /// Fixed 9×9 direct-indexed cache for offsets `dx, dz in -4..=4` (zero heap alloc, O(1) lookup).
    states: [Option<BlockState>; 81],
    /// `0` = uncached, `1` = false, `2` = true.
    holes: [u8; 81],
}

impl<'s, S: LevelAccess> SpreadContext<'s, S> {
    fn new(server: &'s S, kind: FluidKind, origin: BlockPos) -> Self {
        Self {
            server,
            kind,
            origin,
            states: [None; 81],
            holes: [0u8; 81],
        }
    }

    #[inline]
    fn idx(&self, pos: BlockPos) -> Option<usize> {
        let dx = pos.x - self.origin.x + 4;
        let dz = pos.z - self.origin.z + 4;
        if (0..9).contains(&dx) && (0..9).contains(&dz) {
            Some((dx * 9 + dz) as usize)
        } else {
            None
        }
    }

    #[inline]
    fn get_state(&mut self, pos: BlockPos) -> BlockState {
        if let Some(i) = self.idx(pos) {
            if let Some(s) = self.states[i] {
                return s;
            }
            let s = self.server.get_block(pos);
            self.states[i] = Some(s);
            s
        } else {
            self.server.get_block(pos)
        }
    }

    /// `isWaterHole` — pass-through DOWN + (same fluid below OR
    /// `canHoldFluid` below); the check fluid is `this.getFlowing()`
    /// (FlowingFluid) — flowing-only, so a waterloggable cell
    /// below never counts as a hole.
    fn is_hole(&mut self, pos: BlockPos) -> bool {
        let slot = self.idx(pos);
        if let Some(i) = slot {
            match self.holes[i] {
                1 => return false,
                2 => return true,
                _ => {}
            }
        }
        let state = self.get_state(pos);
        let below_pos = step(pos, DOWN);
        let below_state = self.server.get_block(below_pos);
        let h = if !can_pass_through_wall(state, below_state, DOWN) {
            false
        } else if cell_of_state(below_state).is_some_and(|c| c.kind.is_same(self.kind)) {
            true
        } else {
            can_hold_any_fluid(below_state)
                && can_hold_specific_fluid(below_state, self.kind.flowing(), false)
        };
        if let Some(i) = slot {
            self.holes[i] = if h { 2 } else { 1 };
        }
        h
    }
}

/// `FlowingFluid.getSlopeDistance` — shortest non-hole path length to a
/// hole, bounded by `getSlopeFindDistance`.
fn slope_distance(
    ctx: &mut SpreadContext<'_, impl LevelAccess>,
    kind: FluidKind,
    pos: BlockPos,
    pass: i32,
    from: u8,
    state: BlockState,
) -> i32 {
    let mut lowest = 1000i32;
    for &(face, dx, dy, dz) in &HORIZONTAL {
        if face == from {
            continue;
        }
        let tp = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let tstate = ctx.get_state(tp);
        let tcell = cell_of_state(tstate);
        if can_pass_through(ctx.server, kind, pos, state, face, tp, tstate, tcell.as_ref()) {
            if ctx.is_hole(tp) {
                return pass;
            }
            if pass < slope_find_distance_at(ctx.server, ctx.origin, kind) {
                let opp = match face {
                    2 => 3,
                    3 => 2,
                    4 => 5,
                    _ => 4,
                };
                let v = slope_distance(ctx, kind, tp, pass + 1, opp, tstate);
                if v < lowest {
                    lowest = v;
                }
            }
        }
    }
    lowest
}

/// `FlowingFluid.getSpread` — per-direction new fluid states, restricted to
/// the minimum slope distance (`EnumMap` NORTH, SOUTH, WEST, EAST order).
fn get_spread(
    server: &impl LevelAccess,
    kind: FluidKind,
    pos: BlockPos,
    state: BlockState,
) -> smallvec::SmallVec<[(u8, i32, bool, bool); 4]> {
    #[cfg(feature = "fleet-profile")]
    let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::SlopeSearch);
    let mut lowest = 1000i32;
    let mut result: smallvec::SmallVec<[(u8, i32, bool, bool); 4]> = smallvec::SmallVec::new();
    // Lazily-created context (vanilla creates it on first passable side).
    let mut ctx: Option<SpreadContext<'_, _>> = None;
    for &(face, dx, dy, dz) in &HORIZONTAL {
        let tp = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        let tstate = server.get_block(tp);
        let tcell = cell_of_state(tstate);
        if !can_maybe_pass_through(server, kind, pos, state, face, tp, tstate, tcell.as_ref()) {
            continue;
        }
        let Some((amount, falling, source)) = get_new_liquid(server, kind, tp) else {
            continue;
        };
        // `canHoldSpecificFluid(level, pos, state, newFluid.getType())`
        // (FlowingFluid): the NEW fluid's type — a
        // source-conversion result is `WATER`/`LAVA`, everything else the
        // flowing variant.
        let new_kind = if source { kind.source() } else { kind.flowing() };
        if !can_hold_specific_fluid(tstate, new_kind, source) {
            continue;
        }
        let c = ctx.get_or_insert_with(|| SpreadContext::new(server, kind, pos));
        let distance = if c.is_hole(tp) {
            0
        } else {
            let opp = match face {
                2 => 3,
                3 => 2,
                4 => 5,
                _ => 4,
            };
            slope_distance(c, kind, tp, 1, opp, tstate)
        };
        if distance < lowest {
            result.clear();
            lowest = distance;
        }
        if distance <= lowest {
            // `testFluidState.canBeReplacedWith(level, pos,
            // newFluid.getType(), direction)` — same new type
            // (FlowingFluid).
            if can_be_replaced_with(server, tp, tstate, tcell.as_ref(), new_kind, face) {
                result.push((face, amount, falling, source));
            }
        }
    }
    result
}

// ---------------------------------------------------------------------------
// `spreadTo` / `spread` / `FlowingFluid.tick`
// ---------------------------------------------------------------------------

/// `FlowingFluid.spreadTo` — write `target` into `pos` (container-aware),
/// destroying the displaced block after any lava fizz.
/// `target`'s fluid TYPE matters for containers: `placeLiquid` accepts only
/// `fluidState.is(Fluids.WATER)` (the source singleton), so a source-conversion
/// result waterlogs while any flowing target is a no-op
/// (FlowingFluid, SimpleWaterloggedBlock).
///
/// Lava-over-water hardening (`LavaFluid.spreadTo` DOWN override — stone)
/// runs BEFORE this; obsidian/cobble/basalt (`LiquidBlock.
/// shouldSpreadLiquid`) run on placement/neighbor.
fn spread_to(
    server: &mut impl LevelAccess,
    kind: FluidKind,
    from_pos: BlockPos,
    pos: BlockPos,
    state: BlockState,
    dir: u8,
    amount: i32,
    falling: bool,
    source: bool,
) {
    let fluid_name = if kind.is_lava() {
        "minecraft:lava"
    } else {
        "minecraft:water"
    };
    if kind.is_lava() && !server.lava_flow_allowed(from_pos, pos) {
        return;
    }
    if kind.is_water() && water_evaporates_at(server, pos) {
        server.broadcast_level_event_at(1501, pos, 0);
        return;
    }
    if !server.block_from_to_allowed(from_pos, pos, fluid_name) {
        return;
    }
    // `LavaFluid.spreadTo` DOWN override: flowing lava spreading down into
    // water → stone (+ fizz), no fluid write.
    if dir == DOWN && kind.is_lava() && cell_at(server, pos).is_some_and(|c| c.kind.is_water()) {
        // `LavaFluid.spreadTo` DOWN override (LavaFluid `spreadTo`): a liquid block holding the water becomes stone;
        // either way it fizzes and nothing else is written (a waterlogged cell is left as it is).
        if is_liquid_block(state) {
            server.set_block(pos, stone_state(), flags::UPDATE_ALL);
        }
        server.broadcast_level_event_at(1501, pos, 0);
        return;
    }

    if is_liquid_block_container(state) {
        // `container.placeLiquid` — `SimpleWaterloggedBlock.placeLiquid`
        // (SimpleWaterloggedBlock): `!WATERLOGGED &&
        // fluidState.is(Fluids.WATER)` — an IDENTITY check, so only a
        // SOURCE-typed target waterlogs; a `placeLiquid` that returns
        // false leaves the cell untouched (`FlowingFluid.spreadTo`,
        // FlowingFluid). Upstream `canHoldSpecificFluid`
        // already filtered non-source targets; the `source` guard here
        // mirrors the interface contract directly.
        // Kelp and seagrass reject the liquid (`placeLiquid` returns false, `SeagrassBlock`,
        // `TallSeagrassBlock`): they have no `waterlogged` property, so they take the same
        // untouched return rather than being replaced by water.
        if state.property("waterlogged") == Some("false") && kind.is_water() && source {
            if let Some(ns) = state.with_property("waterlogged", "true") {
                // `CampfireBlock.placeLiquid` (CampfireBlock):
                // waterlogging a lit campfire douses it.
                let mut ns = ns;
                if state.block().name().ends_with("campfire") && state.property("lit") == Some("true") {
                    if let Some(lit_off) = ns.with_property("lit", "false") {
                        ns = lit_off;
                    }
                    server.broadcast_level_event_at(1009, pos, 0);
                }
                server.set_block(pos, ns, flags::UPDATE_ALL);
                server.schedule_fluid_tick(pos, FluidKind::WATER, tick_delay_at(server, pos, kind));
            }
        }
        return;
    }

    if !state.is_air() {
        // destroy_block handles drops, particles and the target fluid's
        // transient legacy state; lava additionally fizzes before the break.
        if kind.is_lava() {
            server.broadcast_level_event_at(1501, pos, 0);
        }
        server.destroy_block(pos, true, None);
    }
    let legacy = legacy_block_for(kind, amount, falling, source);
    server.set_block(pos, legacy, flags::UPDATE_ALL);
}

/// `isWaterHole` for the top `spread()` gate — the check fluid is
/// `this.getFlowing()` (FlowingFluid).
fn is_water_hole(server: &impl LevelAccess, kind: FluidKind, top_pos: BlockPos, top_state: BlockState) -> bool {
    let below_pos = step(top_pos, DOWN);
    let below_state = server.get_block(below_pos);
    if !can_pass_through_wall(top_state, below_state, DOWN) {
        return false;
    }
    if cell_of_state(below_state).is_some_and(|c| c.kind.is_same(kind)) {
        return true;
    }
    can_hold_any_fluid(below_state) && can_hold_specific_fluid(below_state, kind.flowing(), false)
}

/// `FlowingFluid.spread` (+ `spreadToSides`).
fn spread(server: &mut impl LevelAccess, kind: FluidKind, pos: BlockPos, state: BlockState, cell: &Cell) {
    let below_pos = step(pos, DOWN);
    let below_state = server.get_block(below_pos);
    let below_cell = cell_of_state(below_state);
    if can_maybe_pass_through(
        server,
        kind,
        pos,
        state,
        DOWN,
        below_pos,
        below_state,
        below_cell.as_ref(),
    ) {
        if let Some((amount, falling, source)) = get_new_liquid(server, kind, below_pos) {
            // `belowFluid.canBeReplacedWith(level, belowPos,
            // newBelowFluidType, DOWN) && canHoldSpecificFluid(...,
            // newBelowFluidType)` (FlowingFluid) — the NEW
            // fluid's type (source when the neighbour-count conversion
            // fired, else the flowing variant).
            let new_kind = if source { kind.source() } else { kind.flowing() };
            if can_be_replaced_with(server, below_pos, below_state, below_cell.as_ref(), new_kind, DOWN)
                && can_hold_specific_fluid(below_state, new_kind, source)
            {
                spread_to(server, kind, pos, below_pos, below_state, DOWN, amount, falling, source);
                // `sourceNeighborCount >= 3` fast path: spread sideways too.
                if source_neighbor_count(server, pos, kind) >= 3 {
                    spread_to_sides(server, kind, pos, state, cell);
                }
                return;
            }
        }
    }

    if cell.source || !is_water_hole(server, kind, pos, state) {
        spread_to_sides(server, kind, pos, state, cell);
    }
}

fn spread_to_sides(server: &mut impl LevelAccess, kind: FluidKind, pos: BlockPos, state: BlockState, cell: &Cell) {
    let mut level = cell.amount - drop_off_at(server, pos, kind);
    if cell.falling {
        level = 7;
    }
    if level <= 0 {
        return;
    }
    let spreads = get_spread(server, kind, pos, state);
    for (face, amount, falling, source) in spreads {
        let np = step(pos, face);
        let nstate = server.get_block(np);
        spread_to(server, kind, pos, np, nstate, face, amount, falling, source);
    }
}

/// `FlowingFluid.tick` — re-stabilize non-sources, then `spread`.
/// (`ServerLevel.tickFluid` guarantees the scheduled fluid matches the
/// world's fluid type; the level/falling reconciliation happens here.)
pub fn tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, kind: FluidKind) {
    #[cfg(feature = "fleet-profile")]
    let _scope = crate::tick_profile::Guard::new(crate::tick_profile::Phase::FluidTick);
    let Some(cell) = cell_at(server, pos) else {
        return;
    };
    if !cell.kind.is_same(kind) {
        return;
    }
    if kind.is_water() && water_evaporates_at(server, pos) {
        dry_up(server, pos, state);
        server.broadcast_level_event_at(1501, pos, 0);
        return;
    }
    // Sources spread without rewriting themselves.
    if !cell.source {
        // Recompute like vanilla: `getNewLiquid(level, pos,
        // level.getBlockState(pos))` (fresh read, not the passed state).
        let current = server.get_block(pos);
        let (wanted_amount, wanted_falling, wanted_source) =
            match get_new_liquid(server, kind, pos) {
                None => {
                    // Dried up → air (liquid) or un-waterlog (overlay).
                    dry_up(server, pos, current);
                    return;
                }
                Some(v) => v,
            };
        let same = wanted_amount == cell.amount
            && wanted_falling == cell.falling
            && wanted_source == cell.source;
        if !same {
            let delay = spread_delay(server, kind, pos, &cell, wanted_amount, wanted_falling);
            let legacy = legacy_block_for(kind, wanted_amount, wanted_falling, wanted_source);
            if cell.waterlogged {
                // Overlays can't change level — a changed computation means
                // the water left (or arrived): clear or fill the overlay.
                dry_up(server, pos, current);
                return;
            }
            server.set_block(pos, legacy, flags::UPDATE_ALL);
            // `level.scheduleTick(pos, fluidState.getType(), tickDelay)` (`FlowingFluid`): the new state's
            // fluid, the source or the flowing member of the family, not the ticking key.
            let new_kind = if wanted_source { kind.source() } else { kind.flowing() };
            server.schedule_fluid_tick(pos, new_kind, delay);
            // Finish this tick with the computed fluid and its block shape.
            // A synchronous neighbor reaction (e.g. brittle ice) changes
            // subsequent ticks, not the state this spread was computed from.
            let next = Cell {
                kind: new_kind,
                amount: wanted_amount,
                falling: wanted_falling,
                source: wanted_source,
                waterlogged: false,
            };
            spread(server, kind, pos, legacy, &next);
            return;
        }
    }

    spread(server, kind, pos, state, &cell);
}

/// `LavaFluid.getSpreadDelay` — base tick delay, x4 when a non-falling lava
/// column grows taller (rolled on `Level.random` = `world_ticks.random`).
fn spread_delay(
    server: &mut impl LevelAccess,
    kind: FluidKind,
    pos: BlockPos,
    old: &Cell,
    new_amount: i32,
    new_falling: bool,
) -> i32 {
    let mut result = tick_delay_at(server, pos, kind);
    if kind.is_lava() && !old.source {
        // `FlowingFluid.getHeight` of the new state (`hasSameAbove`, FlowingFluid `getHeight`): 1.0 under lava.
        let new_height = match cell_at(server, step(pos, UP)) {
            Some(above) if above.kind.is_same(kind) => 1.0,
            _ => new_amount as f32 / 9.0,
        };
        let old_height = fluid_height(server, pos, old);
        if !old.falling && !new_falling && new_height > old_height {
            let mut rng = server.world_ticks().random;
            let roll = rng.next_int_bound(4);
            server.world_ticks_mut().random = rng;
            if roll != 0 {
                result *= 4;
            }
        }
    }
    result
}

/// Dry-up: liquid → air; waterlogged overlay → `waterlogged=false`.
fn dry_up(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if state.property("waterlogged") == Some("true") {
        if let Some(ns) = state.with_property("waterlogged", "false") {
            server.set_block(pos, ns, flags::UPDATE_ALL);
        }
        return;
    }
    server.set_block(pos, BlockState::AIR, flags::UPDATE_ALL);
}

// ---------------------------------------------------------------------------
// `LiquidBlock` block-side hooks (called from `behavior::` dispatch, W3)
// ---------------------------------------------------------------------------

/// `instanceof LiquidBlock` (water and lava block states).
pub fn is_liquid_block(state: BlockState) -> bool {
    matches!(state.block().name(), "minecraft:water" | "minecraft:lava")
}

fn liquid_kind_of(state: BlockState) -> Option<FluidKind> {
    match state.block().name() {
        "minecraft:water" => Some(if is_source_state(state) {
            FluidKind::WATER
        } else {
            FluidKind::FLOWING_WATER
        }),
        "minecraft:lava" => Some(if is_source_state(state) {
            FluidKind::LAVA
        } else {
            FluidKind::FLOWING_LAVA
        }),
        _ => None,
    }
}

fn is_source_state(state: BlockState) -> bool {
    state.property("level").is_some_and(|l| l == "0")
}

/// `BlockState.getFluidState().isSource()` for a state already in hand
/// (`LiquidBlock`): a liquid block is a source at `level 0`;
/// a waterlogged overlay is always a water source
/// (`SimpleWaterloggedBlock.getFluidState`, the rule `cell_at` applies).
fn neighbour_is_source(state: BlockState) -> bool {
    if !state.physics().has_fluid {
        return false;
    }
    match state.block().name() {
        "minecraft:water" | "minecraft:lava" => is_source_state(state),
        _ => true,
    }
}

/// `LiquidBlock.shouldSpreadLiquid` — lava+water hardening. Returns false
/// when it converted (caller must NOT schedule a tick).
fn should_spread_liquid(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) -> bool {
    if state.block().name() != "minecraft:lava" {
        return true;
    }
    let is_over_soul_soil = server.get_block(step(pos, DOWN)).block().name() == "minecraft:soul_soil";
    // `POSSIBLE_FLOW_DIRECTIONS` = DOWN, SOUTH, NORTH, EAST, WEST; the check
    // reads the OPPOSITE offset (`pos.relative(direction.getOpposite())`).
    let check: [(u8, i32, i32, i32); 5] = [
        (UP, 0, 1, 0),    // DOWN.opposite
        (2, 0, 0, -1),    // SOUTH.opposite = NORTH
        (3, 0, 0, 1),     // NORTH.opposite = SOUTH
        (4, -1, 0, 0),    // EAST.opposite = WEST
        (5, 1, 0, 0),     // WEST.opposite = EAST
    ];
    for (_, dx, dy, dz) in check {
        let np = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
        if cell_at(server, np).is_some_and(|c| c.kind.is_water()) {
            let convert = if is_source_state(state) {
                obsidian_state()
            } else {
                cobble_state()
            };
            server.set_block(pos, convert, flags::UPDATE_ALL);
            server.broadcast_level_event_at(1501, pos, 0);
            return false;
        }
        if is_over_soul_soil && server.get_block(np).block().name() == "minecraft:blue_ice" {
            server.set_block(pos, basalt_state(), flags::UPDATE_ALL);
            server.broadcast_level_event_at(1501, pos, 0);
            return false;
        }
    }
    true
}

fn obsidian_state() -> BlockState {
    Block::from_name("minecraft:obsidian")
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}
fn cobble_state() -> BlockState {
    Block::from_name("minecraft:cobblestone")
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}
fn basalt_state() -> BlockState {
    Block::from_name("minecraft:basalt")
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}
fn brittle_ice_state() -> BlockState {
    Block::from_name("minecraft:brittle_ice")
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}

/// Whether any horizontal neighbour is blue ice. Blue ice is the only ice
/// that flashes neighbouring water brittle (packed/frosted ice beside water
/// never converts; blue ice above or below does not either — the fluid
/// differential's 3127 recorded brittle creations all carry a horizontal
/// blue_ice neighbour, and matching water sets beside packed ice or with
/// blue ice only above/below stay water).
fn has_blue_ice_side_neighbor(server: &impl LevelAccess, pos: BlockPos) -> bool {
    HORIZONTAL.iter().any(|&(_, dx, dy, dz)| {
        server.get_block(BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz)).block().name()
            == "minecraft:blue_ice"
    })
}

fn stone_state() -> BlockState {
    Block::from_name("minecraft:stone")
        .map(|b| b.default_state())
        .unwrap_or(BlockState::AIR)
}

/// `LiquidBlock.onPlace` / `neighborChanged` shared body — hardening check
/// then schedule the fluid tick (+ bubble-column hook for sources).
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if !is_liquid_block(state) {
        return;
    }
    // Water against blue ice flashes brittle ice instead of flowing: the
    // conversion runs before the hardening check (the cell stops being
    // liquid, so a lava neighbour sees brittle ice, not water, and stays
    // lava) and returns without scheduling a fluid tick. `neighborChanged`
    // delegates here, so blue ice placed beside standing water converts it
    // on the same pulse.
    if liquid_kind_of(state).is_some_and(|k| k.is_water()) && has_blue_ice_side_neighbor(server, pos) {
        // The bubble-column schedule reads the placed state handed to
        // onPlace, so it still queues (as a water block tick) even though
        // the cell itself flashes brittle; only the fluid tick is skipped.
        if bubble_can_occupy_state(state) {
            try_schedule_bubble(server, pos, state.block());
        }
        server.set_block(pos, brittle_ice_state(), flags::UPDATE_ALL);
        return;
    }
    if should_spread_liquid(server, pos, state) {
        if let Some(kind) = liquid_kind_of(state) {
            server.schedule_fluid_tick(pos, kind, tick_delay_at(server, pos, kind));
        }
    }
    if is_source_state(state) && bubble_can_occupy(server, pos) {
        try_schedule_bubble(server, pos, state.block());
    }
}

/// `LiquidBlock.neighborChanged` — identical body to `onPlace`.
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    on_place(server, pos, state);
}

/// `LiquidBlock.updateShape` — schedules a tick when the current or the
/// neighbor fluid is a source; bubble-column hook on DOWN changes.
/// Returns the (unchanged) state — liquids never transform in shape updates.
pub fn update_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    state: BlockState,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) -> BlockState {
    if !is_liquid_block(state) {
        return state;
    }
    let cur_source = is_source_state(state);
    let neigh_source = neighbour_is_source(neighbor_state);
    if cur_source || neigh_source {
        if let Some(kind) = liquid_kind_of(state) {
            server.schedule_fluid_tick(pos, kind, tick_delay_at(server, pos, kind));
        }
    }
    if dir_to_neighbor == DOWN && is_source_state(state) && bubble_can_occupy(server, pos) {
        try_schedule_bubble(server, pos, state.block());
    }
    state
}

/// Scheduled BLOCK tick on a liquid block = `LiquidBlock.tick` = the
/// bubble-column check (`BubbleColumnBlock.updateColumn` when below is a
/// drag/push block). Dispatched from `ticks::dispatch_block_tick`, and from the
/// promotion replay on the pre-tick state (`LevelChunk`):
/// `shouldBubbleColumnOccupy` (`LiquidBlock`) reads `state`, the
/// state the tick was handed.
pub fn liquid_block_tick(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    if !is_liquid_block(state) {
        return;
    }
    if !can_occupy(server, pos, state) {
        return;
    }
    let below = step(pos, DOWN);
    let below_state = server.get_block(below);
    update_column(server, pos, below_state);
}

// ---------------------------------------------------------------------------
// Bubble columns (`BubbleColumnBlock.updateColumn`, minimal port)
// ---------------------------------------------------------------------------

fn bubble_column_state(drag_down: bool) -> Option<BlockState> {
    mc_data::block::state_from_name_and_props(
        "minecraft:bubble_column",
        &[("drag", if drag_down { "true" } else { "false" })],
    )
}

fn water_source_state() -> BlockState {
    mc_data::block::state_from_name_and_props("minecraft:water", &[("level", "0")])
        .unwrap_or(BlockState::AIR)
}

/// `shouldBubbleColumnOccupy`: source water full (amount 8) with a fluid in
/// `#minecraft:bubble_column_can_occupy` (`BubbleColumnBlock` —
/// a FLUID tag, `FluidTags.BUBBLE_COLUMN_CAN_OCCUPY`; 26.2's only member is
/// water) on a `LiquidBlock` (the `minecraft:water` name check).
fn bubble_can_occupy(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    bubble_can_occupy_state(server.get_block(pos))
}

fn bubble_can_occupy_state(state: BlockState) -> bool {
    if state.block().name() != "minecraft:water" || !is_source_state(state) {
        return false;
    }
    tags::contains("minecraft:fluid", "bubble_column_can_occupy", state.physics().fluid_type)
}

fn try_schedule_bubble(server: &mut impl crate::access::ShapeContext, pos: BlockPos, block: Block) {
    let below = server.get_block(step(pos, DOWN));
    let below_block = below.block().0;
    if tags::block_contains("enables_bubble_column_drag_down", below_block)
        || tags::block_contains("enables_bubble_column_push_up", below_block)
    {
        // `LiquidBlock.tryScheduleBubbleBlockColumn`
        // (`LiquidBlock`): `ticks.scheduleTick(pos, this, 20)`
        // — the tick belongs to the LIQUID block named by the placed
        // state (its `tick` runs the column check), so it must be queued
        // with that block or `ticks::tick_block`'s state match drops it
        // while the cell is still water.
        server.schedule_block_tick(pos, block, 20, 0);
    }
}

/// `BubbleColumnBlock.updateColumn` — rewrite the water column upward while
/// occupiable; column state follows the drag/push block below.
fn update_column(server: &mut impl LevelAccess, occupy_at: BlockPos, below_state: BlockState) {
    let occupy_state = server.get_block(occupy_at);
    if !can_occupy(server, occupy_at, occupy_state) {
        return;
    }
    let column = column_state_for(below_state, occupy_state);
    server.set_block(occupy_at, column, flags::UPDATE_CLIENTS);
    let mut y = occupy_at.y + 1;
    loop {
        let p = BlockPos::new(occupy_at.x, y, occupy_at.z);
        if y < server.min_y() || y >= server.max_y() {
            break;
        }
        if !can_occupy(server, p, server.get_block(p)) {
            break;
        }
        if server.set_block(p, column, flags::UPDATE_CLIENTS).is_none() {
            break;
        }
        y += 1;
    }
}

fn can_occupy(server: &impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> bool {
    let _ = pos;
    if state.block().name() == "minecraft:bubble_column" {
        return true;
    }
    if state.block().name() != "minecraft:water" || !is_source_state(state) {
        return false;
    }
    // `occupyFluid.is(FluidTags.BUBBLE_COLUMN_CAN_OCCUPY)`
    // (`BubbleColumnBlock`) — the FLUID tag, not a block tag.
    let _ = server;
    tags::contains("minecraft:fluid", "bubble_column_can_occupy", state.physics().fluid_type)
}

fn column_state_for(below_state: BlockState, occupy_state: BlockState) -> BlockState {
    if below_state.block().name() == "minecraft:bubble_column" {
        return below_state;
    }
    let below_block = below_state.block().0;
    if tags::block_contains("enables_bubble_column_push_up", below_block) {
        return bubble_column_state(false).unwrap_or(water_source_state());
    }
    if tags::block_contains("enables_bubble_column_drag_down", below_block) {
        return bubble_column_state(true).unwrap_or(water_source_state());
    }
    if occupy_state.block().name() == "minecraft:bubble_column" {
        water_source_state()
    } else {
        occupy_state
    }
}

/// `BubbleColumnBlock.canSurvive` (`BubbleColumnBlock`): the
/// cell below is another column or an `enables_bubble_column_*` block.
pub fn bubble_column_survives(server: &impl crate::access::ShapeContext, pos: BlockPos) -> bool {
    let below = server.get_block(step(pos, DOWN));
    if below.block().name() == "minecraft:bubble_column" {
        return true;
    }
    let b = below.block().0;
    tags::block_contains("enables_bubble_column_push_up", b)
        || tags::block_contains("enables_bubble_column_drag_down", b)
}

/// `BubbleColumnBlock.tick` (`BubbleColumnBlock`) —
/// `updateColumn(this, level, pos, state, level.getBlockState(pos.below()))`.
pub fn bubble_column_tick(server: &mut impl LevelAccess, pos: BlockPos) {
    let below = server.get_block(step(pos, DOWN));
    update_column(server, pos, below);
}

/// `BubbleColumnBlock.updateShape`: always schedule the water
/// fluid tick, then the delay-5 (`CHECK_PERIOD`) column re-check when the
/// column cannot survive, a DOWN neighbour changed, or an UP neighbour
/// turned occupiable.
pub fn bubble_column_shape(
    server: &mut impl crate::access::ShapeContext,
    pos: BlockPos,
    dir_to_neighbor: u8,
    neighbor_state: BlockState,
) {
    let delay = tick_delay(server.dimension_spec(), FluidKind::WATER);
    server.schedule_fluid_tick(pos, FluidKind::WATER, delay);
    let recheck = !bubble_column_survives(server, pos)
        || dir_to_neighbor == DOWN
        || (dir_to_neighbor == UP
            && neighbor_state.block().name() != "minecraft:bubble_column"
            && can_occupy(server, pos, neighbor_state));
    if recheck {
        if let Some(b) = Block::from_name("minecraft:bubble_column") {
            server.schedule_block_tick(pos, b, 5, 0);
        }
    }
}

/// `BubbleColumnBlock.DRAG_DOWN` — the column pushes entities down
/// (`enables_bubble_column_drag_down` below) instead of up.
pub fn bubble_column_drag(state: BlockState) -> bool {
    state.property("drag") == Some("true")
}

// ---------------------------------------------------------------------------
// `LavaFluid.randomTick` — lava ignition
// ---------------------------------------------------------------------------

/// `LavaFluid.randomTick` (LavaFluid) — gated on
/// `ServerLevel.canSpreadFireAround` (fire-spread-radius gamerule vs player
/// distance), then two ignition branches.
pub fn random_tick(server: &mut impl LevelAccess, pos: BlockPos, kind: FluidKind) {
    if !kind.is_lava() {
        return;
    }
    if !crate::fire::can_spread_fire_around(server, pos) {
        return;
    }
    let mut rng = server.world_ticks().random;
    let passes = rng.next_int_bound(3);
    server.world_ticks_mut().random = rng;
    if passes > 0 {
        let mut test = pos;
        for _ in 0..passes {
            let mut rng = server.world_ticks().random;
            let (dx, dz) = (rng.next_int_bound(3) - 1, rng.next_int_bound(3) - 1);
            server.world_ticks_mut().random = rng;
            test = BlockPos::new(test.x + dx, test.y + 1, test.z + dz);
            if !is_loaded(server, test) {
                return;
            }
            let st = server.get_block(test);
            if st.is_air() {
                if has_flammable_neighbours(server, test)
                    && server.block_spread_allowed(pos, test, "minecraft:lava")
                {
                    let fire = crate::fire::state_for_position(server, test);
                    server.set_block(test, fire, flags::UPDATE_ALL);
                    return;
                }
            } else if st.is_in_tag("minecraft:blocks_lava_fire_spread") {
                return;
            }
        }
    } else {
        for _ in 0..3 {
            let mut rng = server.world_ticks().random;
            let (dx, dz) = (rng.next_int_bound(3) - 1, rng.next_int_bound(3) - 1);
            server.world_ticks_mut().random = rng;
            let test = BlockPos::new(pos.x + dx, pos.y, pos.z + dz);
            if !is_loaded(server, test) {
                return;
            }
            let above = step(test, UP);
            if server.get_block(above).is_air()
                && is_flammable(server, test)
                && is_loaded(server, above)
                && server.block_spread_allowed(pos, above, "minecraft:lava")
            {
                // The horizontal ignition branch samples the fire state at
                // the fuel, then places it one cell higher. In particular,
                // soul soil under the fuel can select a soul flame that
                // cannot survive at the destination. The rising branch
                // instead samples the air cell it actually reached.
                let fire = crate::fire::state_for_position(server, test);
                server.set_block(above, fire, flags::UPDATE_ALL);
            }
        }
    }
}

fn is_loaded(server: &impl LevelAccess, pos: BlockPos) -> bool {
    if pos.y < server.min_y() || pos.y >= server.max_y() {
        return false;
    }
    server
        .world()
        .chunks
        .contains_key(&ChunkPos::new(pos.x >> 4, pos.z >> 4))
}

fn is_flammable(server: &impl LevelAccess, pos: BlockPos) -> bool {
    if pos.y < server.min_y() || pos.y >= server.max_y() {
        return false;
    }
    if !is_loaded(server, pos) {
        return false;
    }
    // `BlockBehaviour.ignitedByLava` — extractor's `ignited_by_lava`.
    server.get_block(pos).physics().ignited_by_lava
}

fn has_flammable_neighbours(server: &impl LevelAccess, pos: BlockPos) -> bool {
    const ALL: [u8; 6] = [DOWN, UP, 2, 3, 4, 5];
    ALL.iter().any(|&f| is_flammable(server, step(pos, f)))
}

// ---------------------------------------------------------------------------
// Bucket interaction (`BucketPickup` semantics) + `waterlog_container` /
// `fill_source` / `pickup_fluid` for the bucket agent
// ---------------------------------------------------------------------------

/// `SimpleWaterloggedBlock.placeLiquid` (SimpleWaterloggedBlock)
/// for a water source: waterlog `pos` when it is not waterlogged yet. Returns
/// whether the block changed. A lit campfire is doused
/// (`CampfireBlock.placeLiquid`, CampfireBlock). Vanilla
/// `BucketItem.emptyContents` ignores this result: the bucket is spent whenever
/// this branch is taken (BucketItem).
pub fn waterlog_container(server: &mut impl LevelAccess, pos: BlockPos) -> bool {
    let state = server.get_block(pos);
    if state.property("waterlogged") != Some("false") {
        return false;
    }
    let Some(ns) = state.with_property("waterlogged", "true") else { return false };
    let mut ns = ns;
    // `CampfireBlock.placeLiquid` (CampfireBlock): waterlogging a
    // lit campfire douses it (`LIT` false, `GENERIC_EXTINGUISH_FIRE`).
    if state.block().name().ends_with("campfire") && state.property("lit") == Some("true") {
        if let Some(lit_off) = ns.with_property("lit", "false") {
            ns = lit_off;
        }
        server.broadcast_level_event_at(1009, pos, 0);
    }
    server.set_block(pos, ns, flags::UPDATE_ALL);
    server.schedule_fluid_tick(pos, FluidKind::WATER, tick_delay(server.dimension_spec(), FluidKind::WATER));
    // `DriedGhastBlock.placeLiquid` (`DriedGhastBlock`) plays its own sound.
    if state.block().name() == "minecraft:dried_ghast" {
        crate::blocks::dried_ghast::place_liquid(server, pos);
    }
    true
}

/// `BlockState.canBeReplaced(Fluid)` (`BlockBehaviour`): the
/// default is `canBeReplaced() || !isSolid()`, with per-block overrides.
/// `EndPortalBlock` (`EndPortalBlock`) and `EndGatewayBlock`
/// (`EndGatewayBlock`) override it to false: neither a player
/// bucket nor a dispenser may replace those cells.
pub fn block_can_be_replaced_by(state: BlockState, _fluid: FluidKind) -> bool {
    if matches!(state.block().name(), "minecraft:end_portal" | "minecraft:end_gateway") {
        return false;
    }
    let phys = state.physics();
    phys.replaceable || !phys.solid
}

/// `BucketItem.emptyContents` source placement (BucketItem): the
/// displaced block is destroyed when the cell is replaceable and not a liquid
/// (`mayReplace && !blockState.liquid()`, BucketItem), then
/// `setBlock(pos, source, 11)`. The caller has already chosen the cell
/// (`canPlaceFluidInsideBlock`, BucketItem). Returns `false` only
/// when `setBlock` was refused on a cell that is not already a source: the
/// bucket is then kept.
pub fn fill_source(server: &mut impl LevelAccess, pos: BlockPos, fluid: FluidKind) -> bool {
    let state = server.get_block(pos);
    let phys = state.physics();
    let may_replace = block_can_be_replaced_by(state, fluid);
    if may_replace && !phys.liquid && !state.is_air() && !server.destroy_block(pos, true, None) {
        return false;
    }
    let legacy = legacy_block_for(fluid, 8, false, true);
    if server.set_block(pos, legacy, flags::UPDATE_ALL).is_none() && !phys.fluid_source {
        return false;
    }
    if should_spread_liquid(server, pos, legacy) {
        server.schedule_fluid_tick(pos, fluid, tick_delay_at(server, pos, fluid));
    }
    true
}

/// `BucketPickup.pickupBlock` — source liquid blocks (`level == 0`) and
/// waterlogged overlays. Returns the picked fluid kind, clearing the fluid.
pub fn pickup_fluid(server: &mut impl LevelAccess, pos: BlockPos) -> Option<FluidKind> {
    let state = server.get_block(pos);
    // `BubbleColumnBlock.pickupBlock` (`BubbleColumnBlock`) —
    // a `BucketPickup` that scoops to a water bucket: the column cell goes
    // to AIR (`setBlock(pos, AIR, 11)` = UPDATE_ALL | UPDATE_IMMEDIATE).
    if state.block().name() == "minecraft:bubble_column" {
        server.set_block(
            pos,
            BlockState::AIR,
            flags::UPDATE_ALL | flags::UPDATE_IMMEDIATE,
        );
        return Some(FluidKind::WATER);
    }
    if state.property("waterlogged") == Some("true") {
        // `SimpleWaterloggedBlock.pickupBlock` — clear + `canSurvive`
        // fallback destroy (W3's generic dispatch when present).
        if let Some(ns) = state.with_property("waterlogged", "false") {
            server.set_block(pos, ns, flags::UPDATE_ALL);
            if !crate::behavior::can_survive(server, ns, pos) {
                server.destroy_block(pos, true, None);
            }
        }
        return Some(FluidKind::WATER);
    }
    if !is_liquid_block(state) || !is_source_state(state) {
        return None;
    }
    let kind = liquid_kind_of(state)?;
    // `level.setBlock(pos, AIR, 11)` = UPDATE_ALL | UPDATE_IMMEDIATE(8).
    server.set_block(
        pos,
        BlockState::AIR,
        flags::UPDATE_ALL | flags::UPDATE_IMMEDIATE,
    );
    Some(kind)
}

#[cfg(test)]
mod fast_lava_tests {
    use super::*;

    /// `LavaFluid.getTickDelay` (`LavaFluid`) and
    /// `LavaFluid.isFastLava`: lava flows twice as fast in a
    /// dimension whose `FAST_LAVA` attribute is set — the nether only
    /// (`the_nether.json`), so 10 ticks there against 30 in the overworld and
    /// end.
    #[test]
    fn nether_lava_ticks_twice_as_fast_as_overworld_lava() {
        let overworld = crate::dimension::DimensionSpec::for_dimension("minecraft:overworld");
        let nether = crate::dimension::DimensionSpec::for_dimension("minecraft:the_nether");
        let end = crate::dimension::DimensionSpec::for_dimension("minecraft:the_end");
        assert!(!overworld.fast_lava && nether.fast_lava && !end.fast_lava);
        assert_eq!(tick_delay(overworld, FluidKind::LAVA), 30, "overworld lava: 30 ticks");
        assert_eq!(tick_delay(nether, FluidKind::LAVA), 10, "nether lava: 10 ticks");
        assert_eq!(tick_delay(end, FluidKind::LAVA), 30, "end lava: 30 ticks");
        // Water is unaffected by FAST_LAVA.
        assert_eq!(tick_delay(nether, FluidKind::WATER), 5);
    }

    /// `LavaFluid.getSlopeFindDistance` (`LavaFluid`) and
    /// `getDropOff`: under `FAST_LAVA` the lava searches 4 blocks
    /// and drops off by 1 per block instead of 2 and 2, so it travels twice as
    /// far down a slope.
    #[test]
    fn fast_lava_searches_further_and_decays_slower() {
        let nether = crate::dimension::DimensionSpec::for_dimension("minecraft:the_nether");
        let overworld = crate::dimension::DimensionSpec::for_dimension("minecraft:overworld");
        assert_eq!(slope_find_distance(overworld, FluidKind::LAVA), 2);
        assert_eq!(slope_find_distance(nether, FluidKind::LAVA), 4);
        assert_eq!(drop_off(overworld, FluidKind::LAVA), 2);
        assert_eq!(drop_off(nether, FluidKind::LAVA), 1);
    }

    #[test]
    fn fluid_cell_lut_matches_reference_across_all_block_states() {
        let washed = crate::blocks::BlockTagSet::new("minecraft:washed_away_by_fluids");
        for id in 0..BlockState::count() {
            let st = BlockState(id as u16);
            let name = st.block().name();
            let phys = st.physics();
            let ref_cell = if !phys.has_fluid {
                None
            } else {
                FluidKind::from_id(phys.fluid_type).and_then(|kind| {
                    let (amount, falling, source, waterlogged) = match name {
                        "minecraft:water" | "minecraft:lava" => {
                            let level: i32 = st.property("level")?.parse().ok()?;
                            if level == 0 {
                                (8, false, true, false)
                            } else if level <= 7 {
                                (8 - level, false, false, false)
                            } else {
                                (8, true, false, false)
                            }
                        }
                        _ => (8, false, true, true),
                    };
                    Some((kind, amount, falling, source, waterlogged))
                })
            };
            let got = cell_of_state(st).map(|c| (c.kind, c.amount, c.falling, c.source, c.waterlogged));
            assert_eq!(got, ref_cell, "fluid cell mismatch for {name} ({id})");

            let ref_container = st.property("waterlogged").is_some() || is_rejecting_container(name);
            assert_eq!(is_liquid_block_container(st), ref_container);
            assert_eq!(can_hold_any_fluid(st), ref_container || washed.contains(st.block()));
            assert_eq!(
                can_place_liquid(st, FluidKind::WATER),
                !is_rejecting_container(name) && st.property("waterlogged").is_some()
            );
            assert!(!can_place_liquid(st, FluidKind::LAVA));
        }

        // Verify legacy water/lava cached states match property lookup.
        for kind in [FluidKind::WATER, FluidKind::LAVA] {
            let bname = if kind.is_water() { "minecraft:water" } else { "minecraft:lava" };
            for amount in 1..=8 {
                for (falling, source) in [(false, false), (true, false), (false, true)] {
                    let lvl = legacy_level(amount, falling, source);
                    let expected = mc_data::block::state_from_name_and_props(
                        bname,
                        &[("level", &lvl.to_string())],
                    )
                    .unwrap_or(BlockState::AIR);
                    assert_eq!(legacy_block_for(kind, amount, falling, source), expected);
                }
            }
        }
    }
}

#[cfg(test)]
mod brittle_tests {
    use super::*;
    use mc_world::chunk::{Chunk, HeightRange};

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

    /// Water placed (or pulsed by a neighbour change) with a horizontal
    /// blue-ice neighbour flashes to brittle ice; packed ice beside it and
    /// blue ice above/below do not convert, and lava never converts.
    #[test]
    fn water_against_blue_ice_turns_brittle_on_place() {
        let origin = BlockPos::new(0, 0, 0);
        let water = named("minecraft:water");
        let mut level = offline_with(&[(BlockPos::new(1, 0, 0), named("minecraft:blue_ice")), (origin, water)]);
        on_place(&mut level, origin, water);
        let got = level.get_block(origin);
        assert_eq!(got.block().name(), "minecraft:brittle_ice");
        assert_eq!(got.property("age"), Some("0"));

        let mut level = offline_with(&[(BlockPos::new(1, 0, 0), named("minecraft:packed_ice")), (origin, water)]);
        on_place(&mut level, origin, water);
        assert_eq!(level.get_block(origin).block().name(), "minecraft:water");

        let mut level = offline_with(&[(BlockPos::new(0, -1, 0), named("minecraft:blue_ice")), (origin, water)]);
        on_place(&mut level, origin, water);
        assert_eq!(level.get_block(origin).block().name(), "minecraft:water");

        let lava = named("minecraft:lava");
        let mut level = offline_with(&[(BlockPos::new(1, 0, 0), named("minecraft:blue_ice")), (origin, lava)]);
        on_place(&mut level, origin, lava);
        assert_eq!(level.get_block(origin).block().name(), "minecraft:lava");
    }
}
