//! {SpeleothemClusterFeature,LargeDripstoneFeature,
//! SpeleothemFeature,SpeleothemUtils}, `Column`
//! and the worldgen-relevant statics of `SpeleothemBlock`
//! (the 26.2 base of `PointedDripstoneBlock`) and
//! `SpeleothemThickness` ports.
//!
//! `SpeleothemUtils` is shared by the cluster/large/pointed features and has no
//! other home in the crate, so its helpers live here as `pub(crate)` items.
//! The speleothem statics are `pub` (block behavior code that later needs them
//! can reuse them; worldgen itself never calls them).
//!
//! `SpeleothemClusterFeature` and `SpeleothemFeature` take their base, pointed
//! and replaceable blocks from their configuration (26.2 `base_block`,
//! `pointed_block`, `replaceable_blocks`); `LargeDripstoneFeature` keeps the
//! hard-coded `Blocks.DRIPSTONE_BLOCK` base and reads only `replaceable_blocks`.

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use serde_json::Value;

use crate::feature::blocks::{self, BlockSet, HeightmapType};
use crate::feature::providers::{FloatProvider, IntProvider};
use crate::feature::{
    normal, random_between_inclusive, Direction, FeatureLevel, FeaturePlaceContext, PosExt, Rng,
};
use crate::mth;

/// `SharedConstants.DEBUG_LARGE_DRIPSTONE` — a
/// `debugFlag`, `false` in production builds.
const DEBUG_LARGE_DRIPSTONE: bool = false;

/// `Direction.Plane.HORIZONTAL` = `{NORTH, EAST, SOUTH,
/// WEST}`. The `Direction.values()`-filtered order in `feature/mod.rs` is a
/// different order, and `createPatchOfDripstoneBlocks` consumes RNG once per
/// iteration, so the vanilla plane order is observable.
const HORIZONTAL_PLANE: [Direction; 4] = [
    Direction::North,
    Direction::East,
    Direction::South,
    Direction::West,
];

// ---------------------------------------------------------------------------
// `SpeleothemThickness`
// ---------------------------------------------------------------------------

/// `SpeleothemThickness` — the values of the
/// `thickness` property shared by `pointed_dripstone` and the other speleothems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeleothemThickness {
    /// `SpeleothemThickness.TIP_MERGE`.
    TipMerge,
    /// `SpeleothemThickness.TIP`.
    Tip,
    /// `SpeleothemThickness.FRUSTUM`.
    Frustum,
    /// `SpeleothemThickness.MIDDLE`.
    Middle,
    /// `SpeleothemThickness.BASE`.
    Base,
}

impl SpeleothemThickness {
    /// `SpeleothemThickness.getSerializedName`.
    pub const fn name(self) -> &'static str {
        match self {
            SpeleothemThickness::TipMerge => "tip_merge",
            SpeleothemThickness::Tip => "tip",
            SpeleothemThickness::Frustum => "frustum",
            SpeleothemThickness::Middle => "middle",
            SpeleothemThickness::Base => "base",
        }
    }

    /// `StringRepresentable.fromEnum(...).orElseThrow()`-style lookup of the
    /// serialized name.
    fn parse(name: &str) -> SpeleothemThickness {
        match name {
            "tip_merge" => SpeleothemThickness::TipMerge,
            "tip" => SpeleothemThickness::Tip,
            "frustum" => SpeleothemThickness::Frustum,
            "middle" => SpeleothemThickness::Middle,
            "base" => SpeleothemThickness::Base,
            other => panic!("unknown speleothem thickness {other}"),
        }
    }
}

// ---------------------------------------------------------------------------
// `Column`
// ---------------------------------------------------------------------------

/// `Column` — the floor/ceiling pair a vertical scan
/// produces; `Column.Line`/`Range`/`Ray`.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Column {
    /// `Column.Line`.
    Line,
    /// `Column.Range`.
    Range { floor: i32, ceiling: i32 },
    /// `Column.Ray`.
    Ray { edge: i32, pointing_up: bool },
}

impl Column {
    /// `Column.create(OptionalInt floor, OptionalInt ceiling)`
    pub(crate) fn create(floor: Option<i32>, ceiling: Option<i32>) -> Column {
        match (floor, ceiling) {
            (Some(floor), Some(ceiling)) => {
                // `Column.Range` ctor: a negative height
                // is an `IllegalArgumentException`.
                assert!(
                    ceiling - floor - 1 >= 0,
                    "Column of negative height: C({ceiling}-{floor})"
                );
                Column::Range { floor, ceiling }
            }
            // `Column.above(floor)` → `Ray(floor, true)`.
            (Some(floor), None) => Column::Ray {
                edge: floor,
                pointing_up: true,
            },
            // `Column.below(ceiling)` → `Ray(ceiling, false)`.
            (None, Some(ceiling)) => Column::Ray {
                edge: ceiling,
                pointing_up: false,
            },
            // `Column.line()`.
            (None, None) => Column::Line,
        }
    }

    /// `Column.getCeiling`.
    pub(crate) fn get_ceiling(self) -> Option<i32> {
        match self {
            Column::Line => None,
            Column::Range { ceiling, .. } => Some(ceiling),
            Column::Ray { edge, pointing_up } => {
                if pointing_up {
                    None
                } else {
                    Some(edge)
                }
            }
        }
    }

    /// `Column.getFloor`.
    pub(crate) fn get_floor(self) -> Option<i32> {
        match self {
            Column::Line => None,
            Column::Range { floor, .. } => Some(floor),
            Column::Ray { edge, pointing_up } => {
                if pointing_up {
                    Some(edge)
                } else {
                    None
                }
            }
        }
    }

    /// `Column.getHeight`;
    /// `Column.Range.height()` = `ceiling - floor - 1`.
    pub(crate) fn get_height(self) -> Option<i32> {
        match self {
            Column::Line => None,
            Column::Range { floor, ceiling } => Some(ceiling - floor - 1),
            Column::Ray { .. } => None,
        }
    }

    /// `Column.withFloor`.
    pub(crate) fn with_floor(self, floor: Option<i32>) -> Column {
        Column::create(floor, self.get_ceiling())
    }

    /// `Column.scan`.
    pub(crate) fn scan<F, G>(
        level: &dyn FeatureLevel,
        pos: BlockPos,
        search_range: i32,
        inside_column: F,
        valid_edge: G,
    ) -> Option<Column>
    where
        F: Fn(BlockState) -> bool,
        G: Fn(BlockState) -> bool,
    {
        if !inside_column(level.get_block_state(pos)) {
            return None;
        }
        let nearest_empty_y = pos.y;
        let ceiling = scan_direction(
            level,
            search_range,
            &inside_column,
            &valid_edge,
            pos,
            nearest_empty_y,
            Direction::Up,
        );
        let floor = scan_direction(
            level,
            search_range,
            &inside_column,
            &valid_edge,
            pos,
            nearest_empty_y,
            Direction::Down,
        );
        Some(Column::create(floor, ceiling))
    }
}

/// `Column.scanDirection`.
#[inline]
fn scan_direction<F, G>(
    level: &dyn FeatureLevel,
    search_range: i32,
    inside_column: &F,
    valid_edge: &G,
    start: BlockPos,
    nearest_empty_y: i32,
    direction: Direction,
) -> Option<i32>
where
    F: Fn(BlockState) -> bool,
    G: Fn(BlockState) -> bool,
{
    let mut pos = start.at_y(nearest_empty_y);
    let mut i = 1;
    let mut st = level.get_block_state(pos);
    while i < search_range && inside_column(st) {
        pos = pos.relative(direction);
        i += 1;
        st = level.get_block_state(pos);
    }
    if valid_edge(st) {
        Some(pos.y)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// `SpeleothemUtils`
// ---------------------------------------------------------------------------

/// `SpeleothemUtils.getSpeleothemHeight`.
pub(crate) fn get_speleothem_height(
    mut xz_distance_from_center: f64,
    speleothem_radius: f64,
    scale: f64,
    bluntness: f64,
) -> f64 {
    if xz_distance_from_center < bluntness {
        xz_distance_from_center = bluntness;
    }

    // `double cutoff = 0.384`.
    const CUTOFF: f64 = 0.384;
    let r = xz_distance_from_center / speleothem_radius * CUTOFF;
    // `Math.pow`/`Math.log` → `libm` for
    // `StrictMath` parity.
    let part1 = 0.75 * libm::pow(r, 1.3333333333333333);
    let part2 = libm::pow(r, 0.6666666666666666);
    let part3 = 0.3333333333333333 * libm::log(r);
    // `Math.max(heightRelativeToMaxRadius, 0.0)`
    // NaN-preserving like Java (`mth::java_max`).
    let height_relative_to_max_radius = mth::java_max(scale * (part1 - part2 - part3), 0.0);
    height_relative_to_max_radius / CUTOFF * speleothem_radius
}

/// `SpeleothemUtils.isCircleMostlyEmbeddedInStone`
pub(crate) fn is_circle_mostly_embedded_in_stone(
    level: &dyn FeatureLevel,
    center: BlockPos,
    xz_radius: i32,
) -> bool {
    if is_empty_or_water_or_lava_at(level, center) {
        return false;
    }

    // `float arcLength = 6.0F; float angleIncrement = 6.0F / xzRadius;`
    let _arc_length = 6.0f32;
    let angle_increment = 6.0f32 / xz_radius as f32;
    // `for (float angle = 0.0F; angle < 6.2831855F; angle += angleIncrement)`
    // float accumulation is observable.
    let mut angle = 0.0f32;
    while angle < 6.2831855f32 {
        // `(int)(Mth.cos(angle) * xzRadius)`; `Mth.cos`/`sin` are the
        // `Mth` sine-table functions.
        let dx = (mth::cos(angle as f64) * xz_radius as f32) as i32;
        let dz = (mth::sin(angle as f64) * xz_radius as f32) as i32;
        if is_empty_or_water_or_lava_at(level, center.offset(dx, 0, dz)) {
            return false;
        }
        angle += angle_increment;
    }

    true
}

struct DripstoneLut {
    water_block: Block,
    water_default: BlockState,
    lava_block: Block,
    pointed_dripstone_block: Block,
    /// `[dir_idx (0=down,1=up)][thickness (0..5)][waterlogged (0..2)]`
    pointed_states: [[[BlockState; 2]; 5]; 2],
    base_stone_overworld: &'static [u64],
}

static DRIPSTONE_LUT: std::sync::LazyLock<DripstoneLut> = std::sync::LazyLock::new(|| {
    let water_block = Block::from_name("minecraft:water").unwrap();
    let lava_block = Block::from_name("minecraft:lava").unwrap();
    let pointed_dripstone_block = Block::from_name("minecraft:pointed_dripstone").unwrap();
    let base_default = pointed_dripstone_block.default_state();
    let mut pointed_states = [[[base_default; 2]; 5]; 2];
    let dirs = [Direction::Down, Direction::Up];
    let thicknesses = [
        SpeleothemThickness::TipMerge,
        SpeleothemThickness::Tip,
        SpeleothemThickness::Frustum,
        SpeleothemThickness::Middle,
        SpeleothemThickness::Base,
    ];
    for (di, &dir) in dirs.iter().enumerate() {
        for (ti, &th) in thicknesses.iter().enumerate() {
            let s = blocks::set_props(
                base_default,
                &[
                    ("vertical_direction", dir.name()),
                    ("thickness", th.name()),
                ],
            );
            pointed_states[di][ti][0] = blocks::set_prop(s, "waterlogged", "false");
            pointed_states[di][ti][1] = blocks::set_prop(s, "waterlogged", "true");
        }
    }
    DripstoneLut {
        water_block,
        water_default: water_block.default_state(),
        lava_block,
        pointed_dripstone_block,
        pointed_states,
        base_stone_overworld: mc_data::tags::block_bitset("minecraft:base_stone_overworld")
            .unwrap_or(&[]),
    }
});

/// `SpeleothemUtils.isEmptyOrWater(BlockState)`.
#[inline(always)]
pub(crate) fn is_empty_or_water(state: BlockState) -> bool {
    state.is_air() || state.block() == DRIPSTONE_LUT.water_block
}

/// `SpeleothemUtils.isNeitherEmptyNorWater`.
#[inline(always)]
pub(crate) fn is_neither_empty_nor_water(state: BlockState) -> bool {
    !state.is_air() && state.block() != DRIPSTONE_LUT.water_block
}

/// `SpeleothemUtils.isEmptyOrWaterOrLava(BlockState)`
#[inline(always)]
pub(crate) fn is_empty_or_water_or_lava(state: BlockState) -> bool {
    let lut = &*DRIPSTONE_LUT;
    state.is_air() || state.block() == lut.water_block || state.block() == lut.lava_block
}

/// `SpeleothemUtils.isEmptyOrWater(LevelAccessor, BlockPos)`
pub(crate) fn is_empty_or_water_at(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    is_empty_or_water(level.get_block_state(pos))
}

/// `SpeleothemUtils.isEmptyOrWaterOrLava(LevelAccessor, BlockPos)`
pub(crate) fn is_empty_or_water_or_lava_at(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    is_empty_or_water_or_lava(level.get_block_state(pos))
}

/// `SpeleothemUtils.buildBaseToTipColumn`.
pub(crate) fn build_base_to_tip_column(
    direction: Direction,
    total_length: i32,
    merged_tip: bool,
    consumer: &mut dyn FnMut(BlockState),
    pointed_block: Block,
) {
    if total_length >= 3 {
        consumer(create_pointed_block(direction, SpeleothemThickness::Base, pointed_block));
        for _ in 0..total_length - 3 {
            consumer(create_pointed_block(direction, SpeleothemThickness::Middle, pointed_block));
        }
    }

    if total_length >= 2 {
        consumer(create_pointed_block(direction, SpeleothemThickness::Frustum, pointed_block));
    }

    if total_length >= 1 {
        let thickness = if merged_tip {
            SpeleothemThickness::TipMerge
        } else {
            SpeleothemThickness::Tip
        };
        consumer(create_pointed_block(direction, thickness, pointed_block));
    }
}

/// `SpeleothemUtils.growSpeleothem`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn grow_speleothem(
    level: &mut dyn FeatureLevel,
    start_pos: BlockPos,
    tip_direction: Direction,
    height: i32,
    merged_tip: bool,
    base_block: Block,
    pointed_block: Block,
    replaceable_blocks: &BlockSet,
) {
    grow_speleothem_with_options(
        level,
        start_pos,
        tip_direction,
        height,
        merged_tip,
        base_block,
        pointed_block,
        replaceable_blocks,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn grow_speleothem_with_options(
    level: &mut dyn FeatureLevel,
    start_pos: BlockPos,
    tip_direction: Direction,
    height: i32,
    merged_tip: bool,
    base_block: Block,
    pointed_block: Block,
    replaceable_blocks: &BlockSet,
    set_attached_base: bool,
) {
    if !is_base(
        level.get_block_state(start_pos.relative(tip_direction.opposite())),
        base_block,
        replaceable_blocks,
    ) {
        return;
    }

    let mut pos = start_pos;
    let mut first = true;
    let lut = &*DRIPSTONE_LUT;
    let fast_pointed = !set_attached_base && pointed_block == lut.pointed_dripstone_block;
    if fast_pointed {
        let di = usize::from(tip_direction == Direction::Up);
        let mut emit = |thickness: SpeleothemThickness| {
            let waterlogged = usize::from(level.get_fluid_state(pos).is_water());
            let state = lut.pointed_states[di][thickness as usize][waterlogged];
            level.set_block(pos, state, 2);
            pos = pos.relative(tip_direction);
        };
        if height >= 3 {
            emit(SpeleothemThickness::Base);
            for _ in 0..height - 3 {
                emit(SpeleothemThickness::Middle);
            }
        }
        if height >= 2 {
            emit(SpeleothemThickness::Frustum);
        }
        if height >= 1 {
            emit(if merged_tip {
                SpeleothemThickness::TipMerge
            } else {
                SpeleothemThickness::Tip
            });
        }
        return;
    }
    build_base_to_tip_column(
        tip_direction,
        height,
        merged_tip,
        &mut |state: BlockState| {
            // `state.setValue(PointedDripstoneBlock.WATERLOGGED, level.isWaterAt(pos))`
            // `isWaterAt` = `FluidTags.WATER.test`.
            let state = if state.block() == pointed_block {
                let waterlogged = level.get_fluid_state(pos).is_water();
                let mut s = blocks::set_prop(
                    state,
                    "waterlogged",
                    if waterlogged { "true" } else { "false" },
                );
                if first && set_attached_base {
                    if let Some(attached) = s.with_property("attached", "true") {
                        s = attached;
                    }
                }
                s
            } else {
                state
            };
            first = false;

            // `level.setBlock(pos, state, 2)`.
            level.set_block(pos, state, 2);
            pos = pos.relative(tip_direction);
        },
        pointed_block,
    );
}

/// `SpeleothemUtils.placeBaseBlockIfPossible`.
pub(crate) fn place_base_block_if_possible(
    level: &mut dyn FeatureLevel,
    pos: BlockPos,
    base_block: Block,
    replaceable_blocks: &BlockSet,
) -> bool {
    let state = level.get_block_state(pos);
    if replaceable_blocks.matches_state(state) {
        level.set_block(pos, base_block.default_state(), 2);
        true
    } else {
        false
    }
}

/// `SpeleothemUtils.createPointedBlock`.
///
/// `PointedDripstoneBlock.TIP_DIRECTION` is `BlockStateProperties.VERTICAL_DIRECTION`
/// and `SpeleothemBlock.THICKNESS` is `BlockStateProperties.SPELEOTHEM_THICKNESS`
fn create_pointed_block(
    direction: Direction,
    thickness: SpeleothemThickness,
    pointed_block: Block,
) -> BlockState {
    blocks::set_props(
        pointed_block.default_state(),
        &[
            ("vertical_direction", direction.name()),
            ("thickness", thickness.name()),
        ],
    )
}

/// `SpeleothemUtils.isBaseOrLava`.
#[inline(always)]
pub(crate) fn is_base_or_lava(
    state: BlockState,
    base_block: Block,
    replaceable_blocks: &BlockSet,
) -> bool {
    is_base(state, base_block, replaceable_blocks) || state.block() == DRIPSTONE_LUT.lava_block
}

/// `SpeleothemUtils.isBase`.
pub(crate) fn is_base(state: BlockState, base_block: Block, replaceable_blocks: &BlockSet) -> bool {
    state.block() == base_block || replaceable_blocks.matches_state(state)
}

// ---------------------------------------------------------------------------
// `SpeleothemBlock` placement/thickness statics — the 26.2 base of `PointedDripstoneBlock`.
// ---------------------------------------------------------------------------

/// `state.getValue(SpeleothemBlock.THICKNESS)`.
pub fn get_speleothem_thickness(state: BlockState) -> SpeleothemThickness {
    SpeleothemThickness::parse(
        state
            .property("thickness")
            .expect("speleothem always has the `thickness` property"),
    )
}

/// `SpeleothemBlock.isSpeleothemWithDirection`:
/// `is(BlockTags.SPELEOTHEMS) && TIP_DIRECTION == tipDirection`.
pub fn is_speleothem_with_direction(state: BlockState, tip_direction: Direction) -> bool {
    blocks::is_in_tag(state, "minecraft:speleothems")
        && state.property("vertical_direction") == Some(tip_direction.name())
}

/// `SpeleothemBlock.isTip`.
pub fn is_tip(state: BlockState, include_merged_tip: bool) -> bool {
    if !blocks::is_in_tag(state, "minecraft:speleothems") {
        return false;
    }

    let thickness = get_speleothem_thickness(state);
    thickness == SpeleothemThickness::Tip
        || (include_merged_tip && thickness == SpeleothemThickness::TipMerge)
}

/// `SpeleothemBlock.isUnmergedTipWithDirection`.
/// `speleothem` is the owning block (`this`), i.e. the feature's `pointed_block`;
/// pointed dripstone and sulfur spike share these helpers.
pub fn is_unmerged_tip_with_direction(
    state: BlockState,
    tip_direction: Direction,
    speleothem: Block,
) -> bool {
    is_tip(state, false)
        && state.property("vertical_direction") == Some(tip_direction.name())
        && state.block() == speleothem
}

/// `SpeleothemBlock.isStalactite`.
pub fn is_stalactite(state: BlockState) -> bool {
    is_speleothem_with_direction(state, Direction::Down)
}

/// `SpeleothemBlock.isStalagmite`.
pub fn is_stalagmite(state: BlockState) -> bool {
    is_speleothem_with_direction(state, Direction::Up)
}

/// `SpeleothemBlock.isValidSpeleothemPlacement`,
/// with `behindState.is(this)` bound to the owning block `speleothem`.
pub fn is_valid_speleothem_placement(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    tip_direction: Direction,
    speleothem: Block,
) -> bool {
    let behind_pos = pos.relative(tip_direction.opposite());
    let behind_state = level.get_block_state(behind_pos);
    blocks::is_face_sturdy(behind_state, tip_direction)
        || (is_speleothem_with_direction(behind_state, tip_direction)
            && behind_state.block() == speleothem)
}

/// `SpeleothemBlock.calculateTipDirection`.
pub fn calculate_tip_direction(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    default_tip_direction: Direction,
    speleothem: Block,
) -> Option<Direction> {
    if is_valid_speleothem_placement(level, pos, default_tip_direction, speleothem) {
        return Some(default_tip_direction);
    }
    if !is_valid_speleothem_placement(level, pos, default_tip_direction.opposite(), speleothem) {
        return None;
    }
    Some(default_tip_direction.opposite())
}

/// `SpeleothemBlock.calculateSpeleothemThickness`,
/// with `inFrontState.is(this)` bound to the owning block `speleothem`.
pub fn calculate_speleothem_thickness(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    tip_direction: Direction,
    merge_opposing_tips: bool,
    speleothem: Block,
) -> SpeleothemThickness {
    let base_direction = tip_direction.opposite();
    let in_front_state = level.get_block_state(pos.relative(tip_direction));
    if is_speleothem_with_direction(in_front_state, base_direction)
        && in_front_state.block() == speleothem
    {
        return if !merge_opposing_tips
            && get_speleothem_thickness(in_front_state) != SpeleothemThickness::TipMerge
        {
            SpeleothemThickness::Tip
        } else {
            SpeleothemThickness::TipMerge
        };
    }
    if !is_speleothem_with_direction(in_front_state, tip_direction) {
        return SpeleothemThickness::Tip;
    }

    let in_front_thickness = get_speleothem_thickness(in_front_state);
    if in_front_thickness != SpeleothemThickness::Tip
        && in_front_thickness != SpeleothemThickness::TipMerge
    {
        let behind_state = level.get_block_state(pos.relative(base_direction));
        if !is_speleothem_with_direction(behind_state, tip_direction) {
            SpeleothemThickness::Base
        } else {
            SpeleothemThickness::Middle
        }
    } else {
        SpeleothemThickness::Frustum
    }
}

/// `SpeleothemBlock.isFreeHangingStalactite`.
/// Replaces the 26.1.2 `PointedDripstoneBlock.canDrip` (26.1.2 tree
/// ), which 26.2 removed in favour of
/// this predicate (same body).
pub fn is_free_hanging_stalactite(state: BlockState) -> bool {
    is_stalactite(state)
        && get_speleothem_thickness(state) == SpeleothemThickness::Tip
        && state.property("waterlogged") == Some("false")
}

// ---------------------------------------------------------------------------
// `SpeleothemClusterConfiguration`
// ---------------------------------------------------------------------------

/// 26.4 `SpeleothemClusterConfiguration.placement_options.placement_mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SpeleothemPlacementMode {
    #[default]
    FloorAndCeiling,
    FloorOnly,
    CeilingOnly,
}

/// 26.4 `SpeleothemClusterConfiguration.placement_options.base_block_transformer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BaseBlockTransformer {
    #[default]
    None,
    SetAttached,
}

/// 26.4 `SpeleothemClusterConfiguration.placement_options`.
#[derive(Clone, Copy, Debug)]
pub struct SpeleothemPlacementOptions {
    pub allow_water_placement: bool,
    pub placement_mode: SpeleothemPlacementMode,
    pub base_block_transformer: BaseBlockTransformer,
}

impl Default for SpeleothemPlacementOptions {
    fn default() -> Self {
        Self {
            allow_water_placement: true,
            placement_mode: SpeleothemPlacementMode::FloorAndCeiling,
            base_block_transformer: BaseBlockTransformer::None,
        }
    }
}

impl SpeleothemPlacementOptions {
    pub fn parse(v: Option<&Value>) -> Self {
        let Some(obj) = v.and_then(Value::as_object) else {
            return Self::default();
        };
        let allow_water_placement = obj
            .get("allow_water_placement")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let placement_mode = match obj.get("placement_mode").and_then(Value::as_str) {
            None | Some("floor_and_ceiling") => SpeleothemPlacementMode::FloorAndCeiling,
            Some("floor_only") => SpeleothemPlacementMode::FloorOnly,
            Some("ceiling_only") => SpeleothemPlacementMode::CeilingOnly,
            Some(other) => panic!("unknown speleothem placement_mode {other}"),
        };
        let base_block_transformer = match obj.get("base_block_transformer").and_then(Value::as_str) {
            None | Some("none") => BaseBlockTransformer::None,
            Some("set_attached") => BaseBlockTransformer::SetAttached,
            Some(other) => panic!("unknown speleothem base_block_transformer {other}"),
        };
        Self {
            allow_water_placement,
            placement_mode,
            base_block_transformer,
        }
    }
}

/// `SpeleothemClusterConfiguration`.
#[derive(Clone, Debug)]
pub struct SpeleothemClusterConfiguration {
    /// `BlockState.CODEC` `base_block`, read through `getBlock()`
    pub base_block: Block,
    /// `BlockState.CODEC` `pointed_block`, read through `getBlock()`
    pub pointed_block: Block,
    /// `RegistryCodecs.homogeneousList(Registries.BLOCK)` `replaceable_blocks`
    pub replaceable_blocks: BlockSet,
    /// `Codec.intRange(1, 512)`.
    pub floor_to_ceiling_search_range: i32,
    /// `IntProviders.codec(1, 128)`.
    pub height: IntProvider,
    /// `IntProviders.codec(1, 128)`.
    pub radius: IntProvider,
    /// `Codec.intRange(0, 64)`.
    pub max_stalagmite_stalactite_height_diff: i32,
    /// `Codec.intRange(1, 64)`.
    pub height_deviation: i32,
    /// `IntProviders.codec(0, 128)`.
    pub speleothem_block_layer_thickness: IntProvider,
    /// `FloatProviders.codec(0.0F, 2.0F)`.
    pub density: FloatProvider,
    /// `FloatProviders.codec(0.0F, 2.0F)`.
    pub wetness: FloatProvider,
    /// `Codec.floatRange(0.0F, 1.0F)`.
    pub chance_of_speleothem_at_max_distance_from_center: f32,
    /// `Codec.intRange(1, 64)`.
    pub max_distance_from_edge_affecting_chance_of_speleothem: i32,
    /// `Codec.intRange(1, 64)`.
    pub max_distance_from_center_affecting_height_bias: i32,
    /// 26.4 `placement_options` (defaults to 26.3 floor+ceiling / water allowed / none).
    pub placement_options: SpeleothemPlacementOptions,
}

impl SpeleothemClusterConfiguration {
    /// `SpeleothemClusterConfiguration.CODEC`.
    pub fn parse(v: &Value) -> Self {
        Self {
            base_block: blocks::state_from_json(&v["base_block"]).block(),
            pointed_block: blocks::state_from_json(&v["pointed_block"]).block(),
            replaceable_blocks: BlockSet::parse(&v["replaceable_blocks"]),
            floor_to_ceiling_search_range: v["floor_to_ceiling_search_range"]
                .as_i64()
                .unwrap() as i32,
            height: IntProvider::parse(&v["height"]),
            radius: IntProvider::parse(&v["radius"]),
            max_stalagmite_stalactite_height_diff: v["max_stalagmite_stalactite_height_diff"]
                .as_i64()
                .unwrap() as i32,
            height_deviation: v["height_deviation"].as_i64().unwrap() as i32,
            speleothem_block_layer_thickness: IntProvider::parse(
                &v["speleothem_block_layer_thickness"],
            ),
            density: FloatProvider::parse(&v["density"]),
            wetness: FloatProvider::parse(&v["wetness"]),
            chance_of_speleothem_at_max_distance_from_center:
                v["chance_of_speleothem_at_max_distance_from_center"]
                    .as_f64()
                    .unwrap() as f32,
            max_distance_from_edge_affecting_chance_of_speleothem:
                v["max_distance_from_edge_affecting_chance_of_speleothem"]
                    .as_i64()
                    .unwrap() as i32,
            max_distance_from_center_affecting_height_bias: v
                ["max_distance_from_center_affecting_height_bias"]
                .as_i64()
                .unwrap() as i32,
            placement_options: SpeleothemPlacementOptions::parse(v.get("placement_options")),
        }
    }
}

/// `SpeleothemClusterFeature.place`.
pub fn place_speleothem_cluster(
    ctx: &mut FeaturePlaceContext,
    config: &SpeleothemClusterConfiguration,
) -> bool {
    let origin = ctx.origin;
    let origin_ok = if config.placement_options.allow_water_placement {
        is_empty_or_water_at(&*ctx.level, origin)
    } else {
        blocks::is_air(ctx.level.get_block_state(origin))
    };
    if !origin_ok {
        return false;
    }

    let height = config.height.sample(ctx.random);
    let wetness = config.wetness.sample(ctx.random);
    let density = config.density.sample(ctx.random);
    let x_radius = config.radius.sample(ctx.random);
    let z_radius = config.radius.sample(ctx.random);

    static CLUSTER_OUT: std::sync::LazyLock<Option<String>> =
        std::sync::LazyLock::new(|| std::env::var("BEICHEN_CLUSTER_OUT").ok());
    let cluster_out = CLUSTER_OUT.as_deref();
    for dx in -x_radius..=x_radius {
        for dz in -z_radius..=z_radius {
            let chance_of_stalagmite_or_stalactite =
                get_chance_of_stalagmite_or_stalactite(x_radius, z_radius, dx, dz, config);
            let pos = origin.offset(dx, 0, dz);
            place_column(
                ctx.level,
                ctx.random,
                pos,
                dx,
                dz,
                wetness,
                chance_of_stalagmite_or_stalactite,
                height,
                density,
                config,
            );
            // Debug hook (BEICHEN_CLUSTER_OUT): the same `COL` line the
            // patched oracle writes to `<trace-dir>/cluster-debug.txt`, so the
            // per-column draw deltas and the column sequence can be diffed.
            if let Some(path) = cluster_out {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                {
                    let _ = writeln!(
                        f,
                        "COL {} {} {} {} {} rng={}",
                        origin.x,
                        origin.y,
                        origin.z,
                        dx,
                        dz,
                        ctx.random.draw_count().unwrap_or(-1)
                    );
                }
            }
        }
    }

    true
}

/// `SpeleothemClusterFeature.placeColumn`.
#[allow(clippy::too_many_arguments)]
fn place_column(
    level: &mut dyn FeatureLevel,
    random: &mut dyn Rng,
    pos: BlockPos,
    dx: i32,
    dz: i32,
    chance_of_water: f32,
    chance_of_stalagmite_or_stalactite: f64,
    cluster_height: i32,
    density: f32,
    config: &SpeleothemClusterConfiguration,
) {
    let opts = config.placement_options;
    let allow_ceiling = opts.placement_mode != SpeleothemPlacementMode::FloorOnly;
    let allow_floor = opts.placement_mode != SpeleothemPlacementMode::CeilingOnly;
    let set_attached = opts.base_block_transformer == BaseBlockTransformer::SetAttached;

    let Some(base_column) = Column::scan(
        &*level,
        pos,
        config.floor_to_ceiling_search_range,
        |s: BlockState| {
            if opts.allow_water_placement {
                is_empty_or_water(s)
            } else {
                blocks::is_air(s)
            }
        },
        |s: BlockState| {
            if opts.allow_water_placement {
                is_neither_empty_nor_water(s)
            } else {
                !blocks::is_air(s)
            }
        },
    ) else {
        return;
    };

    let ceiling = base_column.get_ceiling().filter(|_| allow_ceiling);
    let base_floor = base_column.get_floor().filter(|_| allow_floor);
    if ceiling.is_none() && base_floor.is_none() {
        return;
    }

    let want_pool = opts.allow_water_placement && random.next_float() < chance_of_water;
    let column = if want_pool
        && base_floor.is_some()
        && can_place_pool(&*level, pos.at_y(base_floor.unwrap()), config)
    {
        let base_floor_y = base_floor.unwrap();
        let column = base_column.with_floor(Some(base_floor_y - 1));
        // `level.setBlock(pos.atY(baseFloorY), Blocks.WATER.defaultBlockState(), 2)`
        level.set_block(pos.at_y(base_floor_y), DRIPSTONE_LUT.water_default, 2);
        column
    } else {
        base_column
    };

    let physical_floor = column.get_floor();
    let floor = physical_floor.filter(|_| allow_floor);
    let want_stalactite = random.next_double() < chance_of_stalagmite_or_stalactite;
    let stalactite_height = if ceiling.is_some()
        && want_stalactite
        && !is_lava(&*level, pos.at_y(ceiling.unwrap()))
    {
        let ceiling_thickness = config.speleothem_block_layer_thickness.sample(random);
        replace_blocks_with_base_blocks(
            level,
            pos.at_y(ceiling.unwrap()),
            ceiling_thickness,
            Direction::Up,
            config,
        );
        let max_height_for_this_column = match physical_floor {
            Some(f) => cluster_height.min(ceiling.unwrap() - f),
            None => cluster_height,
        };
        get_column_speleothem_height(random, dx, dz, density, max_height_for_this_column, config)
    } else {
        0
    };

    let want_stalagmite = random.next_double() < chance_of_stalagmite_or_stalactite;
    let stalagmite_height = if floor.is_some()
        && want_stalagmite
        && !is_lava(&*level, pos.at_y(floor.unwrap()))
    {
        let floor_thickness = config.speleothem_block_layer_thickness.sample(random);
        replace_blocks_with_base_blocks(
            level,
            pos.at_y(floor.unwrap()),
            floor_thickness,
            Direction::Down,
            config,
        );
        if ceiling.is_some() {
            0.max(
                stalactite_height
                    + random_between_inclusive(
                        random,
                        -config.max_stalagmite_stalactite_height_diff,
                        config.max_stalagmite_stalactite_height_diff,
                    ),
            )
        } else {
            get_column_speleothem_height(random, dx, dz, density, cluster_height, config)
        }
    } else {
        0
    };

    let (actual_stalactite_height, actual_stalagmite_height) = if ceiling.is_some()
        && floor.is_some()
        && ceiling.unwrap() - stalactite_height <= floor.unwrap() + stalagmite_height
    {
        let floor_y = floor.unwrap();
        let ceiling_y = ceiling.unwrap();
        let lowest_stalactite_bottom = (ceiling_y - stalactite_height).max(floor_y + 1);
        let highest_stalagmite_top = (floor_y + stalagmite_height).min(ceiling_y - 1);
        let actual_stalactite_bottom = random_between_inclusive(
            random,
            lowest_stalactite_bottom,
            highest_stalagmite_top + 1,
        );
        let actual_stalagmite_top = actual_stalactite_bottom - 1;
        (
            ceiling_y - actual_stalactite_bottom,
            actual_stalagmite_top - floor_y,
        )
    } else {
        (stalactite_height, stalagmite_height)
    };

    let merge_tips = random.next_boolean()
        && actual_stalactite_height > 0
        && actual_stalagmite_height > 0
        && column.get_height().is_some()
        && actual_stalactite_height + actual_stalagmite_height == column.get_height().unwrap();
    if ceiling.is_some() {
        grow_speleothem_with_options(
            level,
            pos.at_y(ceiling.unwrap() - 1),
            Direction::Down,
            actual_stalactite_height,
            merge_tips,
            config.base_block,
            config.pointed_block,
            &config.replaceable_blocks,
            set_attached,
        );
    }
    if floor.is_some() {
        grow_speleothem_with_options(
            level,
            pos.at_y(floor.unwrap() + 1),
            Direction::Up,
            actual_stalagmite_height,
            merge_tips,
            config.base_block,
            config.pointed_block,
            &config.replaceable_blocks,
            set_attached,
        );
    }
}

/// `SpeleothemClusterFeature.isLava`.
#[inline]
fn is_lava(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    level.get_block_state(pos).block() == DRIPSTONE_LUT.lava_block
}

/// `SpeleothemClusterFeature.getSpeleothemHeight`
/// Renamed from the vanilla method
/// because `SpeleothemUtils.getSpeleothemHeight` owns the bare name.
fn get_column_speleothem_height(
    random: &mut dyn Rng,
    dx: i32,
    dz: i32,
    density: f32,
    max_height: i32,
    config: &SpeleothemClusterConfiguration,
) -> i32 {
    if random.next_float() > density {
        return 0;
    }

    let distance_from_center = dx.abs() + dz.abs();
    // `(float)Mth.clampedMap(int value, double fromMin, double fromMax,
    // double toMin, double toMax)`: `maxHeight / 2.0` is
    // a `double` division, the result widens back to `float`.
    let height_mean = mth::clamped_map(
        distance_from_center as f64,
        0.0,
        config.max_distance_from_center_affecting_height_bias as f64,
        max_height as f64 / 2.0,
        0.0,
    ) as f32;
    // `randomBetweenBiased(random, 0.0F, maxHeight, heightMean, heightDeviation)`
    // then `(int)`.
    random_between_biased(
        random,
        0.0,
        max_height as f32,
        height_mean,
        config.height_deviation as f32,
    ) as i32
}

/// `SpeleothemClusterFeature.canPlacePool`.
fn can_place_pool(level: &dyn FeatureLevel, pos: BlockPos, config: &SpeleothemClusterConfiguration) -> bool {
    let state = level.get_block_state(pos);
    if state.block() == DRIPSTONE_LUT.water_block
        || state.block() == config.base_block
        || state.block() == config.pointed_block
    {
        return false;
    }

    // `level.getBlockState(pos.above(1)).getFluidState().is(FluidTags.WATER)`.
    if blocks::fluid_state_of(level.get_block_state(pos.above(1))).is_water() {
        return false;
    }

    for direction in HORIZONTAL_PLANE {
        if !can_be_adjacent_to_water(level, pos.relative(direction)) {
            return false;
        }
    }

    can_be_adjacent_to_water(level, pos.below(1))
}

/// `SpeleothemClusterFeature.canBeAdjacentToWater`
#[inline]
fn can_be_adjacent_to_water(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let state = level.get_block_state(pos);
    mc_data::tags::bitset_contains(DRIPSTONE_LUT.base_stone_overworld, state.block().0)
        || blocks::fluid_state_of(state).is_water()
}

/// `SpeleothemClusterFeature.replaceBlocksWithBaseBlocks`
fn replace_blocks_with_base_blocks(
    level: &mut dyn FeatureLevel,
    first_pos: BlockPos,
    max_count: i32,
    direction: Direction,
    config: &SpeleothemClusterConfiguration,
) {
    let mut pos = first_pos;
    for _ in 0..max_count {
        if !place_base_block_if_possible(level, pos, config.base_block, &config.replaceable_blocks) {
            return;
        }
        pos = pos.relative(direction);
    }
}

/// `SpeleothemClusterFeature.getChanceOfStalagmiteOrStalactite`
fn get_chance_of_stalagmite_or_stalactite(
    x_radius: i32,
    z_radius: i32,
    dx: i32,
    dz: i32,
    config: &SpeleothemClusterConfiguration,
) -> f64 {
    let x_distance_from_edge = x_radius - dx.abs();
    let z_distance_from_edge = z_radius - dz.abs();
    let distance_from_edge = x_distance_from_edge.min(z_distance_from_edge);
    // `Mth.clampedMap(float, float, float, float, float)`:
    // the `int` distance and `int` config field widen to `float`, and the
    // `float` result widens back to the method's `double` return type.
    clamped_map_f32(
        distance_from_edge as f32,
        0.0,
        config.max_distance_from_edge_affecting_chance_of_speleothem as f32,
        config.chance_of_speleothem_at_max_distance_from_center,
        1.0,
    ) as f64
}

/// `SpeleothemClusterFeature.randomBetweenBiased`
fn random_between_biased(
    random: &mut dyn Rng,
    min: f32,
    max_exclusive: f32,
    mean: f32,
    deviation: f32,
) -> f32 {
    // `ClampedNormalFloat.sample(random, mean, deviation, min, max)`
    //  = `Mth.clamp(Mth.normal(random, mean,
    // deviation), min, max)`; `Mth.normal`, `Mth.clamp`
    // float = `value < min? min: Math.min(value, max)`.
    let value = normal(random, mean, deviation);
    if value < min {
        min
    } else {
        // `Math.min(float, float)` — widen/compare/narrow is exact for `f32`
        // and keeps Java's NaN and signed-zero rules.
        mth::java_min(value as f64, max_exclusive as f64) as f32
    }
}

/// `Mth.clampedMap(float, float, float, float, float)` =
/// `clampedLerp(inverseLerp(value, fromMin, fromMax), toMin, toMax)` in `float`
fn clamped_map_f32(value: f32, from_min: f32, from_max: f32, to_min: f32, to_max: f32) -> f32 {
    let factor = (value - from_min) / (from_max - from_min);
    if factor < 0.0 {
        to_min
    } else if factor > 1.0 {
        to_max
    } else {
        to_min + factor * (to_max - to_min)
    }
}

/// `Mth.randomBetween(random, min, maxExclusive)` — unlike
/// `Mth.nextFloat` there is no `min >= max` short-circuit.
fn random_between_f32(random: &mut dyn Rng, min: f32, max_exclusive: f32) -> f32 {
    random.next_float() * (max_exclusive - min) + min
}

// ---------------------------------------------------------------------------
// `LargeDripstoneConfiguration`
// ---------------------------------------------------------------------------

/// `LargeDripstoneConfiguration` / 26.4 `LargeSpeleothemConfiguration`.
#[derive(Clone, Debug)]
pub struct LargeDripstoneConfiguration {
    /// 26.4 `base_block` (`BlockState.CODEC`, defaults to `minecraft:dripstone_block`
    /// for 26.3 `minecraft:large_dripstone` compatibility).
    pub base_block: Block,
    /// `RegistryCodecs.homogeneousList(Registries.BLOCK)` `replaceable_blocks`,
    /// required.
    pub replaceable_blocks: BlockSet,
    /// `Codec.intRange(1, 512).optionalFieldOf(…, 30)`
    pub floor_to_ceiling_search_range: i32,
    /// `IntProviders.codec(1, 16)`.
    pub column_radius: IntProvider,
    /// `FloatProviders.codec(0.0F, 20.0F)`.
    pub height_scale: FloatProvider,
    /// `Codec.floatRange(0.1F, 1.0F)`.
    pub max_column_radius_to_cave_height_ratio: f32,
    /// `FloatProviders.codec(0.1F, 10.0F)`.
    pub stalactite_bluntness: FloatProvider,
    /// `FloatProviders.codec(0.1F, 10.0F)`.
    pub stalagmite_bluntness: FloatProvider,
    /// `FloatProviders.codec(0.0F, 2.0F)`.
    pub wind_speed: FloatProvider,
    /// `Codec.intRange(0, 100)`.
    pub min_radius_for_wind: i32,
    /// `Codec.floatRange(0.0F, 5.0F)`.
    pub min_bluntness_for_wind: f32,
}

impl LargeDripstoneConfiguration {
    /// `LargeDripstoneConfiguration.CODEC`
    pub fn parse(v: &Value) -> Self {
        let base_block = v
            .get("base_block")
            .filter(|b| !b.is_null())
            .map(|b| blocks::state_from_json(b).block())
            .unwrap_or_else(|| blocks::block("minecraft:dripstone_block").block());
        Self {
            base_block,
            replaceable_blocks: BlockSet::parse(&v["replaceable_blocks"]),
            floor_to_ceiling_search_range: v["floor_to_ceiling_search_range"]
                .as_i64()
                .unwrap_or(30) as i32,
            column_radius: IntProvider::parse(&v["column_radius"]),
            height_scale: FloatProvider::parse(&v["height_scale"]),
            max_column_radius_to_cave_height_ratio: v["max_column_radius_to_cave_height_ratio"]
                .as_f64()
                .unwrap() as f32,
            stalactite_bluntness: FloatProvider::parse(&v["stalactite_bluntness"]),
            stalagmite_bluntness: FloatProvider::parse(&v["stalagmite_bluntness"]),
            wind_speed: FloatProvider::parse(&v["wind_speed"]),
            min_radius_for_wind: v["min_radius_for_wind"].as_i64().unwrap() as i32,
            min_bluntness_for_wind: v["min_bluntness_for_wind"].as_f64().unwrap() as f32,
        }
    }
}

/// `LargeDripstoneFeature.place`.
pub fn place_large_dripstone(
    ctx: &mut FeaturePlaceContext,
    config: &LargeDripstoneConfiguration,
) -> bool {
    let origin = ctx.origin;
    if !is_empty_or_water_at(&*ctx.level, origin) {
        return false;
    }

    let base_block = config.base_block;
    let Some(column) = Column::scan(
        &*ctx.level,
        origin,
        config.floor_to_ceiling_search_range,
        is_empty_or_water,
        |state: BlockState| {
            is_base_or_lava(state, base_block, &config.replaceable_blocks)
        },
    ) else {
        return false;
    };
    let Column::Range { floor, ceiling } = column else {
        return false;
    };
    let column_height = ceiling - floor - 1;
    if column_height < 4 {
        return false;
    }

    // `(int)(columnRange.height() * maxColumnRadiusToCaveHeightRatio)` — the
    // `int` height widens to `float` and the product truncates.
    let max_column_radius_based_on_column_height =
        (column_height as f32 * config.max_column_radius_to_cave_height_ratio) as i32;
    // `Mth.clamp(int, int, int)` = `Math.min(Math.max(value, min), max)`
    let max_column_radius = max_column_radius_based_on_column_height
        .max(config.column_radius.min_inclusive())
        .min(config.column_radius.max_inclusive());
    // `Mth.randomBetweenInclusive(random, minInclusive, maxColumnRadius)`
    let radius = random_between_inclusive(
        ctx.random,
        config.column_radius.min_inclusive(),
        max_column_radius,
    );

    let mut stalactite = make_dripstone(
        origin.at_y(ceiling - 1),
        false,
        ctx.random,
        radius,
        &config.stalactite_bluntness,
        &config.height_scale,
    );
    let mut stalagmite = make_dripstone(
        origin.at_y(floor + 1),
        true,
        ctx.random,
        radius,
        &config.stalagmite_bluntness,
        &config.height_scale,
    );

    let wind = if stalactite.is_suitable_for_wind(config) && stalagmite.is_suitable_for_wind(config)
    {
        // `new WindOffsetter(origin.getY(), random, config.windSpeed, 16 - radius)`
        // the offset is clamped to the
        // column's `16 - radius` room (the 26.2 `maxOffset`).
        WindOffsetter::new(origin.y, ctx.random, &config.wind_speed, 16 - radius)
    } else {
        WindOffsetter::no_wind()
    };

    let stalactite_base_embedded_in_stone = stalactite
        .move_back_until_base_is_inside_stone_and_shrink_radius_if_necessary(&*ctx.level, &wind);
    let stalagmite_base_embedded_in_stone = stalagmite
        .move_back_until_base_is_inside_stone_and_shrink_radius_if_necessary(&*ctx.level, &wind);
    if stalactite_base_embedded_in_stone {
        stalactite.place_blocks(ctx.level, ctx.random, &wind, base_block);
    }
    if stalagmite_base_embedded_in_stone {
        stalagmite.place_blocks(ctx.level, ctx.random, &wind, base_block);
    }

    if DEBUG_LARGE_DRIPSTONE {
        place_debug_markers(ctx.level, origin, floor, ceiling, &wind);
    }

    true
}

/// `LargeDripstoneFeature.makeDripstone`:
/// `bluntness.sample(random)` and then `heightScale.sample(random)`, both `f32`
/// widened into the `double` fields.
fn make_dripstone(
    root: BlockPos,
    pointing_up: bool,
    random: &mut dyn Rng,
    radius: i32,
    bluntness: &FloatProvider,
    height_scale: &FloatProvider,
) -> LargeDripstone {
    let bluntness = bluntness.sample(random) as f64;
    let scale = height_scale.sample(random) as f64;
    LargeDripstone {
        root,
        pointing_up,
        radius,
        bluntness,
        scale,
    }
}

/// `LargeDripstoneFeature.placeDebugMarkers`
/// only reachable with
/// `SharedConstants.DEBUG_LARGE_DRIPSTONE`.
fn place_debug_markers(
    level: &mut dyn FeatureLevel,
    origin: BlockPos,
    floor: i32,
    ceiling: i32,
    wind: &WindOffsetter,
) {
    level.set_block(
        wind.offset(origin.at_y(ceiling - 1)),
        blocks::block("minecraft:diamond_block"),
        2,
    );
    level.set_block(
        wind.offset(origin.at_y(floor + 1)),
        blocks::block("minecraft:gold_block"),
        2,
    );

    let mut pos = origin.at_y(floor + 2);
    while pos.y < ceiling - 1 {
        let wind_adjusted_pos = wind.offset(pos);
        if is_empty_or_water_at(&*level, wind_adjusted_pos)
            || blocks::is_block(level.get_block_state(wind_adjusted_pos), "minecraft:dripstone_block")
        {
            level.set_block(
                wind_adjusted_pos,
                blocks::block("minecraft:creeper_head"),
                2,
            );
        }
        pos = pos.above(1);
    }
}

/// `LargeDripstoneFeature.LargeDripstone`.
struct LargeDripstone {
    root: BlockPos,
    pointing_up: bool,
    radius: i32,
    bluntness: f64,
    scale: f64,
}

impl LargeDripstone {
    /// `LargeDripstone.getHeight`.
    fn get_height(&self) -> i32 {
        self.get_height_at_radius(0.0)
    }

    /// `LargeDripstone.getMinY`.
    #[allow(dead_code)] // Ported for parity; the feature never reads it.
    fn get_min_y(&self) -> i32 {
        if self.pointing_up {
            self.root.y
        } else {
            self.root.y - self.get_height()
        }
    }

    /// `LargeDripstone.getMaxY`.
    #[allow(dead_code)] // Ported for parity; the feature never reads it.
    fn get_max_y(&self) -> i32 {
        if !self.pointing_up {
            self.root.y
        } else {
            self.root.y + self.get_height()
        }
    }

    /// `LargeDripstone.moveBackUntilBaseIsInsideStoneAndShrinkRadiusIfNecessary`
    fn move_back_until_base_is_inside_stone_and_shrink_radius_if_necessary(
        &mut self,
        level: &dyn FeatureLevel,
        wind: &WindOffsetter,
    ) -> bool {
        while self.radius > 1 {
            let mut new_root = self.root;
            let max_tries = 10.min(self.get_height());

            for _ in 0..max_tries {
                if blocks::is_block(level.get_block_state(new_root), "minecraft:lava") {
                    return false;
                }
                if is_circle_mostly_embedded_in_stone(level, wind.offset(new_root), self.radius) {
                    self.root = new_root;
                    return true;
                }
                new_root = new_root.relative(if self.pointing_up {
                    Direction::Down
                } else {
                    Direction::Up
                });
            }

            self.radius /= 2;
        }

        false
    }

    /// `LargeDripstone.getHeightAtRadius`.
    fn get_height_at_radius(&self, check_radius: f32) -> i32 {
        get_speleothem_height(
            check_radius as f64,
            self.radius as f64,
            self.scale,
            self.bluntness,
        ) as i32
    }

    /// `LargeDripstone.placeBlocks`.
    fn place_blocks(
        &self,
        level: &mut dyn FeatureLevel,
        random: &mut dyn Rng,
        wind: &WindOffsetter,
        base_block: Block,
    ) {
        for dx in -self.radius..=self.radius {
            for dz in -self.radius..=self.radius {
                // `Mth.sqrt(int)` resolves to `Mth.sqrt(float)` =
                // `(float)Math.sqrt((double) value)`; the
                // squares/add wrap like Java `int` overflow.
                let squared = dx
                    .wrapping_mul(dx)
                    .wrapping_add(dz.wrapping_mul(dz));
                let current_radius = mth::sqrt(squared as f64) as f32;
                if current_radius > self.radius as f32 {
                    continue;
                }

                let mut height = self.get_height_at_radius(current_radius);
                if height <= 0 {
                    continue;
                }

                // `random.nextFloat() < 0.2` — `0.2` is a `double` literal, so
                // the `float` is promoted.
                if (random.next_float() as f64) < 0.2 {
                    height = (height as f32 * random_between_f32(random, 0.8, 1.0)) as i32;
                }

                let mut pos = self.root.offset(dx, 0, dz);
                let mut has_been_out_of_stone = false;
                let max_y = if self.pointing_up {
                    // `level.getHeight(Heightmap.Types.WORLD_SURFACE_WG, x, z)`
                    level.get_height(HeightmapType::WorldSurfaceWg, pos.x, pos.z)
                } else {
                    i32::MAX // `2147483647`.
                };
                let move_direction = if self.pointing_up {
                    Direction::Up
                } else {
                    Direction::Down
                };

                let mut i = 0;
                while i < height && pos.y < max_y {
                    let wind_adjusted_pos = wind.offset(pos);
                    if is_empty_or_water_or_lava_at(&*level, wind_adjusted_pos) {
                        has_been_out_of_stone = true;
                        let block_state = if DEBUG_LARGE_DRIPSTONE {
                            blocks::block("minecraft:glass")
                        } else {
                            base_block.default_state()
                        };
                        level.set_block(wind_adjusted_pos, block_state, 2);
                    } else if has_been_out_of_stone
                        && mc_data::tags::bitset_contains(
                            DRIPSTONE_LUT.base_stone_overworld,
                            level.get_block_state(wind_adjusted_pos).block().0,
                        )
                    {
                        break;
                    }

                    pos = pos.relative(move_direction);
                    i += 1;
                }
            }
        }
    }

    /// `LargeDripstone.isSuitableForWind`
    fn is_suitable_for_wind(&self, config: &LargeDripstoneConfiguration) -> bool {
        self.radius >= config.min_radius_for_wind
            && self.bluntness >= config.min_bluntness_for_wind as f64
    }
}

/// `LargeDripstoneFeature.WindOffsetter`.
struct WindOffsetter {
    origin_y: i32,
    wind_speed: Option<Vec3>,
    /// `maxOffset`: the clamp on each offset
    /// component; `16 - radius` for a wind-carrying column.
    max_offset: i32,
}

impl WindOffsetter {
    /// `WindOffsetter(int originY, RandomSource random, FloatProvider
    /// windSpeedRange, int maxOffset)`.
    fn new(
        origin_y: i32,
        random: &mut dyn Rng,
        wind_speed_range: &FloatProvider,
        max_offset: i32,
    ) -> WindOffsetter {
        let speed = wind_speed_range.sample(random);
        // `float direction = Mth.randomBetween(random, 0.0F, 3.1415927F)`
        let direction = random_between_f32(random, 0.0, 3.1415927);
        // `new Vec3(Mth.cos(direction) * speed, 0.0, Mth.sin(direction) * speed)`
        // — the `f32` products widen into the `Vec3` `double` components.
        WindOffsetter {
            origin_y,
            wind_speed: Some(Vec3::new(
                (mth::cos(direction as f64) * speed) as f64,
                0.0,
                (mth::sin(direction as f64) * speed) as f64,
            )),
            max_offset,
        }
    }

    /// `WindOffsetter()`.
    fn no_wind() -> WindOffsetter {
        WindOffsetter {
            origin_y: 0,
            wind_speed: None,
            max_offset: 0,
        }
    }

    /// `WindOffsetter.offset`: the wind
    /// displacement per axis is `Mth.clamp(Mth.floor(...), -maxOffset, maxOffset)`.
    fn offset(&self, pos: BlockPos) -> BlockPos {
        let Some(wind_speed) = self.wind_speed else {
            return pos;
        };

        // `int dy = this.originY - pos.getY(); Vec3 totalWindAdjust =
        // this.windSpeed.scale(dy)` — `Vec3.scale` is the component-wise
        // multiply by the widened `double`.
        let dy = (self.origin_y - pos.y) as f64;
        // `Mth.clamp(int, int, int)` = `Math.min(Math.max(value, min), max)`
        let dx = mth::floor(wind_speed.x * dy)
            .max(-self.max_offset)
            .min(self.max_offset);
        let dz = mth::floor(wind_speed.z * dy)
            .max(-self.max_offset)
            .min(self.max_offset);
        pos.offset(dx, 0, dz)
    }
}

// ---------------------------------------------------------------------------
// `SpeleothemConfiguration`
// ---------------------------------------------------------------------------

/// `SpeleothemConfiguration`.
#[derive(Clone, Debug)]
pub struct SpeleothemConfiguration {
    /// `BlockState.CODEC` `base_block`, read through `getBlock()`
    pub base_block: Block,
    /// `BlockState.CODEC` `pointed_block`, read through `getBlock()`
    pub pointed_block: Block,
    /// `RegistryCodecs.homogeneousList(Registries.BLOCK)` `replaceable_blocks`
    pub replaceable_blocks: BlockSet,
    /// `Codec.floatRange(0.0F, 1.0F).optionalFieldOf("chance_of_taller_generation", 0.2F)`
    pub chance_of_taller_generation: f32,
    /// `optionalFieldOf("chance_of_directional_spread", 0.7F)`
    pub chance_of_directional_spread: f32,
    /// `optionalFieldOf("chance_of_spread_radius2", 0.5F)`
    pub chance_of_spread_radius2: f32,
    /// `optionalFieldOf("chance_of_spread_radius3", 0.5F)`
    pub chance_of_spread_radius3: f32,
}

impl SpeleothemConfiguration {
    /// `SpeleothemConfiguration.CODEC`.
    pub fn parse(v: &Value) -> Self {
        Self {
            base_block: blocks::state_from_json(&v["base_block"]).block(),
            pointed_block: blocks::state_from_json(&v["pointed_block"]).block(),
            replaceable_blocks: BlockSet::parse(&v["replaceable_blocks"]),
            chance_of_taller_generation: v["chance_of_taller_generation"]
                .as_f64()
                .unwrap_or(0.2) as f32,
            chance_of_directional_spread: v["chance_of_directional_spread"]
                .as_f64()
                .unwrap_or(0.7) as f32,
            chance_of_spread_radius2: v["chance_of_spread_radius2"]
                .as_f64()
                .unwrap_or(0.5) as f32,
            chance_of_spread_radius3: v["chance_of_spread_radius3"]
                .as_f64()
                .unwrap_or(0.5) as f32,
        }
    }
}

/// `SpeleothemFeature.place`.
pub fn place_speleothem(ctx: &mut FeaturePlaceContext, config: &SpeleothemConfiguration) -> bool {
    let pos = ctx.origin;
    let Some(tip_direction) = get_tip_direction(&*ctx.level, pos, ctx.random, config) else {
        return false;
    };

    let root_pos = pos.relative(tip_direction.opposite());
    create_patch_of_base_blocks(ctx.level, ctx.random, root_pos, config);
    let height = if ctx.random.next_float() < config.chance_of_taller_generation
        && is_empty_or_water(ctx.level.get_block_state(pos.relative(tip_direction)))
    {
        2
    } else {
        1
    };
    // `SpeleothemUtils.growSpeleothem(level, pos, tipDirection, height, false,
    // baseBlock, pointedBlock, replaceableBlocks)`.
    grow_speleothem(
        ctx.level,
        pos,
        tip_direction,
        height,
        false,
        config.base_block,
        config.pointed_block,
        &config.replaceable_blocks,
    );
    true
}

/// `SpeleothemFeature.getTipDirection`.
fn get_tip_direction(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    random: &mut dyn Rng,
    config: &SpeleothemConfiguration,
) -> Option<Direction> {
    let can_place_above = is_base(
        level.get_block_state(pos.above(1)),
        config.base_block,
        &config.replaceable_blocks,
    );
    let can_place_below = is_base(
        level.get_block_state(pos.below(1)),
        config.base_block,
        &config.replaceable_blocks,
    );
    if can_place_above && can_place_below {
        // `random.nextBoolean() ? Direction.DOWN : Direction.UP`.
        Some(if random.next_boolean() {
            Direction::Down
        } else {
            Direction::Up
        })
    } else if can_place_above {
        Some(Direction::Down)
    } else if can_place_below {
        Some(Direction::Up)
    } else {
        None
    }
}

/// `SpeleothemFeature.createPatchOfBaseBlocks`.
fn create_patch_of_base_blocks(
    level: &mut dyn FeatureLevel,
    random: &mut dyn Rng,
    pos: BlockPos,
    config: &SpeleothemConfiguration,
) {
    let base_block = config.base_block;
    let replaceable = &config.replaceable_blocks;
    place_base_block_if_possible(level, pos, base_block, replaceable);

    for direction in HORIZONTAL_PLANE {
        // `if (!(random.nextFloat() > config.chanceOfDirectionalSpread()))`.
        if random.next_float() > config.chance_of_directional_spread {
            continue;
        }
        let pos1 = pos.relative(direction);
        place_base_block_if_possible(level, pos1, base_block, replaceable);
        if random.next_float() > config.chance_of_spread_radius2 {
            continue;
        }
        let pos2 = pos1.relative(Direction::get_random(random));
        place_base_block_if_possible(level, pos2, base_block, replaceable);
        if random.next_float() > config.chance_of_spread_radius3 {
            continue;
        }
        let pos3 = pos2.relative(Direction::get_random(random));
        place_base_block_if_possible(level, pos3, base_block, replaceable);
    }
}
