//! `JigsawPlacement`
//! (491 lines): the jigsaw assembler, plus `pools/alias/**` (`pool_aliases`)
//! and `pools/DimensionPadding`.
//!
//! Free-space bookkeeping (`Shapes`/`VoxelShape` sums of AABBs) is modelled as
//! a list of axis-aligned boxes with box subtraction: `Shapes.create(bb)` is
//! one box, `Shapes.join(a, b, ONLY_FIRST)` is a subtraction, and
//! `joinIsNotEmpty(a, b, ONLY_SECOND)` is the subset test the placer performs.
//! This is set-equal to the voxel-shape implementation for the operations
//! `JigsawPlacement` performs.
//!
/// `SequencedPriorityIterator` (`SequencedPriorityIterator`) pops the
/// highest-priority, FIFO-within-priority entry. The port scans priorities
/// with a `BTreeMap` (true maximum); vanilla's hash-map
/// `switchCacheToNextHighestPrioQueue` early-breaks at `highestPrio - 1`,
/// which is always the maximum remaining priority (the queue at the old
/// `highestPrio` just emptied and is skipped), so the orders coincide.
/// Non-zero `placement_priority` IS used by `trial_chambers` jigsaws (0..=3),
/// so the supersede/resume bookkeeping must match vanilla exactly: a queue
/// that loses "highest" status keeps its items and resumes later.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use mc_data::math::{Aabb, BlockPos};
use serde_json::Value;

use crate::random_state::RandomState;
use crate::structure::piece::{rotate_state, Mirror, Rotation, StructurePiece};
use crate::structure::pool::{
    front_and_top, jigsaw_can_attach, jigsaw_front, jigsaw_top, shuffle, JigsawJunction,
    LiquidSettings, Projection, StructurePoolElement,
};
use crate::structure::registry::StructureRegistry;
use crate::structure::structures::jigsaw::MaxDistance;
use crate::structure::structures::pool_element_piece::PoolElementStructurePiece;
use crate::structure::template::{JointType, StructureTemplate};
use crate::structure::{
    BoundingBox, GenerationContext, GenerationStub, HeightAccessor, HeightmapType,
};

/// `JigsawPlacement.UNSET_HEIGHT` (`JigsawPlacement`).
const UNSET_HEIGHT: i32 = i32::MIN;

/// Env-gated placement trace (`JIGSAW_TRACE`): `1`/`all` traces every
/// structure, or `JIGSAW_TRACE=<cx>,<cz>` restricts to starts whose
/// `GenerationContext.chunk_pos` matches. Emits one line per decision in a
/// stable trace format for differential comparison.
fn trace_for(chunk_pos: mc_data::math::ChunkPos) -> bool {
    static TRACE_SPEC: std::sync::LazyLock<Option<String>> =
        std::sync::LazyLock::new(|| std::env::var("JIGSAW_TRACE").ok());
    let Some(spec) = TRACE_SPEC.as_deref() else {
        return false;
    };
    let spec = spec.trim();
    if spec.is_empty() {
        return false;
    }
    if spec == "1" || spec.eq_ignore_ascii_case("all") {
        return true;
    }
    let Some((cx, cz)) = spec.split_once(',') else {
        return false;
    };
    cx.trim().parse::<i32>().is_ok_and(|x| x == chunk_pos.x)
        && cz.trim().parse::<i32>().is_ok_and(|z| z == chunk_pos.z)
}

/// One-line element identity for the trace (`Single[…]`-style, mirroring the
/// Java probe's `elementName`).
fn element_label(element: &StructurePoolElement) -> String {
    match element {
        StructurePoolElement::Single(e) => format!("single:{}", e.location),
        StructurePoolElement::LegacySingle(e) => format!("legacy:{}", e.location),
        StructurePoolElement::List(e) => {
            let inner: Vec<String> = e.elements.iter().map(element_label).collect();
            format!("list[{}]", inner.join("+"))
        }
        StructurePoolElement::Feature { feature, .. } => format!("feature:{feature}"),
        StructurePoolElement::Empty => "empty".to_string(),
    }
}

/// `<minX>,<minY>,<minZ>;<maxX>,<maxY>,<maxZ>` — Java `BoundingBox.toString`
/// uses the same order.
fn bb_str(bb: &BoundingBox) -> String {
    format!(
        "[{}, {}, {}; {}, {}, {}]",
        bb.min_x, bb.min_y, bb.min_z, bb.max_x, bb.max_y, bb.max_z
    )
}

/// Java `Rotation.name()` for the trace (`Rotation`).
fn rotation_name(rotation: Rotation) -> &'static str {
    match rotation {
        Rotation::None => "NONE",
        Rotation::Clockwise90 => "CLOCKWISE_90",
        Rotation::Clockwise180 => "CLOCKWISE_180",
        Rotation::CounterClockwise90 => "COUNTERCLOCKWISE_90",
    }
}

/// Java `Direction.name()` for the trace (`Direction` enum names).
fn direction_name(d: crate::structure::piece::Direction) -> &'static str {
    match d {
        crate::structure::piece::Direction::Down => "DOWN",
        crate::structure::piece::Direction::Up => "UP",
        crate::structure::piece::Direction::North => "NORTH",
        crate::structure::piece::Direction::South => "SOUTH",
        crate::structure::piece::Direction::West => "WEST",
        crate::structure::piece::Direction::East => "EAST",
    }
}

/// Java `JointType` enum name for the trace (`JigsawBlockEntity`).
fn joint_name(j: crate::structure::template::JointType) -> &'static str {
    match j {
        crate::structure::template::JointType::Rollable => "ROLLABLE",
        crate::structure::template::JointType::Aligned => "ALIGNED",
    }
}

/// Java `Projection` enum name for the trace (`StructureTemplatePool`).
fn proj_name(p: Projection) -> &'static str {
    match p {
        Projection::TerrainMatching => "TERRAIN_MATCHING",
        Projection::Rigid => "RIGID",
    }
}


/// `Pools.EMPTY` (`Pools`): the well-known empty pool id.
const EMPTY_POOL: &str = "minecraft:empty";

/// `DimensionPadding` (`DimensionPadding`): `bottom`/`top` padding,
/// or a single non-negative int for both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DimensionPadding {
    pub bottom: i32,
    pub top: i32,
}

impl DimensionPadding {
    /// `DimensionPadding.CODEC` (`DimensionPadding`): either a
    /// non-negative int (both sides) or `{"bottom": n, "top": n}` with absent
    /// sides defaulting to 0.
    pub fn from_json(v: Option<&Value>) -> Result<Self, String> {
        let Some(v) = v else {
            return Ok(Self::zero());
        };
        let non_negative = |value: i64, what: &str| -> Result<i32, String> {
            let value = i32::try_from(value).map_err(|_| format!("{what} out of range"))?;
            if value < 0 {
                Err(format!("{what} must be non-negative"))
            } else {
                Ok(value)
            }
        };
        if let Some(value) = v.as_i64() {
            let value = non_negative(value, "dimension_padding")?;
            return Ok(Self {
                bottom: value,
                top: value,
            });
        }
        let side = |key: &str| -> Result<i32, String> {
            match v.get(key) {
                None => Ok(0),
                Some(inner) => {
                    let value = inner
                        .as_i64()
                        .ok_or_else(|| format!("dimension_padding.{key} is not an int"))?;
                    non_negative(value, &format!("dimension_padding.{key}"))
                }
            }
        };
        Ok(Self {
            bottom: side("bottom")?,
            top: side("top")?,
        })
    }

    /// `DimensionPadding.ZERO` (`DimensionPadding`).
    pub fn zero() -> Self {
        Self { bottom: 0, top: 0 }
    }

    /// `DimensionPadding.hasEqualTopAndBottom` (`DimensionPadding`).
    pub fn has_equal_top_and_bottom(self) -> bool {
        self.top == self.bottom
    }
}

/// `PoolAliasBinding` (`PoolAliasBinding`) over
/// `PoolAliasBindings.bootstrap` (`PoolAliasBindings`):
/// `minecraft:direct`, `minecraft:random`, `minecraft:random_group`.
#[derive(Clone, Debug)]
pub enum PoolAliasBinding {
    /// `DirectPoolAlias` (`DirectPoolAlias`).
    Direct { alias: String, target: String },
    /// `RandomPoolAlias` (`RandomPoolAlias`): a weighted target list.
    Random {
        alias: String,
        targets: Vec<(String, i32)>,
    },
    /// `RandomGroupPoolAlias` (`RandomGroupPoolAlias`): weighted
    /// groups of bindings.
    RandomGroup { groups: Vec<(Vec<PoolAliasBinding>, i32)> },
}

impl PoolAliasBinding {
    /// `PoolAliasBinding.CODEC` (`PoolAliasBinding`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let ty = v
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("pool alias without `type`: {v}"))?;
        match ty {
            // `DirectPoolAlias.CODEC` (`DirectPoolAlias`).
            "minecraft:direct" => {
                let alias = v
                    .get("alias")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("direct pool alias without `alias`: {v}"))?;
                let target = v
                    .get("target")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("direct pool alias without `target`: {v}"))?;
                Ok(Self::Direct {
                    alias: alias.to_string(),
                    target: target.to_string(),
                })
            }
            // `RandomPoolAlias.CODEC` (`RandomPoolAlias`).
            "minecraft:random" => {
                let alias = v
                    .get("alias")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("random pool alias without `alias`: {v}"))?;
                let targets = parse_weighted_ids(
                    v.get("targets")
                        .ok_or_else(|| format!("random pool alias without `targets`: {v}"))?,
                )?;
                Ok(Self::Random {
                    alias: alias.to_string(),
                    targets,
                })
            }
            // `RandomGroupPoolAlias.CODEC` (`RandomGroupPoolAlias`).
            "minecraft:random_group" => {
                let groups_json = v
                    .get("groups")
                    .and_then(Value::as_array)
                    .ok_or_else(|| format!("random group pool alias without `groups`: {v}"))?;
                let mut groups = Vec::with_capacity(groups_json.len());
                for group in groups_json {
                    let weight = group.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32;
                    let data = group
                        .get("data")
                        .and_then(Value::as_array)
                        .ok_or_else(|| format!("random group without `data`: {v}"))?;
                    let bindings = data
                        .iter()
                        .map(Self::from_json)
                        .collect::<Result<Vec<_>, _>>()?;
                    groups.push((bindings, weight));
                }
                Ok(Self::RandomGroup { groups })
            }
            other => Err(format!("unknown pool alias type {other}")),
        }
    }

    /// `PoolAliasBinding.forEachResolved` (`PoolAliasBinding`):
    /// resolves one alias mapping for this generation attempt. Weighted picks
    /// consume the random exactly like `WeightedList.getRandomOrThrow`
    /// (`WeightedList`).
    pub fn resolve(&self, random: &mut mc_random::RandomSource, out: &mut Vec<(String, String)>) {
        match self {
            // `DirectPoolAlias.forEachResolved` (`DirectPoolAlias`).
            Self::Direct { alias, target } => out.push((alias.clone(), target.clone())),
            // `RandomPoolAlias.forEachResolved` (`RandomPoolAlias`).
            Self::Random { alias, targets } => {
                out.push((alias.clone(), weighted_pick(targets, random).to_string()));
            }
            // `RandomGroupPoolAlias.forEachResolved` (`RandomGroupPoolAlias`).
            Self::RandomGroup { groups } => {
                for binding in weighted_pick(groups, random) {
                    binding.resolve(random, out);
                }
            }
        }
    }
}

/// `WeightedList.getRandomOrThrow` (`WeightedList`) over
/// `(value, weight)` entries.
fn weighted_pick<'a, T>(entries: &'a [(T, i32)], random: &mut mc_random::RandomSource) -> &'a T {
    let total: i32 = entries.iter().map(|(_, weight)| *weight).sum();
    let mut choice = random.next_int_bound(total);
    for (value, weight) in entries {
        choice -= weight;
        if choice < 0 {
            return value;
        }
    }
    unreachable!("weighted list total weight mismatch")
}

/// `WeightedList.nonEmptyCodec` entry shape (`{"data": ..., "weight": n}`,
/// `weight` defaults to 1) for string-valued lists.
fn parse_weighted_ids(v: &Value) -> Result<Vec<(String, i32)>, String> {
    let entries = v
        .as_array()
        .ok_or_else(|| format!("weighted list is not an array: {v}"))?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let weight = entry.get("weight").and_then(Value::as_i64).unwrap_or(1) as i32;
        let data = entry
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("weighted list entry without string `data`: {v}"))?;
        out.push((data.to_string(), weight));
    }
    Ok(out)
}

/// `PoolAliasLookup` (`PoolAliasLookup`): the alias→target pool
/// mapping resolved once per generation attempt.
pub struct PoolAliasLookup {
    mappings: Vec<(String, String)>,
}

impl PoolAliasLookup {
    /// `PoolAliasLookup.EMPTY` (`PoolAliasLookup`).
    pub fn empty() -> Self {
        Self {
            mappings: Vec::new(),
        }
    }

    /// `PoolAliasLookup.create(poolAliasBindings, pos, seed)`
    /// (`PoolAliasLookup`): a positional legacy random at `pos`
    /// resolves every binding. `ImmutableMap.Builder.build` rejects duplicate
    /// aliases; the port resolves them in order (later wins) so malformed data
    /// still generates.
    pub fn create(bindings: &[PoolAliasBinding], pos: BlockPos, seed: i64) -> Self {
        if bindings.is_empty() {
            return Self::empty();
        }
        let mut random = mc_random::RandomSource::create(seed)
            .fork_positional()
            .at(pos.x, pos.y, pos.z);
        let mut mappings = Vec::new();
        for binding in bindings {
            binding.resolve(&mut random, &mut mappings);
        }
        Self { mappings }
    }

    /// `PoolAliasLookup.lookup` (`PoolAliasLookup`).
    pub fn lookup<'a>(&'a self, key: &'a str) -> &'a str {
        self.mappings
            .iter()
            .rev()
            .find(|(alias, _)| alias == key)
            .map(|(_, target)| target.as_str())
            .unwrap_or(key)
    }
}

// ---------------------------------------------------------------------------
// Free space (the `Shapes`/`VoxelShape` subset the placer uses)
// ---------------------------------------------------------------------------

/// `AABB.of(BoundingBox)`: the inclusive block box as a `[min, max+1)` AABB.
fn aabb_of(bb: &BoundingBox) -> Aabb {
    Aabb::new(
        bb.min_x as f64,
        bb.min_y as f64,
        bb.min_z as f64,
        (bb.max_x + 1) as f64,
        (bb.max_y + 1) as f64,
        (bb.max_z + 1) as f64,
    )
}

/// `AABB.deflate(0.25)`.
fn deflated(box_: &Aabb, amount: f64) -> Aabb {
    Aabb::new(
        box_.min_x + amount,
        box_.min_y + amount,
        box_.min_z + amount,
        box_.max_x - amount,
        box_.max_y - amount,
        box_.max_z - amount,
    )
}

/// A voxel-shape-style sum of boxes with subtractions: `Shapes.create(bb)` is
/// [`FreeShape::single`], `Shapes.join(a, b, ONLY_FIRST)` is
/// [`FreeShape::subtract`], and `!Shapes.joinIsNotEmpty(a, b, ONLY_SECOND)` is
/// [`FreeShape::contains`].
///
/// Exact set identity (`FG7`): starting from `bounds` and subtracting `occupied = {H_i}`,
/// a positive-volume box `Q` satisfies `Q ⊆ bounds \ (⋃ H_i)` iff `Q ⊆ bounds` and
/// `∀ i, Q ∩ H_i = ∅`. Storing `(bounds, occupied)` directly eliminates exponential
/// 6-way box fragmentation while remaining 100% set-identical to `VoxelShape`.
#[derive(Clone, Debug)]
pub struct FreeShape {
    bounds: Aabb,
    occupied: Vec<Aabb>,
}

impl Default for FreeShape {
    fn default() -> Self {
        Self {
            bounds: Aabb::new(0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
            occupied: Vec::new(),
        }
    }
}

#[inline]
fn aabbs_overlap(a: &Aabb, b: &Aabb) -> bool {
    a.min_x < b.max_x
        && a.max_x > b.min_x
        && a.min_y < b.max_y
        && a.max_y > b.min_y
        && a.min_z < b.max_z
        && a.max_z > b.min_z
}

#[inline]
fn aabb_covers(outer: &Aabb, inner: &Aabb) -> bool {
    outer.min_x <= inner.min_x
        && outer.max_x >= inner.max_x
        && outer.min_y <= inner.min_y
        && outer.max_y >= inner.max_y
        && outer.min_z <= inner.min_z
        && outer.max_z >= inner.max_z
}

impl FreeShape {
    fn single(box_: Aabb) -> Self {
        Self {
            bounds: box_,
            occupied: Vec::new(),
        }
    }

    /// `Shapes.join(self, other, BooleanOp.ONLY_FIRST)`.
    fn subtract(&mut self, other: &Aabb) {
        if other.min_x >= other.max_x || other.min_y >= other.max_y || other.min_z >= other.max_z {
            return;
        }
        if aabbs_overlap(&self.bounds, other) {
            self.occupied.push(*other);
        }
    }

    /// `!Shapes.joinIsNotEmpty(self, other, BooleanOp.ONLY_SECOND)`: `true`
    /// when `other` is fully covered by `self`. A degenerate (empty) box is a
    /// subset of anything — `Shapes.create` of an inverted AABB is the empty
    /// shape.
    #[inline]
    fn contains(&self, other: &Aabb) -> bool {
        if other.min_x >= other.max_x || other.min_y >= other.max_y || other.min_z >= other.max_z {
            return true;
        }
        if !aabb_covers(&self.bounds, other) {
            return false;
        }
        !self.occupied.iter().any(|occ| aabbs_overlap(occ, other))
    }
}

type FreeHandle = Rc<RefCell<FreeShape>>;

/// `JigsawPlacement.PieceState` (`JigsawPlacement`).
struct PieceState {
    piece: Rc<RefCell<PoolElementStructurePiece>>,
    free: FreeHandle,
    depth: i32,
}

/// `SequencedPriorityIterator` (`SequencedPriorityIterator`): FIFO within
/// a priority, highest priority first, with the highest queue cached.
struct SequencedPriorityQueue<T> {
    queues_by_priority: BTreeMap<i32, VecDeque<T>>,
    cached_priority: i32,
    cached: Option<VecDeque<T>>,
}

impl<T> SequencedPriorityQueue<T> {
    fn new() -> Self {
        Self {
            queues_by_priority: BTreeMap::new(),
            cached_priority: UNSET_HEIGHT,
            cached: None,
        }
    }

    /// `SequencedPriorityIterator.add`. The ported queue removes the deque
    /// from the map while it is cached, so the superseded non-empty deque is
    /// re-inserted — vanilla's `highestPrioQueue` only *references* the deque,
    /// which stays in `queuesByPriority` and resumes after the higher queue
    /// drains (`SequencedPriorityIterator`).
    fn add(&mut self, data: T, priority: i32) {
        if priority == self.cached_priority && self.cached.is_some() {
            if let Some(queue) = self.cached.as_mut() {
                queue.push_back(data);
            }
            return;
        }
        self.queues_by_priority
            .entry(priority)
            .or_default()
            .push_back(data);
        if priority >= self.cached_priority {
            if let Some(old) = self.cached.take() {
                self.queues_by_priority.insert(self.cached_priority, old);
            }
            self.cached_priority = priority;
            self.cached = self.queues_by_priority.remove(&priority);
        }
    }

    /// `SequencedPriorityIterator.computeNext`.
    fn next(&mut self) -> Option<T> {
        let result = self.cached.as_mut()?.pop_front();
        if self.cached.as_ref().is_some_and(|queue| queue.is_empty()) {
            self.cached = None;
            self.switch_cache_to_next_highest_prio_queue();
        }
        result
    }

    /// `SequencedPriorityIterator.switchCacheToNextHighestPrioQueue`: the next
    /// non-empty queue with the largest priority.
    fn switch_cache_to_next_highest_prio_queue(&mut self) {
        let next = self
            .queues_by_priority
            .iter()
            .filter(|(_, queue)| !queue.is_empty())
            .next_back()
            .map(|(&priority, _)| priority);
        match next {
            Some(priority) => {
                self.cached_priority = priority;
                self.cached = self.queues_by_priority.remove(&priority);
            }
            None => {
                self.cached_priority = UNSET_HEIGHT;
                self.cached = None;
            }
        }
    }
}

/// `JigsawPlacement.addPieces`
/// (`JigsawPlacement`):
/// determine the anchor now, but assemble children only after biome validation.
///
/// `rotation` is `Rotation.getRandom(random)` of
/// `JigsawPlacement`: the caller draws it first so the consumption
/// order matches vanilla exactly (`JigsawStructure.findGenerationPoint`).
#[allow(clippy::too_many_arguments)]
pub fn add_pieces<'a>(
    registry: &'a StructureRegistry,
    ctx: &'a GenerationContext<'a>,
    start_pool: &str,
    start_pos: BlockPos,
    start_jigsaw_name: Option<&str>,
    max_depth: i32,
    use_expansion_hack: bool,
    project_start_to_heightmap: Option<HeightmapType>,
    max_distance_from_center: MaxDistance,
    dimension_padding: DimensionPadding,
    liquid_settings: LiquidSettings,
    pool_aliases: &[PoolAliasBinding],
    rotation: Rotation,
    random: &'a mut mc_random::WorldgenRandom,
    rs: &'a mut RandomState,
) -> Option<GenerationStub<'a>> {
    let manager = &registry.templates;
    let height_accessor = &ctx.height_accessor;
    let alias_lookup = PoolAliasLookup::create(pool_aliases, start_pos, ctx.seed);
    let trace = trace_for(ctx.chunk_pos);

    // `startPool.unwrapKey().flatMap(poolAliasLookup.lookup).orElse(startPool.value())`.
    let center_pool = registry
        .pool(alias_lookup.lookup(start_pool))
        .or_else(|| registry.pool(start_pool))?;
    let center_element = center_pool.get_random_template(random)?;
    if matches!(center_element, StructurePoolElement::Empty) {
        return None;
    }
    let center_rotation = rotation;
    if trace {
        eprintln!(
            "JT start pool={} el={} pos={},{},{} rot={}",
            start_pool,
            element_label(center_element),
            start_pos.x,
            start_pos.y,
            start_pos.z,
            rotation_name(center_rotation),
        );
    }
    // `getRandomNamedJigsaw` (`JigsawPlacement`).
    let anchored_position = match start_jigsaw_name {
        Some(target) => center_element
            .get_shuffled_jigsaw_blocks(manager, start_pos, center_rotation, random)
            .into_iter()
            .find(|jigsaw| jigsaw.name.as_deref() == Some(target))
            .map(|jigsaw| jigsaw.info.pos)?,
        None => start_pos,
    };

    let local_anchor = BlockPos::new(
        anchored_position.x - start_pos.x,
        anchored_position.y - start_pos.y,
        anchored_position.z - start_pos.z,
    );
    let adjusted_position = BlockPos::new(
        start_pos.x - local_anchor.x,
        start_pos.y - local_anchor.y,
        start_pos.z - local_anchor.z,
    );
    // Java argument order for the constructor (`JigsawPlacement`):
    // ground delta then bounding box, neither consuming the random.
    let center_ground_delta = center_element.get_ground_level_delta();
    let center_bounding_box =
        center_element.get_bounding_box(manager, adjusted_position, center_rotation);
    let mut center_piece = PoolElementStructurePiece::new(
        StructurePoolElement::clone(center_element),
        adjusted_position,
        center_ground_delta,
        center_rotation,
        center_bounding_box,
        liquid_settings,
    );
    let box_ = *center_piece.get_bounding_box();
    let center_x = (box_.max_x + box_.min_x) / 2;
    let center_z = (box_.max_z + box_.min_z) / 2;
    let bottom_y = match project_start_to_heightmap {
        None => adjusted_position.y,
        Some(heightmap) => {
            let first_free = ctx.chunk_generator.get_base_height(
                center_x,
                center_z,
                heightmap,
                height_accessor,
                rs,
            );
            start_pos.y + first_free
        }
    };
    let old_absolute_ground_y = box_.min_y + center_piece.get_ground_level_delta();
    center_piece.move_piece(0, bottom_y - old_absolute_ground_y, 0);
    if is_start_too_close_to_world_height_limits(
        height_accessor,
        dimension_padding,
        center_piece.get_bounding_box(),
    ) {
        return None;
    }
    let center_y = bottom_y + local_anchor.y;
    let center_bb = *center_piece.get_bounding_box();
    if trace {
        eprintln!(
            "JT center bb={} center={},{},{} bottomY={} projToHm={}",
            bb_str(&center_bb),
            center_x,
            center_y,
            center_z,
            bottom_y,
            project_start_to_heightmap.is_some(),
        );
    }

    Some(GenerationStub::deferred(BlockPos::new(center_x, center_y, center_z), move |builder| {
        let mut placer = Placer {
            registry,
            ctx,
            max_depth,
            random,
            pieces: Vec::new(),
            placing: SequencedPriorityQueue::new(),
            base_height_cache: rustc_hash::FxHashMap::default(),
            template_cache: rustc_hash::FxHashMap::default(),
            trace,
        };
        let center_rc = Rc::new(RefCell::new(center_piece));
        placer.pieces.push(center_rc.clone());
        if max_depth > 0 {
            // `new AABB(centerX - h, max(centerY - v, minY + padding.bottom), ...)`
            // (`JigsawPlacement`).
            let min_y = (center_y - max_distance_from_center.vertical)
                .max(height_accessor.min_y() + dimension_padding.bottom);
            let max_y = (center_y + max_distance_from_center.vertical + 1)
                .min(height_accessor.max_y() + 1 - dimension_padding.top);
            let aabb = Aabb::new(
                (center_x - max_distance_from_center.horizontal) as f64,
                min_y as f64,
                (center_z - max_distance_from_center.horizontal) as f64,
                (center_x + max_distance_from_center.horizontal + 1) as f64,
                max_y as f64,
                (center_z + max_distance_from_center.horizontal + 1) as f64,
            );
            if trace {
                eprintln!(
                    "JT bound h={} v={} pad=({},{}) aabb=[{}, {}, {}; {}, {}, {}]",
                    max_distance_from_center.horizontal,
                    max_distance_from_center.vertical,
                    dimension_padding.bottom,
                    dimension_padding.top,
                    aabb.min_x as i32,
                    aabb.min_y as i32,
                    aabb.min_z as i32,
                    aabb.max_x as i32,
                    aabb.max_y as i32,
                    aabb.max_z as i32,
                );
            }
            // `Shapes.join(Shapes.create(aabb), Shapes.create(AABB.of(box)), ONLY_FIRST)`.
            let mut context_free = FreeShape::single(aabb);
            context_free.subtract(&aabb_of(&center_bb));
            let context_free = Rc::new(RefCell::new(context_free));
            placer.try_placing_children(
                &center_rc,
                &context_free,
                0,
                use_expansion_hack,
                &alias_lookup,
                liquid_settings,
                rs,
            );
            while let Some(state) = placer.placing.next() {
                placer.try_placing_children(
                    &state.piece,
                    &state.free,
                    state.depth,
                    use_expansion_hack,
                    &alias_lookup,
                    liquid_settings,
                    rs,
                );
            }
        }
    
        for piece in placer.pieces.drain(..) {
            let piece = Rc::try_unwrap(piece)
                .map(RefCell::into_inner)
                .unwrap_or_else(|rc| rc.borrow().clone());
            builder.add_piece(Box::new(piece));
        }
    }))
}

/// `JigsawPlacement.isStartTooCloseToWorldHeightLimits`
/// (`JigsawPlacement`).
fn is_start_too_close_to_world_height_limits(
    height_accessor: &HeightAccessor,
    dimension_padding: DimensionPadding,
    center_piece_bb: &BoundingBox,
) -> bool {
    if dimension_padding == DimensionPadding::zero() {
        return false;
    }
    let min_y_with_padding = height_accessor.min_y() + dimension_padding.bottom;
    let max_y_with_padding = height_accessor.max_y() - dimension_padding.top;
    center_piece_bb.min_y < min_y_with_padding || center_piece_bb.max_y > max_y_with_padding
}

/// `JigsawPlacement.Placer` (`JigsawPlacement`).
struct Placer<'a, 'ctx> {
    registry: &'a StructureRegistry,
    ctx: &'a GenerationContext<'ctx>,
    max_depth: i32,
    random: &'a mut mc_random::WorldgenRandom,
    pieces: Vec<Rc<RefCell<PoolElementStructurePiece>>>,
    placing: SequencedPriorityQueue<PieceState>,
    base_height_cache: rustc_hash::FxHashMap<(i32, i32), i32>,
    /// Per-structure local template cache eliminating shared `RwLock` contention
    /// across concurrent Jigsaw builders.
    template_cache: rustc_hash::FxHashMap<&'a str, Arc<StructureTemplate>>,
    /// `JIGSAW_TRACE` gate for piece placement trace output.
    trace: bool,
}

impl<'a, 'ctx> Placer<'a, 'ctx> {
    #[inline]
    fn get_template_cached(&mut self, location: &'a str) -> Option<Arc<StructureTemplate>> {
        if let Some(t) = self.template_cache.get(location) {
            return Some(t.clone());
        }
        let t = self.registry.templates.get_or_create(location).ok()?;
        self.template_cache.insert(location, t.clone());
        Some(t)
    }
    #[inline]
    fn world_surface_height(&mut self, x: i32, z: i32, rs: &mut RandomState) -> i32 {
        if let Some(&h) = self.base_height_cache.get(&(x, z)) {
            return h;
        }
        let h = self.ctx.chunk_generator.get_base_height(
            x,
            z,
            HeightmapType::WorldSurfaceWg,
            &self.ctx.height_accessor,
            rs,
        );
        self.base_height_cache.insert((x, z), h);
        h
    }
    /// `Placer.tryPlacingChildren` (`JigsawPlacement`).
    #[allow(clippy::too_many_arguments)]
    fn try_placing_children(
        &mut self,
        source: &Rc<RefCell<PoolElementStructurePiece>>,
        context_free: &FreeHandle,
        depth: i32,
        do_expansion_hack: bool,
        alias_lookup: &PoolAliasLookup,
        liquid_settings: LiquidSettings,
        rs: &mut RandomState,
    ) {
        let manager = &self.registry.templates;
        let (source_element, source_box_position, source_rotation, source_bb) = {
            let piece = source.borrow();
            (
                piece.get_element().clone(),
                piece.get_position(),
                piece.get_rotation(),
                *piece.get_bounding_box(),
            )
        };
        let source_projection = source_element.get_projection();
        let source_rigid = source_projection == Projection::Rigid;
        let source_box_y = source_bb.min_y;
        let mut source_free: Option<FreeHandle> = None;
        let trace = self.trace;
        if trace {
            let source_index = self
                .pieces
                .iter()
                .position(|p| Rc::ptr_eq(p, source))
                .map(|i| i as i32)
                .unwrap_or(-1);
            eprintln!(
                "JT pop d={depth} src=#{source_index} el={} pos={},{},{} rot={} bb={} proj={}",
                element_label(&source_element),
                source_box_position.x,
                source_box_position.y,
                source_box_position.z,
                rotation_name(source_rotation),
                bb_str(&source_bb),
                proj_name(source_projection),
            );
        }

        'jigsaw: for source_jigsaw in source_element.get_shuffled_jigsaw_blocks(
            manager,
            source_box_position,
            source_rotation,
            self.random,
        ) {
            // `int sourceJigsawBaseHeight = -2147483648` is declared inside the
            // source-jigsaw loop (`JigsawPlacement`): the cached base
            // height is per source jigsaw, NOT per source piece.
            let mut source_jigsaw_base_height = UNSET_HEIGHT;
            let source_jigsaw_pos = source_jigsaw.info.pos;
            let source_direction = jigsaw_front(source_jigsaw.info.state);
            let (step_x, step_y, step_z) = source_direction.step();
            let target_jigsaw_pos = BlockPos::new(
                source_jigsaw_pos.x + step_x,
                source_jigsaw_pos.y + step_y,
                source_jigsaw_pos.z + step_z,
            );
            let source_jigsaw_local_y = source_jigsaw_pos.y - source_box_y;
            if trace {
                let top = jigsaw_top(source_jigsaw.info.state);
                eprintln!(
                    "JT jig pos={},{},{} front={} top={} joint={:?} name={} pool={} target={} sel={} plc={} -> tj={},{},{}",
                    source_jigsaw_pos.x,
                    source_jigsaw_pos.y,
                    source_jigsaw_pos.z,
                    direction_name(source_direction),
                    direction_name(top),
                    joint_name(source_jigsaw.joint_type),
                    source_jigsaw.name.as_deref().unwrap_or("null"),
                    source_jigsaw.pool,
                    source_jigsaw.target,
                    source_jigsaw.selection_priority,
                    source_jigsaw.placement_priority,
                    target_jigsaw_pos.x,
                    target_jigsaw_pos.y,
                    target_jigsaw_pos.z,
                );
            }

            let pool_name = alias_lookup.lookup(&source_jigsaw.pool);
            let Some(target_pool) = self.registry.pool(pool_name) else {
                if trace {
                    eprintln!("JT jig-skip reason=no-pool {pool_name}");
                }
                continue;
            };
            // `if (targetPool.value().size() == 0 && !targetPool.is(Pools.EMPTY))`
            // (`JigsawPlacement`): an empty non-`empty` pool skips
            // this jigsaw; `minecraft:empty` stays valid.
            if target_pool.size() == 0 && target_pool.id != EMPTY_POOL {
                if trace {
                    eprintln!("JT jig-skip reason=empty-pool {pool_name}");
                }
                continue;
            }
            // `fallback.value().size() == 0 && !fallback.is(Pools.EMPTY)`
            // (`JigsawPlacement`).
            let fallback_pool = self.registry.pool(&target_pool.fallback);
            let fallback_skips = match fallback_pool {
                // A pool the registry cannot resolve behaves like a size-0
                // pool; vanilla would have failed at load time.
                None => target_pool.fallback != EMPTY_POOL,
                Some(pool) => pool.size() == 0 && target_pool.fallback != EMPTY_POOL,
            };
            if fallback_skips {
                if trace {
                    eprintln!("JT jig-skip reason=empty-fallback {}", target_pool.fallback);
                }
                continue;
            }

            let attach_inside_source = source_bb.is_inside_pos(target_jigsaw_pos);
            if trace {
                eprintln!("JT jig-ctx inside={attach_inside_source}");
            }
            let children_free: FreeHandle = if attach_inside_source {
                // `sourceFree` is lazy and shared by every inside attachment
                // of this source piece (`JigsawPlacement`).
                match &source_free {
                    Some(free) => free.clone(),
                    None => {
                        let free = Rc::new(RefCell::new(FreeShape::single(aabb_of(&source_bb))));
                        source_free = Some(free.clone());
                        free
                    }
                }
            } else {
                context_free.clone()
            };

            let mut target_pieces: Vec<&StructurePoolElement> = Vec::new();
            if depth != self.max_depth {
                target_pieces.extend(target_pool.get_shuffled_templates(&mut *self.random));
            }
            if let Some(fallback) = fallback_pool {
                target_pieces.extend(fallback.get_shuffled_templates(&mut *self.random));
            }
            let placement_priority = source_jigsaw.placement_priority;
            let (source_front, source_top) = front_and_top(source_jigsaw.info.state);
            let source_rollable = source_jigsaw.joint_type == JointType::Rollable;
            let source_target_name: &str = &source_jigsaw.target;
            let mut order_scratch: Vec<usize> = Vec::new();

            for target_element in target_pieces {
                if matches!(target_element, StructurePoolElement::Empty) {
                    if trace {
                        eprintln!("JT cand empty-element -> stop");
                    }
                    break;
                }
                let mut rotations = Rotation::ALL;
                shuffle(&mut rotations, &mut *self.random);

                // Fast zero-alloc, lock-free path for `Single` / `LegacySingle` elements
                // with a single palette (~99.9% of all Jigsaw candidates, including 100% of
                // `trial_chambers`): resolves the template once outside the 4-rotation loop,
                // shuffles indices without cloning `Arc<str>`s, and translates `hack_box`
                // instead of re-querying `get_bounding_box`.
                let fast_single_template = if !trace {
                    match target_element {
                        StructurePoolElement::Single(e) | StructurePoolElement::LegacySingle(e) => {
                            self.get_template_cached(&e.location)
                                .filter(|t| t.palettes.len() == 1)
                        }
                        _ => None,
                    }
                } else {
                    None
                };

                if let Some(template) = fast_single_template {
                    let raw_jigsaws = template.palettes[0].jigsaws();
                    let target_projection = target_element.get_projection();
                    let target_rigid = target_projection == Projection::Rigid;
                    for target_rotation in rotations {
                        order_scratch.clear();
                        order_scratch.extend(0..raw_jigsaws.len());
                        shuffle(&mut order_scratch, &mut *self.random);
                        order_scratch.sort_by(|&a, &b| {
                            raw_jigsaws[b]
                                .selection_priority
                                .cmp(&raw_jigsaws[a].selection_priority)
                        });
                        let hack_box = template.get_bounding_box_rotated(
                            BlockPos::ZERO,
                            target_rotation,
                            BlockPos::ZERO,
                            Mirror::None,
                        );
                        let expand_to = if do_expansion_hack && hack_box.y_span() <= 16 {
                            order_scratch
                                .iter()
                                .map(|&ji| {
                                    let raw = &raw_jigsaws[ji];
                                    let rot_pos = StructureTemplate::transform(
                                        raw.info.pos,
                                        Mirror::None,
                                        target_rotation,
                                        BlockPos::ZERO,
                                    );
                                    let rot_state = rotate_state(raw.info.state, target_rotation);
                                    let front = jigsaw_front(rot_state);
                                    let (front_x, front_y, front_z) = front.step();
                                    let front_pos = BlockPos::new(
                                        rot_pos.x + front_x,
                                        rot_pos.y + front_y,
                                        rot_pos.z + front_z,
                                    );
                                    if !hack_box.is_inside_pos(front_pos) {
                                        return 0;
                                    }
                                    let child_pool_name = alias_lookup.lookup(&raw.pool);
                                    let child_pool = self.registry.pool(child_pool_name);
                                    let child_pool_size = child_pool
                                        .map(|pool| pool.get_max_size(manager))
                                        .unwrap_or(0);
                                    let child_fallback_size = child_pool
                                        .and_then(|pool| self.registry.pool(&pool.fallback))
                                        .map(|pool| pool.get_max_size(manager))
                                        .unwrap_or(0);
                                    child_pool_size.max(child_fallback_size)
                                })
                                .max()
                                .unwrap_or(0)
                        } else {
                            0
                        };

                        for &ji in &order_scratch {
                            let raw = &raw_jigsaws[ji];
                            if let Some(name) = raw.name.as_deref() {
                                if name != source_target_name {
                                    continue;
                                }
                            }
                            let rot_state = rotate_state(raw.info.state, target_rotation);
                            let (target_front, target_top) = front_and_top(rot_state);
                            if source_front != target_front.opposite()
                                || (!source_rollable && source_top != target_top)
                            {
                                continue;
                            }
                            let target_jigsaw_local_pos = StructureTemplate::transform(
                                raw.info.pos,
                                Mirror::None,
                                target_rotation,
                                BlockPos::ZERO,
                            );
                            let raw_target_box_pos = BlockPos::new(
                                target_jigsaw_pos.x - target_jigsaw_local_pos.x,
                                target_jigsaw_pos.y - target_jigsaw_local_pos.y,
                                target_jigsaw_pos.z - target_jigsaw_local_pos.z,
                            );
                            let raw_target_bb = hack_box.moved(
                                raw_target_box_pos.x,
                                raw_target_box_pos.y,
                                raw_target_box_pos.z,
                            );
                            let raw_target_y = raw_target_bb.min_y;
                            let target_jigsaw_local_y = target_jigsaw_local_pos.y;
                            let delta_y = source_jigsaw_local_y - target_jigsaw_local_y + step_y;
                            let target_box_y = if source_rigid && target_rigid {
                                source_box_y + delta_y
                            } else {
                                if source_jigsaw_base_height == UNSET_HEIGHT {
                                    source_jigsaw_base_height = self.world_surface_height(
                                        source_jigsaw_pos.x,
                                        source_jigsaw_pos.z,
                                        rs,
                                    );
                                }
                                source_jigsaw_base_height - target_jigsaw_local_y
                            };
                            let y_offset = target_box_y - raw_target_y;
                            let mut target_bb = raw_target_bb.moved(0, y_offset, 0);
                            let target_box_position = BlockPos::new(
                                raw_target_box_pos.x,
                                raw_target_box_pos.y + y_offset,
                                raw_target_box_pos.z,
                            );
                            if expand_to > 0 {
                                let new_size =
                                    (expand_to + 1).max(target_bb.max_y - target_bb.min_y);
                                let point = BlockPos::new(
                                    target_bb.min_x,
                                    target_bb.min_y + new_size,
                                    target_bb.min_z,
                                );
                                target_bb.encapsulate_pos(point);
                            }
                            if !children_free
                                .borrow()
                                .contains(&deflated(&aabb_of(&target_bb), 0.25))
                            {
                                continue;
                            }
                            children_free.borrow_mut().subtract(&aabb_of(&target_bb));

                            let source_ground_level_delta =
                                source.borrow().get_ground_level_delta();
                            let target_ground_level_delta = if target_rigid {
                                source_ground_level_delta - delta_y
                            } else {
                                target_element.get_ground_level_delta()
                            };
                            let mut target_piece = PoolElementStructurePiece::new(
                                StructurePoolElement::clone(target_element),
                                target_box_position,
                                target_ground_level_delta,
                                target_rotation,
                                target_bb,
                                liquid_settings,
                            );
                            let junction_y = if source_rigid {
                                source_box_y + source_jigsaw_local_y
                            } else if target_rigid {
                                target_box_y + target_jigsaw_local_y
                            } else {
                                if source_jigsaw_base_height == UNSET_HEIGHT {
                                    source_jigsaw_base_height = self.world_surface_height(
                                        source_jigsaw_pos.x,
                                        source_jigsaw_pos.z,
                                        rs,
                                    );
                                }
                                source_jigsaw_base_height + delta_y / 2
                            };
                            source.borrow_mut().add_junction(JigsawJunction {
                                source_x: target_jigsaw_pos.x,
                                source_ground_y: junction_y - source_jigsaw_local_y
                                    + source_ground_level_delta,
                                source_z: target_jigsaw_pos.z,
                                delta_y,
                                dest_projection: target_projection,
                            });
                            target_piece.add_junction(JigsawJunction {
                                source_x: source_jigsaw_pos.x,
                                source_ground_y: junction_y - target_jigsaw_local_y
                                    + target_ground_level_delta,
                                source_z: source_jigsaw_pos.z,
                                delta_y: -delta_y,
                                dest_projection: source_projection,
                            });
                            let target_rc = Rc::new(RefCell::new(target_piece));
                            self.pieces.push(target_rc.clone());
                            if depth + 1 <= self.max_depth {
                                self.placing.add(
                                    PieceState {
                                        piece: target_rc,
                                        free: children_free.clone(),
                                        depth: depth + 1,
                                    },
                                    placement_priority,
                                );
                            }
                            continue 'jigsaw;
                        }
                    }
                    continue;
                }
                for target_rotation in rotations {
                    let target_jigsaws = target_element.get_shuffled_jigsaw_blocks(
                        manager,
                        BlockPos::ZERO,
                        target_rotation,
                        &mut *self.random,
                    );
                    let hack_box =
                        target_element.get_bounding_box(manager, BlockPos::ZERO, target_rotation);
                    // `doExpansionHack` child pool sizing
                    // (`JigsawPlacement`).
                    let expand_to = if do_expansion_hack && hack_box.y_span() <= 16 {
                        target_jigsaws
                            .iter()
                            .map(|target_jigsaw| {
                                let info = &target_jigsaw.info;
                                let front = jigsaw_front(info.state);
                                let (front_x, front_y, front_z) = front.step();
                                let front_pos = BlockPos::new(
                                    info.pos.x + front_x,
                                    info.pos.y + front_y,
                                    info.pos.z + front_z,
                                );
                                if !hack_box.is_inside_pos(front_pos) {
                                    return 0;
                                }
                                let child_pool_name = alias_lookup.lookup(&target_jigsaw.pool);
                                let child_pool = self.registry.pool(child_pool_name);
                                let child_pool_size = child_pool
                                    .map(|pool| pool.get_max_size(manager))
                                    .unwrap_or(0);
                                let child_fallback_size = child_pool
                                    .and_then(|pool| self.registry.pool(&pool.fallback))
                                    .map(|pool| pool.get_max_size(manager))
                                    .unwrap_or(0);
                                child_pool_size.max(child_fallback_size)
                            })
                            .max()
                            .unwrap_or(0)
                    } else {
                        0
                    };

                    for target_jigsaw in &target_jigsaws {
                        if !jigsaw_can_attach(&source_jigsaw, target_jigsaw) {
                            if trace {
                                eprintln!(
                                    "JT rej reason=can-attach el={} rot={} jig={},{},{} name={} pool={} target={}",
                                    element_label(target_element),
                                    rotation_name(target_rotation),
                                    target_jigsaw.info.pos.x,
                                    target_jigsaw.info.pos.y,
                                    target_jigsaw.info.pos.z,
                                    target_jigsaw.name.as_deref().unwrap_or("null"),
                                    target_jigsaw.pool,
                                    target_jigsaw.target,
                                );
                            }
                            continue;
                        }
                        let target_jigsaw_local_pos = target_jigsaw.info.pos;
                        let raw_target_box_pos = BlockPos::new(
                            target_jigsaw_pos.x - target_jigsaw_local_pos.x,
                            target_jigsaw_pos.y - target_jigsaw_local_pos.y,
                            target_jigsaw_pos.z - target_jigsaw_local_pos.z,
                        );
                        let raw_target_bb = target_element.get_bounding_box(
                            manager,
                            raw_target_box_pos,
                            target_rotation,
                        );
                        let raw_target_y = raw_target_bb.min_y;
                        let target_projection = target_element.get_projection();
                        let target_rigid = target_projection == Projection::Rigid;
                        let target_jigsaw_local_y = target_jigsaw_local_pos.y;
                        let delta_y = source_jigsaw_local_y - target_jigsaw_local_y + step_y;
                        let target_box_y = if source_rigid && target_rigid {
                            source_box_y + delta_y
                        } else {
                            if source_jigsaw_base_height == UNSET_HEIGHT {
                                // `chunkGenerator.getFirstFreeHeight(...)`
                                // (`JigsawPlacement`).
                                source_jigsaw_base_height = self.world_surface_height(
                                    source_jigsaw_pos.x,
                                    source_jigsaw_pos.z,
                                    rs,
                                );
                            }
                            source_jigsaw_base_height - target_jigsaw_local_y
                        };
                        let y_offset = target_box_y - raw_target_y;
                        let mut target_bb = raw_target_bb.moved(0, y_offset, 0);
                        let target_box_position = BlockPos::new(
                            raw_target_box_pos.x,
                            raw_target_box_pos.y + y_offset,
                            raw_target_box_pos.z,
                        );
                        if expand_to > 0 {
                            // `int newSize = max(expandTo + 1, targetBB.maxY() - targetBB.minY())`
                            // (`JigsawPlacement`): the height minus
                            // minY, NOT getYSpan()'s `+1`.
                            let new_size = (expand_to + 1).max(target_bb.max_y - target_bb.min_y);
                            let point = BlockPos::new(
                                target_bb.min_x,
                                target_bb.min_y + new_size,
                                target_bb.min_z,
                            );
                            target_bb.encapsulate_pos(point);
                        }
                        // `!Shapes.joinIsNotEmpty(childrenFree, deflated, ONLY_SECOND)`.
                        if !children_free
                            .borrow()
                            .contains(&deflated(&aabb_of(&target_bb), 0.25))
                        {
                            if trace {
                                eprintln!(
                                    "JT rej reason=free-space el={} rot={} jig={},{},{} raw={} tgt={} boxY={} deltaY={} expand={}",
                                    element_label(target_element),
                                    rotation_name(target_rotation),
                                    target_jigsaw_local_pos.x,
                                    target_jigsaw_local_pos.y,
                                    target_jigsaw_local_pos.z,
                                    bb_str(&raw_target_bb),
                                    bb_str(&target_bb),
                                    target_box_y,
                                    delta_y,
                                    expand_to,
                                );
                            }
                            continue;
                        }
                        children_free.borrow_mut().subtract(&aabb_of(&target_bb));

                        let source_ground_level_delta = source.borrow().get_ground_level_delta();
                        let target_ground_level_delta = if target_rigid {
                            source_ground_level_delta - delta_y
                        } else {
                            target_element.get_ground_level_delta()
                        };
                        let mut target_piece = PoolElementStructurePiece::new(
                            StructurePoolElement::clone(target_element),
                            target_box_position,
                            target_ground_level_delta,
                            target_rotation,
                            target_bb,
                            liquid_settings,
                        );
                        let junction_y = if source_rigid {
                            source_box_y + source_jigsaw_local_y
                        } else if target_rigid {
                            target_box_y + target_jigsaw_local_y
                        } else {
                            if source_jigsaw_base_height == UNSET_HEIGHT {
                                source_jigsaw_base_height = self.world_surface_height(
                                    source_jigsaw_pos.x,
                                    source_jigsaw_pos.z,
                                    rs,
                                );
                            }
                            source_jigsaw_base_height + delta_y / 2
                        };
                        // The junction pair (`JigsawPlacement`).
                        source.borrow_mut().add_junction(JigsawJunction {
                            source_x: target_jigsaw_pos.x,
                            source_ground_y: junction_y - source_jigsaw_local_y
                                + source_ground_level_delta,
                            source_z: target_jigsaw_pos.z,
                            delta_y,
                            dest_projection: target_projection,
                        });
                        target_piece.add_junction(JigsawJunction {
                            source_x: source_jigsaw_pos.x,
                            source_ground_y: junction_y - target_jigsaw_local_y
                                + target_ground_level_delta,
                            source_z: source_jigsaw_pos.z,
                            delta_y: -delta_y,
                            dest_projection: source_projection,
                        });
                        if trace {
                            eprintln!(
                                "JT acc el={} rot={} jig={},{},{} raw={} tgt={} pos={},{},{} gld={} jy={} prio={}",
                                element_label(target_element),
                                rotation_name(target_rotation),
                                target_jigsaw_local_pos.x,
                                target_jigsaw_local_pos.y,
                                target_jigsaw_local_pos.z,
                                bb_str(&raw_target_bb),
                                bb_str(&target_bb),
                                target_box_position.x,
                                target_box_position.y,
                                target_box_position.z,
                                target_ground_level_delta,
                                junction_y,
                                placement_priority,
                            );
                        }
                        let target_rc = Rc::new(RefCell::new(target_piece));
                        self.pieces.push(target_rc.clone());
                        if depth + 1 <= self.max_depth {
                            self.placing.add(
                                PieceState {
                                    piece: target_rc,
                                    free: children_free.clone(),
                                    depth: depth + 1,
                                },
                                placement_priority,
                            );
                        }
                        // `continue label129`: next source jigsaw.
                        continue 'jigsaw;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::structure::pool::{jigsaw_can_attach, JigsawBlockInfo};
    use crate::structure::template::{JointType, StructureBlockInfo};
    use mc_data::block::Block;

    fn jigsaw_state(orientation: &str) -> mc_data::block::BlockState {
        mc_data::block::state_from_name_and_props("minecraft:jigsaw", &[("orientation", orientation)])
            .unwrap_or_else(|| {
                panic!(
                    "jigsaw state {orientation} (properties: {:?})",
                    Block::from_name("minecraft:jigsaw")
                        .expect("jigsaw block")
                        .default_state()
                        .properties()
                )
            })
    }

    fn jigsaw_info(orientation: &str, name: &str, pool: &str, target: &str, joint: JointType) -> JigsawBlockInfo {
        JigsawBlockInfo {
            info: StructureBlockInfo {
                pos: BlockPos::ZERO,
                state: jigsaw_state(orientation),
                nbt: None,
            },
            joint_type: joint,
            name: Some(name.into()),
            pool: pool.into(),
            target: target.into(),
            placement_priority: 0,
            selection_priority: 0,
        }
    }

    /// `JigsawBlock.canAttach` (`JigsawBlock`): opposite fronts,
    /// matching tops for non-rollable joints, and `source.target == target.name`.
    #[test]
    fn jigsaw_attach_rules() {
        // Vertical fronts carry differing tops (`up_east` vs `down_north`).
        let source = jigsaw_info("up_east", "minecraft:bottom", "minecraft:empty", "minecraft:top", JointType::Rollable);
        let opposite = jigsaw_info("down_north", "minecraft:top", "minecraft:empty", "minecraft:bottom", JointType::Aligned);
        // Opposite fronts, rollable source: tops are ignored.
        assert!(jigsaw_can_attach(&source, &opposite));

        // Same top, non-rollable: attaches.
        let same_top = jigsaw_info("down_east", "minecraft:top", "minecraft:empty", "minecraft:bottom", JointType::Aligned);
        let rigid_source = jigsaw_info("up_east", "minecraft:bottom", "minecraft:empty", "minecraft:top", JointType::Aligned);
        assert!(jigsaw_can_attach(&rigid_source, &same_top));

        // Differing tops, non-rollable: cannot attach.
        assert!(!jigsaw_can_attach(&rigid_source, &opposite));

        // Same front direction: cannot attach.
        let same_front = jigsaw_info("up_west", "minecraft:top", "minecraft:empty", "minecraft:bottom", JointType::Rollable);
        assert!(!jigsaw_can_attach(&source, &same_front));

        // Name/target mismatch: cannot attach.
        let other_name = jigsaw_info("down_north", "minecraft:other", "minecraft:empty", "minecraft:bottom", JointType::Rollable);
        assert!(!jigsaw_can_attach(&source, &other_name));

        // Null target name (feature element, `JigsawBlock`): any
        // source target attaches.
        let mut feature = jigsaw_info("down_north", "minecraft:other", "minecraft:empty", "minecraft:bottom", JointType::Rollable);
        feature.name = None;
        assert!(jigsaw_can_attach(&source, &feature));
    }

    /// `DimensionPadding.CODEC` (`DimensionPadding`): a bare
    /// non-negative int sets both sides; the record form defaults absent sides.
    #[test]
    fn dimension_padding_parses() {
        assert_eq!(DimensionPadding::from_json(None).unwrap(), DimensionPadding::zero());
        assert_eq!(
            DimensionPadding::from_json(Some(&serde_json::json!(10))).unwrap(),
            DimensionPadding { bottom: 10, top: 10 }
        );
        assert_eq!(
            DimensionPadding::from_json(Some(&serde_json::json!({"bottom": 3}))).unwrap(),
            DimensionPadding { bottom: 3, top: 0 }
        );
        assert!(DimensionPadding::from_json(Some(&serde_json::json!(-1))).is_err());
    }

    /// `PoolAliasBinding` parsing and `forEachResolved` over the trial-chambers
    /// data (`worldgen/structure/trial_chambers.json`).
    #[test]
    fn trial_chambers_pool_aliases_resolve() {
        let json: serde_json::Value = serde_json::from_str(
            crate::structure::assets::structure_json("minecraft:trial_chambers").expect("asset"),
        )
        .expect("json");
        let bindings: Vec<PoolAliasBinding> = json["pool_aliases"]
            .as_array()
            .expect("pool_aliases")
            .iter()
            .map(PoolAliasBinding::from_json)
            .collect::<Result<_, _>>()
            .expect("aliases parse");
        assert_eq!(bindings.len(), 3);

        // Resolving at a fixed position/seed yields one target per alias, and
        // the random_group contributes exactly two bindings.
        let lookup = PoolAliasLookup::create(&bindings, BlockPos::new(0, -30, 0), 20260930);
        let mut aliases: Vec<&str> = Vec::new();
        for (alias, _) in &lookup.mappings {
            aliases.push(alias.as_str());
        }
        assert_eq!(aliases.len(), 4, "1 group (2 bindings) + 2 singles");
        assert!(aliases.contains(&"minecraft:trial_chambers/spawner/contents/ranged"));
        assert!(aliases.contains(&"minecraft:trial_chambers/spawner/contents/slow_ranged"));
        assert!(aliases.contains(&"minecraft:trial_chambers/spawner/contents/melee"));
        assert!(aliases.contains(&"minecraft:trial_chambers/spawner/contents/small_melee"));
        // Unaliased keys pass through.
        assert_eq!(lookup.lookup("minecraft:other"), "minecraft:other");
    }

    /// The free-space algebra: `Shapes.create(bb)` minus `Shapes.create(other)`
    /// contains exactly the boxes outside `other`.
    #[test]
    fn free_shape_subtraction() {
        let outer = Aabb::new(0.0, 0.0, 0.0, 10.0, 10.0, 10.0);
        let mut free = FreeShape::single(outer);
        assert!(free.contains(&Aabb::new(1.0, 1.0, 1.0, 2.0, 2.0, 2.0)));

        let hole = Aabb::new(4.0, 4.0, 4.0, 6.0, 6.0, 6.0);
        free.subtract(&hole);
        // The hole itself is no longer covered, nor is a box crossing it.
        assert!(!free.contains(&hole));
        assert!(!free.contains(&Aabb::new(3.0, 3.0, 3.0, 5.0, 5.0, 5.0)));
        // Boxes fully outside stay covered.
        assert!(free.contains(&Aabb::new(0.0, 0.0, 0.0, 4.0, 4.0, 4.0)));
        assert!(free.contains(&Aabb::new(6.0, 6.0, 6.0, 10.0, 10.0, 10.0)));
        // An empty box is a subset of anything (`Shapes.create` of an inverted
        // AABB is the empty shape).
        assert!(free.contains(&Aabb::new(5.0, 5.0, 5.0, 5.0, 5.0, 5.0)));
        // Fully consumed: nothing left.
        let mut empty = FreeShape::single(outer);
        empty.subtract(&outer);
        assert!(!empty.contains(&Aabb::new(0.0, 0.0, 0.0, 1.0, 1.0, 1.0)));
    }

    #[test]
    fn fragmented_free_shape_queries_match_cell_coverage() {
        let mut free = FreeShape::single(Aabb::new(0.0, 0.0, 0.0, 6.0, 6.0, 6.0));
        let holes = [
            Aabb::new(1.0, 0.0, 2.0, 3.0, 5.0, 4.0),
            Aabb::new(2.0, 2.0, 0.0, 5.0, 4.0, 5.0),
            Aabb::new(0.0, 4.0, 1.0, 6.0, 6.0, 3.0),
        ];
        for hole in &holes {
            free.subtract(hole);
        }
        // Integral boundaries make unit-cell coverage an independent exact
        // reference, including queries spanning several remaining fragments.
        for y0 in 0i32..6 {
            for x0 in 0i32..6 {
                for z0 in 0i32..6 {
                    for span in 1..=3 {
                        let (x1, y1, z1) = ((x0 + span).min(6), (y0 + span).min(6), (z0 + span).min(6));
                        let expected = (x0..x1).all(|x| (y0..y1).all(|y| (z0..z1).all(|z| {
                            !holes.iter().any(|h| {
                                (x as f64) < h.max_x && (x as f64 + 1.0) > h.min_x
                                    && (y as f64) < h.max_y && (y as f64 + 1.0) > h.min_y
                                    && (z as f64) < h.max_z && (z as f64 + 1.0) > h.min_z
                            })
                        })));
                        let query = Aabb::new(x0 as f64, y0 as f64, z0 as f64, x1 as f64, y1 as f64, z1 as f64);
                        assert_eq!(free.contains(&query), expected, "{query:?}");
                    }
                }
            }
        }
    }
}
