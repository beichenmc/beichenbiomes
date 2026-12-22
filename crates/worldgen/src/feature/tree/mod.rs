//! `TreeFeature` + `TreeConfiguration` and the
//! shared tree machinery (`TrunkPlacer`, `FoliagePlacer`, `TreeDecorator`,
//! `RootPlacer` contexts, leaf-distance propagation, shape-edge updates).
//!
//! Identity notes: vanilla records root/trunk/foliage positions in
//! `HashSet<BlockPos>`s and later copies them into `ObjectArrayList`s that are
//! stable-sorted by `Y` (`TreeDecorator.Context`).
//! The ports keep insertion order and reproduce Java's `HashSet` bucket order
//! with `mc_data::javahash::hash_set_order` before sorting, so decorators walk
//! positions in the same order vanilla does.

pub mod decorators;
pub mod featuresize;
pub mod foliage;
pub mod roots;
pub mod trunk;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::is_block;
use crate::feature::vegetation::is_acceptable_neighbour;
use crate::feature::states::BlockStateProvider;
use crate::feature::{Direction, FeatureLevel, FeaturePlaceContext, PosExt, Rng};
pub use decorators::{lowest_trunk_or_root, shuffled_copy, TreeDecorator, TreeDecoratorContext};
use featuresize::FeatureSize;
use foliage::FoliagePlacer;
use roots::RootPlacer;
use trunk::TrunkPlacer;

/// `TreeFeature.BLOCK_UPDATE_FLAGS` — every tree,
/// root, trunk, foliage and decoration write uses flags 19 (`1 | 2 | 16`).
pub const TREE_FLAGS: i32 = 19;
/// Root writes share `TreeFeature.place`'s rootSetter flags.
pub const ROOT_FLAGS: i32 = 19;

/// `TreeConfiguration`.
#[derive(Clone, Debug)]
pub struct TreeConfiguration {
    pub trunk_provider: BlockStateProvider,
    pub trunk_placer: TrunkPlacer,
    pub foliage_provider: BlockStateProvider,
    pub foliage_placer: FoliagePlacer,
    pub root_placer: Option<RootPlacer>,
    pub minimum_size: FeatureSize,
    pub decorators: Vec<TreeDecorator>,
    pub ignore_vines: bool,
    pub below_trunk_provider: BlockStateProvider,
}

impl TreeConfiguration {
    /// `TreeConfiguration.CODEC`;
    /// `below_trunk_provider` is required since 26.2 (
    /// dropped the `PLACE_BELOW_OVERWORLD_TRUNKS` codec default; the data
    /// generator uses `defaultPlaceBelowTreeTrunkProvider`).
    pub fn parse(v: &Value) -> TreeConfiguration {
        TreeConfiguration {
            trunk_provider: BlockStateProvider::parse(&v["trunk_provider"]),
            trunk_placer: TrunkPlacer::parse(&v["trunk_placer"]),
            foliage_provider: BlockStateProvider::parse(&v["foliage_provider"]),
            foliage_placer: FoliagePlacer::parse(&v["foliage_placer"]),
            root_placer: v.get("root_placer").map(RootPlacer::parse),
            minimum_size: FeatureSize::parse(&v["minimum_size"]),
            decorators: v["decorators"]
                .as_array()
                .map(|arr| arr.iter().map(TreeDecorator::parse).collect())
                .unwrap_or_default(),
            ignore_vines: v["ignore_vines"].as_bool().unwrap_or(false),
            below_trunk_provider: BlockStateProvider::parse(&v["below_trunk_provider"]),
        }
    }
}

/// `TreeFeature.isVine`.
#[inline]
pub fn is_vine(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    tree_block_entry(level.get_block_state(pos)).is_vine()
}

/// `TreeFeature.isAirOrLeaves`.
#[inline]
pub fn is_air_or_leaves(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let state = level.get_block_state(pos);
    state.is_air() || tree_block_entry(state).is_leaves()
}

/// `TreeFeature.validTreePos`.
#[inline]
pub fn valid_tree_pos(level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let state = level.get_block_state(pos);
    state.is_air() || tree_block_entry(state).is_replaceable_by_trees()
}

/// `TreeFeature.setBlockKnownShape`.
pub fn set_block_known_shape(level: &mut dyn FeatureLevel, pos: BlockPos, state: BlockState) {
    level.set_block(pos, state, TREE_FLAGS);
}

/// The `rootSetter`/`trunkSetter`/`foliageSetter`/`decorationSetter` state of
/// `TreeFeature.place`.
pub struct TreePlacement<'a> {
    pub level: &'a mut dyn FeatureLevel,
    pub random: &'a mut dyn Rng,
    pub config: &'a TreeConfiguration,
    pub roots: Vec<BlockPos>,
    pub trunks: Vec<BlockPos>,
    pub foliage: Vec<BlockPos>,
    pub decorations: Vec<BlockPos>,
}

impl TreePlacement<'_> {
    /// Trunk setter.
    pub fn set_trunk(&mut self, pos: BlockPos, state: BlockState) {
        self.trunks.push(pos);
        self.level.set_block(pos, state, TREE_FLAGS);
    }

    /// Foliage setter.
    pub fn set_foliage(&mut self, pos: BlockPos, state: BlockState) {
        self.foliage.push(pos);
        self.level.set_block(pos, state, TREE_FLAGS);
    }

    /// `FoliageSetter.isSet`.
    pub fn is_foliage_set(&self, pos: BlockPos) -> bool {
        self.foliage.contains(&pos)
    }

    /// The decoration setter.
    pub fn set_decoration(&mut self, pos: BlockPos, state: BlockState) {
        self.decorations.push(pos);
        self.level.set_block(pos, state, TREE_FLAGS);
    }

    pub fn get_block_state(&self, pos: BlockPos) -> BlockState {
        self.level.get_block_state(pos)
    }

    /// `config.trunkProvider.getState(level, random, pos)`.
    pub fn trunk_state(&mut self, pos: BlockPos) -> BlockState {
        let Self {
            level,
            random,
            config,
            ..
        } = self;
        config.trunk_provider.get_state(&**level, &mut **random, pos)
    }

    /// `config.belowTrunkProvider.getOptionalState(level, random, pos)`.
    pub fn below_trunk_state(&mut self, pos: BlockPos) -> Option<BlockState> {
        let Self {
            level,
            random,
            config,
            ..
        } = self;
        config
            .below_trunk_provider
            .get_optional_state(&**level, &mut **random, pos)
    }
}

/// `TreeFeature.place`.
pub fn place_tree(ctx: &mut FeaturePlaceContext, config: &TreeConfiguration) -> bool {
    let origin = ctx.origin;
    let mut placement = TreePlacement {
        level: ctx.level,
        random: ctx.random,
        config,
        roots: Vec::new(),
        trunks: Vec::new(),
        foliage: Vec::new(),
        decorations: Vec::new(),
    };
    let result = do_place(&mut placement, origin);
    if !(result && (!placement.trunks.is_empty() || !placement.foliage.is_empty())) {
        return false;
    }
    if !config.decorators.is_empty() {
        // `new TreeDecorator.Context(...)` copies the sets and stable-sorts by
        // Y. Compute `leaves` lazily when only decorators that ignore `leaves`
        // (e.g. `PlaceOnGroundDecorator`, or `BeehiveDecorator` on the 99.8%
        // non-triggering path) are present and tracing is off.
        let trace_on = crate::feature::trace::enabled();
        let eager_leaves = trace_on
            || config.decorators.iter().any(|d| {
                matches!(
                    d,
                    TreeDecorator::LeaveVine { .. }
                        | TreeDecorator::AttachedToLeaves { .. }
                        | TreeDecorator::PaleMoss { .. }
                )
            });
        let fol_rng = if trace_on {
            placement.random.draw_count().unwrap_or(0)
        } else {
            0
        };
        let mut context = TreeDecoratorContext {
            level: placement.level,
            random: placement.random,
            logs: sorted_by_y(&placement.trunks),
            leaves: if eager_leaves {
                sorted_by_y(&placement.foliage)
            } else {
                Vec::new()
            },
            roots: if placement.roots.is_empty() {
                Vec::new()
            } else {
                sorted_by_y(&placement.roots)
            },
            decorations: Vec::new(),
            flags: TREE_FLAGS,
            worldgen: ctx.worldgen,
            registry: ctx.registry,
        };
        // `FeatureTrace.foliage(origin, rngCount(random), foliage, trunks)`
        // (`patch-sources.py:367`): the sets the decorators walk, dumped for
        // the oracle diff.
        if trace_on {
            crate::feature::trace::foliage(
                origin,
                fol_rng,
                &context.leaves,
                &context.logs,
            );
        }
        for decorator in &config.decorators {
            if let TreeDecorator::Beehive { probability } = decorator {
                decorators::place_beehive_lazy(&mut context, *probability, &placement.foliage);
            } else {
                decorator.place(&mut context);
            }
        }
        placement.decorations = context.decorations;
    }
    // `BoundingBox.encapsulatingPositions(Iterables.concat(roots, trunks,
    // foliage, decorations))` computed directly across the 4 slices with zero heap alloc.
    let mut bounds: Option<BoundingBox> = None;
    for slice in [
        placement.roots.as_slice(),
        placement.trunks.as_slice(),
        placement.foliage.as_slice(),
        placement.decorations.as_slice(),
    ] {
        for &pos in slice {
            match &mut bounds {
                None => bounds = Some(BoundingBox { min: pos, max: pos }),
                Some(b) => {
                    b.min = BlockPos::new(b.min.x.min(pos.x), b.min.y.min(pos.y), b.min.z.min(pos.z));
                    b.max = BlockPos::new(b.max.x.max(pos.x), b.max.y.max(pos.y), b.max.z.max(pos.z));
                }
            }
        }
    }
    let Some(bounds) = bounds else {
        return false;
    };
    // `updateLeaves`'s `logs` argument is the `trunks` **Set**, so the
    // `addAll` into the distance-0 bucket iterates it in Java `HashSet` order
    let trunk_order = mc_data::javahash::hash_set_order(&placement.trunks);
    let shape = update_leaves(
        placement.level,
        &bounds,
        &trunk_order,
        &placement.decorations,
        &placement.roots,
    );
    // `StructureTemplate.updateShapeAtEdge(level, 3, shape, minX, minY, minZ)`.
    update_shape_at_edge(placement.level, &shape, bounds.min.x, bounds.min.y, bounds.min.z);
    recycle_discrete_shape(shape);
    true
}

/// `TreeFeature.doPlace`.
fn do_place(p: &mut TreePlacement, origin: BlockPos) -> bool {
    let tree_height = p.config.trunk_placer.get_tree_height(p.random);
    let foliage_height =
        p.config
            .foliage_placer
            .foliage_height(p.random, tree_height, p.config);
    let trunk_height = tree_height - foliage_height;
    let leaf_radius = p.config.foliage_placer.foliage_radius(p.random, trunk_height);
    let trunk_origin = match &p.config.root_placer {
        Some(root_placer) => root_placer.get_trunk_origin(origin, p.random),
        None => origin,
    };
    let min_y = origin.y.min(trunk_origin.y);
    let max_y = origin.y.max(trunk_origin.y) + tree_height + 1;
    // `minY >= level.getMinY() + 1 && maxY <= level.getMaxY() + 1` with
    // `LevelHeightAccessor.getMaxY() = getMinY() + getHeight() - 1`
    // i.e. `maxY <= minY + height`.
    if min_y < p.level.min_y() + 1 || max_y > p.level.min_y() + p.level.height() {
        return false;
    }
    let min_clipped_height = p.config.minimum_size.min_clipped_height();
    let clipped_tree_height = get_max_free_tree_height(p, tree_height, trunk_origin);
    if clipped_tree_height < tree_height
        && !(min_clipped_height.is_some_and(|min| clipped_tree_height >= min))
    {
        return false;
    }
    if let Some(root_placer) = &p.config.root_placer {
        match root_placer.place_roots(p.level, p.random, origin, trunk_origin) {
            Some(roots) => p.roots.extend(roots),
            None => return false,
        }
    }
    let config = p.config;
    let attachments = config.trunk_placer.place_trunk(p, clipped_tree_height, trunk_origin);
    let foliage_placer = &config.foliage_placer;
    for attachment in &attachments {
        foliage_placer.create_foliage(
            p,
            clipped_tree_height,
            attachment,
            foliage_height,
            leaf_radius,
        );
    }
    true
}

/// `TreeFeature.getMaxFreeTreeHeight`.
fn get_max_free_tree_height(p: &mut TreePlacement, max_tree_height: i32, tree_pos: BlockPos) -> i32 {
    for y in 0..=max_tree_height + 1 {
        let r = p.config.minimum_size.get_size_at_height(max_tree_height, y);
        for x in -r..=r {
            for z in -r..=r {
                let pos = tree_pos.offset(x, y, z);
                if !p.config.trunk_placer.is_free(p.level, pos)
                    || (!p.config.ignore_vines && is_vine(p.level, pos))
                {
                    return y - 2;
                }
            }
        }
    }
    max_tree_height
}

/// An axis-aligned bounding box ( as used by
/// `BoundingBox.encapsulatingPositions`).
#[derive(Clone, Copy, Debug)]
pub struct BoundingBox {
    pub min: BlockPos,
    pub max: BlockPos,
}

impl BoundingBox {
    /// `BoundingBox.encapsulatingPositions`.
    pub fn encapsulating(positions: &[BlockPos]) -> Option<BoundingBox> {
        let first = positions.first()?;
        let mut min = *first;
        let mut max = *first;
        for pos in positions {
            min = BlockPos::new(min.x.min(pos.x), min.y.min(pos.y), min.z.min(pos.z));
            max = BlockPos::new(max.x.max(pos.x), max.y.max(pos.y), max.z.max(pos.z));
        }
        Some(BoundingBox { min, max })
    }

    /// `BoundingBox.isInside`.
    pub fn is_inside(&self, pos: BlockPos) -> bool {
        pos.x >= self.min.x
            && pos.x <= self.max.x
            && pos.y >= self.min.y
            && pos.y <= self.max.y
            && pos.z >= self.min.z
            && pos.z <= self.max.z
    }
}

/// `BitSetDiscreteVoxelShape` subset.
pub struct DiscreteShape {
    x_size: usize,
    y_size: usize,
    z_size: usize,
    bits: Vec<bool>,
}

impl DiscreteShape {
    pub fn new(x_size: usize, y_size: usize, z_size: usize) -> Self {
        Self {
            x_size,
            y_size,
            z_size,
            bits: vec![false; x_size * y_size * z_size],
        }
    }

    /// `DiscreteVoxelShape.fill(x, y, z)`.
    pub fn fill(&mut self, x: usize, y: usize, z: usize) {
        self.bits[(x * self.y_size + y) * self.z_size + z] = true;
    }

    /// `DiscreteVoxelShape.isFull(x, y, z)`.
    pub fn is_full(&self, x: usize, y: usize, z: usize) -> bool {
        self.bits[(x * self.y_size + y) * self.z_size + z]
    }

    /// `DiscreteVoxelShape.forAllFaces`.
    /// Calls `consumer(direction, x, y, z)` for every full cell's exposed face
    /// in the vanilla axis-cycle order (`NONE`: X,Y,Z -> North/South;
    /// `FORWARD`: Z,X,Y -> Down/Up; `BACKWARD`: Y,Z,X -> West/East).
    pub fn for_all_faces(&self, mut consumer: impl FnMut(Direction, i32, i32, i32)) {
        let (xs, ys, zs) = (self.x_size, self.y_size, self.z_size);
        let yz = ys * zs;
        let bits = &self.bits;
        // Cycle 0 (`AxisCycle.NONE`): a=X, b=Y, c=Z -> negative=North, positive=South.
        for x in 0..xs {
            let x_off = x * yz;
            for y in 0..ys {
                let row = &bits[x_off + y * zs..x_off + y * zs + zs];
                let mut last_full = false;
                for (z, &full) in row.iter().enumerate() {
                    if full && !last_full {
                        consumer(Direction::North, x as i32, y as i32, z as i32);
                    } else if !full && last_full {
                        consumer(Direction::South, x as i32, y as i32, (z - 1) as i32);
                    }
                    last_full = full;
                }
                if last_full {
                    consumer(Direction::South, x as i32, y as i32, (zs - 1) as i32);
                }
            }
        }
        // Cycle 1 (`AxisCycle.FORWARD`): a=Z, b=X, c=Y -> negative=Down, positive=Up.
        for z in 0..zs {
            for x in 0..xs {
                let base = x * yz + z;
                let mut last_full = false;
                for y in 0..ys {
                    let full = bits[base + y * zs];
                    if full && !last_full {
                        consumer(Direction::Down, x as i32, y as i32, z as i32);
                    } else if !full && last_full {
                        consumer(Direction::Up, x as i32, (y - 1) as i32, z as i32);
                    }
                    last_full = full;
                }
                if last_full {
                    consumer(Direction::Up, x as i32, (ys - 1) as i32, z as i32);
                }
            }
        }
        // Cycle 2 (`AxisCycle.BACKWARD`): a=Y, b=Z, c=X -> negative=West, positive=East.
        for y in 0..ys {
            let y_off = y * zs;
            for z in 0..zs {
                let base = y_off + z;
                let mut last_full = false;
                for x in 0..xs {
                    let full = bits[x * yz + base];
                    if full && !last_full {
                        consumer(Direction::West, x as i32, y as i32, z as i32);
                    } else if !full && last_full {
                        consumer(Direction::East, (x - 1) as i32, y as i32, z as i32);
                    }
                    last_full = full;
                }
                if last_full {
                    consumer(Direction::East, (xs - 1) as i32, y as i32, z as i32);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct TreeBlockEntry {
    opt_dist: i8,
    own_dist: i8,
    flags: u8,
    leaf_group: u16,
}

impl TreeBlockEntry {
    const FLAG_LEAVES: u8 = 1;
    const FLAG_VINE: u8 = 2;
    const FLAG_REPLACEABLE_BY_TREES: u8 = 4;

    #[inline(always)]
    fn is_leaves(self) -> bool {
        (self.flags & Self::FLAG_LEAVES) != 0
    }

    #[inline(always)]
    fn is_vine(self) -> bool {
        (self.flags & Self::FLAG_VINE) != 0
    }

    #[inline(always)]
    fn is_replaceable_by_trees(self) -> bool {
        (self.flags & Self::FLAG_REPLACEABLE_BY_TREES) != 0
    }
}

struct TreeBlockTable {
    entries: Vec<TreeBlockEntry>,
    leaf_variants: Vec<[BlockState; 7]>,
}

static TREE_BLOCK_TABLE: std::sync::LazyLock<TreeBlockTable> = std::sync::LazyLock::new(|| {
    let leaves_bits = mc_data::tags::block_bitset("minecraft:leaves");
    let prevent_bits = mc_data::tags::block_bitset("minecraft:prevents_nearby_leaf_decay");
    let replaceable_bits = mc_data::tags::block_bitset("minecraft:replaceable_by_trees");
    let count = BlockState::count();
    let mut entries = Vec::with_capacity(count);
    let mut leaf_variants: Vec<[BlockState; 7]> = Vec::new();
    let dist_strs = ["1", "2", "3", "4", "5", "6", "7"];
    for id in 0..count {
        let state = BlockState(id as u16);
        let blk = state.block();
        let is_leaves = leaves_bits.is_some_and(|b| mc_data::tags::bitset_contains(b, blk.0));
        let is_vine = blk.name() == "minecraft:vine";
        let is_replaceable =
            replaceable_bits.is_some_and(|b| mc_data::tags::bitset_contains(b, blk.0));
        let prevents = prevent_bits.is_some_and(|b| mc_data::tags::bitset_contains(b, blk.0));
        // Scaffolding's unrelated stability property also spells "distance".
        let own_dist = if is_leaves {
            state.property("distance").and_then(|d| d.parse::<i8>().ok()).unwrap_or(-1)
        } else {
            -1
        };
        let opt_dist = if prevents { 0 } else { own_dist };
        let leaf_group = if own_dist >= 1 {
            let group_idx = leaf_variants.len() as u16;
            let mut arr = [state; 7];
            for (i, d_str) in dist_strs.iter().enumerate() {
                if let Some(s) = state.with_property("distance", d_str) {
                    arr[i] = s;
                }
            }
            leaf_variants.push(arr);
            group_idx
        } else {
            u16::MAX
        };
        let mut flags = 0u8;
        if is_leaves {
            flags |= TreeBlockEntry::FLAG_LEAVES;
        }
        if is_vine {
            flags |= TreeBlockEntry::FLAG_VINE;
        }
        if is_replaceable {
            flags |= TreeBlockEntry::FLAG_REPLACEABLE_BY_TREES;
        }
        entries.push(TreeBlockEntry {
            opt_dist,
            own_dist,
            flags,
            leaf_group,
        });
    }
    TreeBlockTable {
        entries,
        leaf_variants,
    }
});

#[inline(always)]
fn tree_block_entry(state: BlockState) -> TreeBlockEntry {
    TREE_BLOCK_TABLE.entries[state.0 as usize]
}

thread_local! {
    static TREE_LEAF_QUEUES: std::cell::RefCell<[JavaPosSet; 7]> = std::cell::RefCell::new(Default::default());
    static TREE_SCHEDULED: std::cell::RefCell<Vec<BlockPos>> = const { std::cell::RefCell::new(Vec::new()) };
    static TREE_SHAPE_BITS: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_discrete_shape(x_size: usize, y_size: usize, z_size: usize) -> DiscreteShape {
    let total = x_size * y_size * z_size;
    let mut bits = TREE_SHAPE_BITS
        .with(|cell| cell.try_borrow_mut().ok().map(|mut v| std::mem::take(&mut *v)))
        .unwrap_or_default();
    bits.clear();
    bits.resize(total, false);
    DiscreteShape {
        x_size,
        y_size,
        z_size,
        bits,
    }
}

fn recycle_discrete_shape(shape: DiscreteShape) {
    let _ = TREE_SHAPE_BITS.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if shape.bits.capacity() <= 65536 {
                *guard = shape.bits;
            }
        }
    });
}

/// `TreeFeature.updateLeaves`: propagate the leaf
/// `distance` property from the logs and fill the decay shape.
pub fn update_leaves(
    level: &mut dyn FeatureLevel,
    bounds: &BoundingBox,
    logs: &[BlockPos],
    decoration_set: &[BlockPos],
    root_positions: &[BlockPos],
) -> DiscreteShape {
    TREE_LEAF_QUEUES.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => update_leaves_with(level, bounds, logs, decoration_set, root_positions, &mut guard),
        Err(_) => {
            let mut to_check: [JavaPosSet; 7] = Default::default();
            update_leaves_with(level, bounds, logs, decoration_set, root_positions, &mut to_check)
        }
    })
}

fn update_leaves_with(
    level: &mut dyn FeatureLevel,
    bounds: &BoundingBox,
    logs: &[BlockPos],
    decoration_set: &[BlockPos],
    root_positions: &[BlockPos],
    to_check: &mut [JavaPosSet; 7],
) -> DiscreteShape {
    let x_span = (bounds.max.x - bounds.min.x + 1) as usize;
    let y_span = (bounds.max.y - bounds.min.y + 1) as usize;
    let z_span = (bounds.max.z - bounds.min.z + 1) as usize;
    let mut shape = take_discrete_shape(x_span, y_span, z_span);
    for set in to_check.iter_mut() {
        set.reset_for_reuse();
    }
    let table = &*TREE_BLOCK_TABLE;
    for pos in decoration_set.iter().chain(root_positions.iter()) {
        if bounds.is_inside(*pos) {
            shape.fill(
                (pos.x - bounds.min.x) as usize,
                (pos.y - bounds.min.y) as usize,
                (pos.z - bounds.min.z) as usize,
            );
        }
    }
    let mut smallest_distance = 0usize;
    // `toCheck.get(0).addAll(logs)` — the logs set iterates in Java hash order
    // which the caller's list already carries.
    for pos in logs {
        to_check[0].add(*pos);
    }
    loop {
        while smallest_distance >= 7 || !to_check[smallest_distance].is_empty() {
            if smallest_distance >= 7 {
                return shape;
            }
            let pos = to_check[smallest_distance]
                .remove_first()
                .expect("bucket is non-empty");
            if bounds.is_inside(pos) {
                if smallest_distance != 0 {
                    // Two adjacent leaves can both be next to a log. The first
                    // queues its neighbor again at distance two before that
                    // neighbor's distance-one entry is popped. Never overwrite
                    // a finalized shortest path with that stale queue entry.
                    if shape.is_full(
                        (pos.x - bounds.min.x) as usize,
                        (pos.y - bounds.min.y) as usize,
                        (pos.z - bounds.min.z) as usize,
                    ) {
                        continue;
                    }
                    let state = level.get_block_state(pos);
                    // `setBlockKnownShape(level, pos, state.setValue(DISTANCE, smallestDistance))`
                    let entry = table.entries[state.0 as usize];
                    if entry.leaf_group != u16::MAX {
                        let new_state = table.leaf_variants[entry.leaf_group as usize][smallest_distance - 1];
                        level.set_block(pos, new_state, TREE_FLAGS);
                    }
                }
                shape.fill(
                    (pos.x - bounds.min.x) as usize,
                    (pos.y - bounds.min.y) as usize,
                    (pos.z - bounds.min.z) as usize,
                );
                for direction in Direction::VALUES {
                    let neighbor = pos.relative(direction);
                    if bounds.is_inside(neighbor) {
                        let (x_in_shape, y_in_shape, z_in_shape) = (
                            (neighbor.x - bounds.min.x) as usize,
                            (neighbor.y - bounds.min.y) as usize,
                            (neighbor.z - bounds.min.z) as usize,
                        );
                        if !shape.is_full(x_in_shape, y_in_shape, z_in_shape) {
                            let current_state = level.get_block_state(neighbor);
                            // `LeavesBlock.getOptionalDistanceAt`.
                            let distance = table.entries[current_state.0 as usize].opt_dist;
                            if distance >= 0 {
                                let new_distance = (distance as i32).min(smallest_distance as i32 + 1);
                                if new_distance < 7 {
                                    to_check[new_distance as usize].add(neighbor);
                                    smallest_distance = smallest_distance.min(new_distance as usize);
                                }
                            }
                        }
                    }
                }
            }
        }
        smallest_distance += 1;
    }
}

/// `LeavesBlock.getOptionalDistanceAt`.
#[inline(always)]
fn optional_distance_at(state: BlockState) -> Option<i32> {
    let d = tree_block_entry(state).opt_dist;
    if d >= 0 { Some(d as i32) } else { None }
}

/// `StructureTemplate.updateShapeAtEdge`.
pub fn update_shape_at_edge(
    level: &mut dyn FeatureLevel,
    shape: &DiscreteShape,
    start_x: i32,
    start_y: i32,
    start_z: i32,
) {
    TREE_SCHEDULED.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => update_shape_at_edge_with(level, shape, start_x, start_y, start_z, &mut guard),
        Err(_) => {
            let mut scheduled = Vec::new();
            update_shape_at_edge_with(level, shape, start_x, start_y, start_z, &mut scheduled);
        }
    });
}

fn update_shape_at_edge_with(
    level: &mut dyn FeatureLevel,
    shape: &DiscreteShape,
    start_x: i32,
    start_y: i32,
    start_z: i32,
    scheduled: &mut Vec<BlockPos>,
) {
    scheduled.clear();
    let shape_updater = level.shape_updater();
    let updater_ref = shape_updater.as_deref();
    let has_live_shape = level.has_live_tree_shape();
    // Vanilla calls `level.setBlock` inside the face loop,
    // so every later face reads the blocks already changed by earlier faces.
    shape.for_all_faces(|direction, x, y, z| {
        let pos = BlockPos::new(start_x + x, start_y + y, start_z + z);
        let neighbor_pos = pos.relative(direction);
        let state = level.get_block_state(pos);
        let neighbor_state = level.get_block_state(neighbor_pos);
        let new_state = if state.is_air() {
            state
        } else {
            let s = update_shape(
                level,
                updater_ref,
                has_live_shape,
                pos,
                state,
                direction,
                neighbor_pos,
                neighbor_state,
                scheduled,
            );
            if s != state {
                level.set_block(pos, s, 3 & -2);
            }
            s
        };
        if !neighbor_state.is_air() {
            let new_neighbor_state = update_shape(
                level,
                updater_ref,
                has_live_shape,
                neighbor_pos,
                neighbor_state,
                direction.opposite(),
                pos,
                new_state,
                scheduled,
            );
            if new_neighbor_state != neighbor_state {
                level.set_block(neighbor_pos, new_neighbor_state, 3 & -2);
            }
        }
    });
    for pos in scheduled.drain(..) {
        level.schedule_leaf_tick(pos);
    }
}

/// `BlockState.updateShape` (`BlockBehaviour.BlockStateBase.updateShape`).
///
/// The default `Block.updateShape` returns the state unchanged; only the
/// blocks tree decorations place can react, and of those only vines have a
/// state-changing `updateShape` (`LeavesBlock` returns the state and merely
/// schedules a tick). `minecraft:vine`'s
/// `VineBlock.updateShape` is ported below.
#[allow(clippy::too_many_arguments)]
#[inline]
fn update_shape(
    level: &mut dyn FeatureLevel,
    updater: Option<&dyn crate::structure::world::ShapeUpdater>,
    has_live_shape: bool,
    pos: BlockPos,
    state: BlockState,
    direction: Direction,
    neighbor_pos: BlockPos,
    neighbor_state: BlockState,
    scheduled: &mut Vec<BlockPos>,
) -> BlockState {
    if has_live_shape
        && let Some(updated) = level.live_tree_shape(pos, state, direction, neighbor_pos, neighbor_state)
    {
        return updated;
    }
    let entry = tree_block_entry(state);
    if entry.is_vine() {
        return vine_update_shape(level, pos, state, direction);
    }
    // `LeavesBlock.updateShape`: `i = getDistanceAt(
    // neighbour) + 1`; a tick is scheduled when `i!= 1` or the leaf's own
    // `distance!= i`. The state is returned unchanged.
    if entry.is_leaves() {
        let i = optional_distance_at(neighbor_state).unwrap_or(7) + 1;
        let own = if entry.own_dist >= 0 { Some(entry.own_dist as i32) } else { None };
        if i != 1 || own != Some(i) {
            scheduled.push(pos);
        }
        return state;
    }
    if let Some(updater) = updater {
        if updater.is_shape_noop_dir(state, direction) {
            return state;
        }
        let mut adapter = crate::feature::fossil::StructureFeatureLevel::new(&mut *level, 0);
        return updater.update_shape(&mut adapter, pos, state, direction, neighbor_pos, neighbor_state);
    }
    state
}

/// `VineBlock.updateShape`: a `DOWN` update is
/// `super.updateShape` (`MultifaceBlock.updateShape`),
/// which keeps the state while it has a face (no `DOWN` face exists); any other
/// direction recomputes the faces, and a vine left without a face is air.
fn vine_update_shape(
    level: &dyn FeatureLevel,
    pos: BlockPos,
    state: BlockState,
    direction: Direction,
) -> BlockState {
    if direction == Direction::Down {
        return if vine_has_faces(state) {
            state
        } else {
            crate::feature::blocks::block("minecraft:air")
        };
    }
    let updated = vine_updated_state(level, pos, state);
    if vine_has_faces(updated) {
        updated
    } else {
        crate::feature::blocks::block("minecraft:air")
    }
}

/// `VineBlock.getUpdatedState`: `up` stays only with
/// an acceptable neighbour above; a horizontal face stays when the side supports
/// it or the vine above carries the same face (`canSupportAtFace`).
fn vine_updated_state(level: &dyn FeatureLevel, pos: BlockPos, mut state: BlockState) -> BlockState {
    let above_pos = pos.above(1);
    if state.property("up") == Some("true") {
        let attached = is_acceptable_neighbour(level, above_pos, Direction::Down);
        state = crate::feature::blocks::set_prop(state, "up", if attached { "true" } else { "false" });
    }
    for direction in Direction::PLANE_HORIZONTAL {
        let name = direction.name();
        if state.property(name) == Some("true") {
            let above = level.get_block_state(above_pos);
            let can_support = is_acceptable_neighbour(level, pos.relative(direction), direction)
                || (is_block(above, "minecraft:vine") && above.property(name) == Some("true"));
            state = crate::feature::blocks::set_prop(state, name, if can_support { "true" } else { "false" });
        }
    }
    state
}

/// `VineBlock.countFaces > 0` over `PROPERTY_BY_DIRECTION`.
fn vine_has_faces(state: BlockState) -> bool {
    ["up", "north", "east", "south", "west"]
        .iter()
        .any(|&name| state.property(name) == Some("true"))
}

/// Java `HashMap.hash`: `h = key.hashCode(); h ^= (h >>> 16)` masked by the
/// table size. `Vec3i.hashCode` = `(y + z * 31) * 31 + x`.
fn bucket_of(pos: BlockPos, capacity: usize) -> usize {
    let hash = (pos.y.wrapping_add(pos.z.wrapping_mul(31))).wrapping_mul(31).wrapping_add(pos.x);
    let spread = hash ^ ((hash as u32) >> 16) as i32;
    (spread as usize) & (capacity - 1)
}

/// Java `HashSet<BlockPos>` emulation for `TreeFeature.updateLeaves`'s
/// `toCheck` buckets: the buckets are
/// `Sets.newHashSet()`, so iteration follows `HashMap` table order — bucket
/// index (after `HashMap.hash`) then insertion order inside the chain — and
/// the table doubles whenever `size > capacity * 3/4` (`HashMap.resize`,
/// which re-appends each old chain to its new bucket preserving order).
/// Treeification (`chain >= 8` with `capacity >= 64`) is not modelled; tree
/// leaf sets stay far below it.
///
/// The visit order decides which bucket a leaf is assigned its `distance`
/// from, so this must match Java exactly for the leaf distances to match.
pub struct JavaPosSet {
    capacity: usize,
    threshold: usize,
    heads: Vec<u32>,
    tails: Vec<u32>,
    alt_heads: Vec<u32>,
    alt_tails: Vec<u32>,
    entries: Vec<(BlockPos, u32)>,
    len: usize,
    min_nonempty: usize,
}

impl Default for JavaPosSet {
    fn default() -> Self {
        Self::new()
    }
}

impl JavaPosSet {
    pub fn new() -> Self {
        Self {
            capacity: 16,
            threshold: 12,
            heads: vec![u32::MAX; 16],
            tails: vec![u32::MAX; 16],
            alt_heads: Vec::new(),
            alt_tails: Vec::new(),
            entries: Vec::new(),
            len: 0,
            min_nonempty: 16,
        }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn reset_for_reuse(&mut self) {
        self.capacity = 16;
        self.threshold = 12;
        self.len = 0;
        self.min_nonempty = 16;
        self.heads.truncate(16);
        self.heads.fill(u32::MAX);
        self.tails.truncate(16);
        self.tails.fill(u32::MAX);
        self.entries.clear();
    }

    pub fn add(&mut self, pos: BlockPos) -> bool {
        let bucket = bucket_of(pos, self.capacity);
        let mut cur = self.heads[bucket];
        while cur != u32::MAX {
            let (p, next) = self.entries[cur as usize];
            if p == pos {
                return false;
            }
            cur = next;
        }
        let idx = self.entries.len() as u32;
        self.entries.push((pos, u32::MAX));
        if self.heads[bucket] == u32::MAX {
            self.heads[bucket] = idx;
            self.tails[bucket] = idx;
        } else {
            let tail = self.tails[bucket] as usize;
            self.entries[tail].1 = idx;
            self.tails[bucket] = idx;
        }
        if bucket < self.min_nonempty {
            self.min_nonempty = bucket;
        }
        self.len += 1;
        if self.len > self.threshold {
            self.resize();
        }
        true
    }

    /// `iterator().next()` + `iterator().remove()`: the first element in table
    /// order (lowest non-empty bucket, its first chain entry).
    pub fn remove_first(&mut self) -> Option<BlockPos> {
        if self.len == 0 {
            return None;
        }
        for bucket in self.min_nonempty..self.capacity {
            let h = self.heads[bucket];
            if h != u32::MAX {
                let (item, next) = self.entries[h as usize];
                self.heads[bucket] = next;
                if next == u32::MAX {
                    self.tails[bucket] = u32::MAX;
                }
                self.len -= 1;
                self.min_nonempty = if self.len == 0 {
                    self.capacity
                } else if next == u32::MAX {
                    bucket + 1
                } else {
                    bucket
                };
                return Some(item);
            }
        }
        None
    }

    fn resize(&mut self) {
        let old_capacity = self.capacity;
        let new_capacity = old_capacity * 2;
        self.alt_heads.clear();
        self.alt_heads.resize(new_capacity, u32::MAX);
        self.alt_tails.clear();
        self.alt_tails.resize(new_capacity, u32::MAX);
        let mut min_ne = new_capacity;
        for b in self.min_nonempty..old_capacity {
            let mut cur = self.heads[b];
            while cur != u32::MAX {
                let (pos, next) = self.entries[cur as usize];
                self.entries[cur as usize].1 = u32::MAX;
                let nb = bucket_of(pos, new_capacity);
                if nb < min_ne {
                    min_ne = nb;
                }
                if self.alt_heads[nb] == u32::MAX {
                    self.alt_heads[nb] = cur;
                    self.alt_tails[nb] = cur;
                } else {
                    let tail = self.alt_tails[nb] as usize;
                    self.entries[tail].1 = cur;
                    self.alt_tails[nb] = cur;
                }
                cur = next;
            }
        }
        std::mem::swap(&mut self.heads, &mut self.alt_heads);
        std::mem::swap(&mut self.tails, &mut self.alt_tails);
        self.capacity = new_capacity;
        self.threshold = new_capacity - new_capacity / 4;
        self.min_nonempty = min_ne;
    }
}

/// `TreeDecorator.Context`'s `logs`/`leaves`/`roots` lists: Java `HashSet`
/// iteration order, then a stable sort by `Y`.
pub fn sorted_by_y(insertion_order: &[BlockPos]) -> Vec<BlockPos> {
    // `TreeDecorator.Context` copies the `HashSet`s into lists (Java set
    // iteration order, `mc_data::javahash`) and then stable-sorts by Y.
    let mut ordered = mc_data::javahash::hash_set_order(insertion_order);
    ordered.sort_by_key(|pos| pos.y);
    ordered
}

#[cfg(test)]
mod vine_shape_tests {
    use super::*;
    use crate::feature::{FluidState, HeightmapType};
    use std::collections::HashMap;

    /// Block states by cell; every cell not written is air.
    #[derive(Default)]
    struct Cells(HashMap<(i32, i32, i32), BlockState>);

    impl FeatureLevel for Cells {
        fn get_block_state(&self, pos: BlockPos) -> BlockState {
            self.0
                .get(&(pos.x, pos.y, pos.z))
                .copied()
                .unwrap_or_else(|| crate::feature::blocks::block("minecraft:air"))
        }
        fn get_fluid_state(&self, _pos: BlockPos) -> FluidState {
            unreachable!("vine updates read no fluid state")
        }
        fn set_block(&mut self, pos: BlockPos, state: BlockState, _flags: i32) -> bool {
            self.0.insert((pos.x, pos.y, pos.z), state);
            true
        }
        fn ensure_can_write(&self, _pos: BlockPos) -> bool {
            true
        }
        fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 {
            unreachable!("vine updates read no heightmap")
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn height(&self) -> i32 {
            384
        }
        fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {}
        fn get_biome(&self, _pos: BlockPos) -> u16 {
            unreachable!("vine updates read no biome")
        }
    }

    fn stone() -> BlockState {
        crate::feature::blocks::block("minecraft:stone")
    }

    #[test]
    fn adjacent_leaves_keep_the_shortest_path_to_parallel_logs() {
        let mut level = Cells::default();
        let logs = [BlockPos::new(0, 64, 0), BlockPos::new(1, 64, 0)];
        let leaf = crate::feature::blocks::block("minecraft:mangrove_leaves");
        for x in 0..=1 {
            level.0.insert((x, 64, 0), crate::feature::blocks::block("minecraft:mangrove_log"));
            level.0.insert((x, 65, 0), leaf);
            level.0.insert((x, 66, 0), leaf);
        }
        let bounds = BoundingBox { min: logs[0], max: BlockPos::new(1, 66, 0) };
        update_leaves(&mut level, &bounds, &logs, &[], &[]);
        for x in 0..=1 {
            assert_eq!(level.0[&(x, 65, 0)].property("distance"), Some("1"));
            assert_eq!(level.0[&(x, 66, 0)].property("distance"), Some("2"));
        }
    }

    fn vine(faces: &[&str]) -> BlockState {
        faces.iter().fold(crate::feature::blocks::block("minecraft:vine"), |state, face| {
            crate::feature::blocks::set_prop(state, face, "true")
        })
    }

    /// `VineBlock.updateShape` with a `DOWN` neighbour keeps
    /// a vine whose north face is still supported, although the cell below is air.
    #[test]
    fn down_update_keeps_a_supported_vine_over_air() {
        let pos = BlockPos::new(0, 64, 0);
        let mut level = Cells::default();
        level.0.insert((0, 64, -1), stone());
        let state = vine(&["north"]);
        level.0.insert((0, 64, 0), state);
        assert_eq!(vine_update_shape(&level, pos, state, Direction::Down), state);
    }

    /// A side update recomputes the faces: an east face with no support and no vine
    /// above is dropped, and the vine is air once no face is left.
    #[test]
    fn side_update_drops_the_unsupported_face_and_then_the_vine() {
        let pos = BlockPos::new(0, 64, 0);
        let mut level = Cells::default();
        let state = vine(&["east"]);
        level.0.insert((0, 64, 0), state);
        assert!(vine_update_shape(&level, pos, state, Direction::North).is_air());
    }

    /// A side update keeps the supported face and drops the unsupported one.
    #[test]
    fn side_update_keeps_the_supported_face() {
        let pos = BlockPos::new(0, 64, 0);
        let mut level = Cells::default();
        // The east face is supported by the stone east of the vine, whose west face is full.
        level.0.insert((1, 64, 0), stone());
        let state = vine(&["east", "north"]);
        level.0.insert((0, 64, 0), state);
        assert_eq!(vine_update_shape(&level, pos, state, Direction::North), vine(&["east"]));
    }
}
