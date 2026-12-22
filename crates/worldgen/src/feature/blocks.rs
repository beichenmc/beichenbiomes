//! Block-state helpers shared by all feature ports: JSON block-state decoding
//! (`BlockState.CODEC`), block/fluid tag sets, the `Heightmap.Types`
//! predicates, `BlockState.canSurvive`, `isFaceSturdy`, the post-processing
//! hook (`BlockBehaviour.PostProcess`) and the small property setters the
//! ports need.
//!
//! `mc-data` already carries the extracted per-state physics
//! (`BlockStatePhysics`), so most of `BlockBehaviour.BlockStateBase` maps onto
//! a field read.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::{FeatureLevel, PosExt};

// ---------------------------------------------------------------------------
// Render/name helpers
// ---------------------------------------------------------------------------

/// `BlockState.getBlock()` registry name (debug output).
pub fn block_name(state: BlockState) -> &'static str {
    state.block().name()
}

/// `BlockState.is(Block)` by registry name.
pub fn is_block(state: BlockState, name: &str) -> bool {
    block_name(state) == name
}

/// `BlockStateBase.isAir()`.
#[inline]
pub fn is_air(state: BlockState) -> bool {
    state.is_air()
}

/// `BlockStateBase.canBeReplaced()`.
#[inline]
pub fn is_replaceable(state: BlockState) -> bool {
    state.physics().replaceable
}

/// `block instanceof LiquidBlock` — only the two vanilla
/// fluid blocks qualify.
#[inline(always)]
pub fn is_liquid_block(state: BlockState) -> bool {
    static LIQUIDS: std::sync::LazyLock<(Block, Block)> = std::sync::LazyLock::new(|| {
        (
            Block::from_name("minecraft:water").unwrap(),
            Block::from_name("minecraft:lava").unwrap(),
        )
    });
    let (w, l) = *LIQUIDS;
    let b = state.block();
    b == w || b == l
}

/// `BlockStateBase.isSolid()` — the legacy flag.
#[inline]
pub fn is_solid(state: BlockState) -> bool {
    state.physics().solid
}

#[inline]
pub fn blocks_motion(state: BlockState) -> bool {
    state.physics().blocks_motion
}

/// `BlockStateBase.hasBlockEntity()`.
#[inline]
pub fn has_block_entity(state: BlockState) -> bool {
    state.physics().has_block_entity
}

/// `BlockState.is(TagKey)` for a `namespace:path` tag id.
#[inline]
pub fn is_in_tag(state: BlockState, tag: &str) -> bool {
    state.is_in_tag(tag)
}

/// `Block.getStateDefinition()` property setter (`StateHolder.setValue`):
/// panics when the property/value pair does not exist so a bad port is loud.
#[inline]
pub fn set_prop(state: BlockState, name: &str, value: &str) -> BlockState {
    state
        .with_property(name, value)
        .unwrap_or_else(|| panic!("{} has no property {name}={value}", block_name(state)))
}

/// `StateHolder.setValue` for a whole property map.
pub fn set_props(state: BlockState, props: &[(&str, &str)]) -> BlockState {
    let mut s = state;
    for &(name, value) in props {
        s = set_prop(s, name, value);
    }
    s
}

/// `Block.defaultBlockState()` of a registry name.
pub fn default_state(name: &str) -> BlockState {
    resolve_block(name).unwrap_or_else(|| panic!("unknown block {name}")).default_state()
}

/// `Block::from_name` behind an immutable table: feature placement resolves a
/// name per placed block (and the same names every time — `minecraft:air`,
/// water, basalt, …), and the registry lookup is a binary search over
/// strings. The table is populated with every registered block once at first
/// use, then only ever read: no lock on the per-block path (generator
/// threads share it freely).
fn resolve_block(name: &str) -> Option<Block> {
    static TABLE: std::sync::LazyLock<rustc_hash::FxHashMap<Box<str>, Block>> =
        std::sync::LazyLock::new(|| {
            (0..Block::count())
                .map(|i| {
                    let b = Block(i as u16);
                    (b.name().into(), b)
                })
                .collect()
        });
    match TABLE.get(name) {
        Some(&b) => Some(b),
        // `Block::from_name` accepts the bare `stone` spelling
        // (`ResourceLocation` normalization).
        None if !name.contains(':') => {
            TABLE.get(format!("minecraft:{name}").as_str()).copied()
        }
        None => None,
    }
}

/// Shorthand for `Blocks.<name>.defaultBlockState()`.
#[inline]
pub fn block(name: &str) -> BlockState {
    default_state(name)
}

// ---------------------------------------------------------------------------
// JSON decoding
// ---------------------------------------------------------------------------

/// `BlockState.CODEC`: a bare name or a
/// `{"id"..., "properties": {...}}` object. 26.3 renamed both keys from
/// `Name`/`Properties` (the shape the
/// 26.3 structure `.nbt` templates use, verified against
/// `data/minecraft/structure/village/plains/houses/plains_small_house_1.nbt`),
/// and the old spelling is still accepted because the JSON worldgen documents
/// and our own hand-written fixtures carry it. Missing properties take the
/// block defaults like `BlockStateParser`.
pub fn state_from_json(v: &Value) -> BlockState {
    if let Some(name) = v.as_str() {
        return default_state(name);
    }
    let name = v["id"]
        .as_str()
        .or_else(|| v["Name"].as_str())
        .unwrap_or_else(|| panic!("block state needs an id: {v}"));
    let mut state = default_state(name);
    let properties = v.get("properties").or_else(|| v.get("Properties"));
    if let Some(props) = properties.and_then(|p| p.as_object()) {
        for (k, val) in props {
            let value = val
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| val.to_string().trim_matches('"').to_string());
            state = set_prop(state, k, &value);
        }
    }
    state
}

/// `HolderSet<Block>` (`RegistryCodecs.homogeneousList`):
/// a single id, a list of ids, or `#namespace:tag`.
#[derive(Clone, Debug)]
pub enum BlockSet {
    Single(Block),
    Blocks(Vec<Block>),
    Tag(String),
    TagStatic {
        bits: &'static [u64],
        sorted: &'static [u16],
    },
}

impl BlockSet {
    /// `HolderSet.getRandomElement(random)`: uniform over the
    /// set's members, one `nextInt(size)` draw. A tag's members are expanded in
    /// registry-id order, which is the order `Registry` iterates.
    pub fn get_random_element(&self, random: &mut dyn crate::feature::Rng) -> Option<Block> {
        match self {
            BlockSet::Single(b) => Some(*b),
            BlockSet::Blocks(list) => {
                if list.is_empty() {
                    return None;
                }
                Some(list[random.next_int_bound(list.len() as i32) as usize])
            }
            BlockSet::TagStatic { sorted, .. } => {
                if sorted.is_empty() {
                    return None;
                }
                Some(Block(sorted[random.next_int_bound(sorted.len() as i32) as usize]))
            }
            BlockSet::Tag(tag) => {
                if let Some(sorted) = mc_data::tags::sorted("minecraft:block", tag) {
                    if sorted.is_empty() {
                        return None;
                    }
                    return Some(Block(sorted[random.next_int_bound(sorted.len() as i32) as usize]));
                }
                let members: Vec<Block> = (0..mc_data::block::block_count() as u16)
                    .map(Block)
                    .filter(|b| b.is_in_tag(tag))
                    .collect();
                if members.is_empty() {
                    return None;
                }
                Some(members[random.next_int_bound(members.len() as i32) as usize])
            }
        }
    }

    /// `HolderSet.contains(Holder<Block>)`.
    #[inline]
    pub fn contains(&self, b: Block) -> bool {
        match self {
            BlockSet::Single(only) => *only == b,
            BlockSet::Blocks(list) => list.contains(&b),
            BlockSet::TagStatic { bits, .. } => mc_data::tags::bitset_contains(bits, b.0),
            BlockSet::Tag(tag) => b.is_in_tag(tag),
        }
    }

    pub fn parse(v: &Value) -> BlockSet {
        if let Some(s) = v.as_str() {
            return BlockSet::parse_one(s);
        }
        let arr = v
            .as_array()
            .unwrap_or_else(|| panic!("block set needs a string or array: {v}"));
        let mut blocks = Vec::with_capacity(arr.len());
        for entry in arr {
            let s = entry.as_str().unwrap();
            if let Some(tag) = s.strip_prefix('#') {
                return Self::tag_from_str(tag);
            }
            blocks.push(
                Block::from_name(s).unwrap_or_else(|| panic!("unknown block {s}")),
            );
        }
        if blocks.len() == 1 {
            BlockSet::Single(blocks[0])
        } else {
            BlockSet::Blocks(blocks)
        }
    }

    fn tag_from_str(tag: &str) -> BlockSet {
        if let (Some(bits), Some(sorted)) = (
            mc_data::tags::block_bitset(tag),
            mc_data::tags::sorted("minecraft:block", tag),
        ) {
            BlockSet::TagStatic { bits, sorted }
        } else {
            BlockSet::Tag(tag.to_string())
        }
    }

    fn parse_one(s: &str) -> BlockSet {
        if let Some(tag) = s.strip_prefix('#') {
            Self::tag_from_str(tag)
        } else {
            BlockSet::Single(
                Block::from_name(s).unwrap_or_else(|| panic!("unknown block {s}")),
            )
        }
    }

    /// `BlockState.is(HolderSet<Block>)`.
    #[inline]
    pub fn matches_state(&self, state: BlockState) -> bool {
        self.contains(state.block())
    }
}

// ---------------------------------------------------------------------------
// Fluids
// ---------------------------------------------------------------------------

/// Vanilla 26.4 `Fluid` registry ids (`empty = 0`, `water = 1`, `lava = 2`;
/// `flowing_water` / `flowing_lava` were merged into `water` / `lava` in 26.4).
pub const FLUID_EMPTY: u16 = 0;
pub const FLUID_FLOWING_WATER: u16 = 1;
pub const FLUID_WATER: u16 = 1;
pub const FLUID_FLOWING_LAVA: u16 = 2;
pub const FLUID_LAVA: u16 = 2;

/// `FluidState` subset the features read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FluidState(pub u16);

impl FluidState {
    pub const EMPTY: FluidState = FluidState(FLUID_EMPTY);

    /// `FluidState.isEmpty()`.
    #[inline]
    pub fn is_empty(self) -> bool {
        self.0 == FLUID_EMPTY
    }

    /// `FluidState.is(FluidTags.WATER)` — `WaterFluid.isSame` matches both the
    /// still and the flowing fluid.
    #[inline]
    pub fn is_water(self) -> bool {
        self.0 == FLUID_WATER || self.0 == FLUID_FLOWING_WATER
    }

    /// `LavaFluid.isSame`.
    #[inline]
    pub fn is_lava(self) -> bool {
        self.0 == FLUID_LAVA || self.0 == FLUID_FLOWING_LAVA
    }

    /// `FluidState.is(Fluid)` for a registry name.
    pub fn is_named(self, name: &str) -> bool {
        match name {
            "minecraft:empty" => self.is_empty(),
            "minecraft:water" => self.is_water(),
            "minecraft:lava" => self.is_lava(),
            "minecraft:flowing_water" => self.0 == FLUID_FLOWING_WATER,
            "minecraft:flowing_lava" => self.0 == FLUID_FLOWING_LAVA,
            other => panic!("unknown fluid {other}"),
        }
    }

    /// `FluidState.getAmount()` — 8 for a source, 0 for empty; the extracted
    /// `fluid_amount` keeps the block's level property.
    pub fn amount_of(state: BlockState) -> u8 {
        state.physics().fluid_amount
    }
}

/// `BlockState.getFluidState()` (`BlockBehaviour.BlockStateBase`).
#[inline]
pub fn fluid_state_of(state: BlockState) -> FluidState {
    let physics = state.physics();
    if physics.has_fluid {
        FluidState(physics.fluid_type)
    } else {
        FluidState::EMPTY
    }
}

/// `HolderSet<Fluid>` for `matching_fluids`, compiled to a 3-bit mask
/// (`bit 0 = empty`, `bit 1 = water`, `bit 2 = lava`).
#[derive(Clone, Copy, Debug)]
pub struct FluidSet(u8);

impl FluidSet {
    fn bit_for_name(name: &str) -> u8 {
        match name {
            "minecraft:empty" => 1 << FLUID_EMPTY,
            "minecraft:water" | "minecraft:flowing_water" => 1 << FLUID_WATER,
            "minecraft:lava" | "minecraft:flowing_lava" => 1 << FLUID_LAVA,
            other => panic!("unknown fluid {other}"),
        }
    }

    pub fn parse(v: &Value) -> FluidSet {
        if let Some(s) = v.as_str() {
            return FluidSet(Self::bit_for_name(s));
        }
        let mut mask = 0u8;
        for e in v
            .as_array()
            .unwrap_or_else(|| panic!("fluid set needs a string or array: {v}"))
        {
            mask |= Self::bit_for_name(e.as_str().unwrap());
        }
        FluidSet(mask)
    }

    /// `FluidState.is(HolderSet<Fluid>)`.
    #[inline(always)]
    pub fn matches(&self, state: FluidState) -> bool {
        state.0 < 8 && (self.0 & (1u8 << state.0)) != 0
    }
}

// ---------------------------------------------------------------------------
// Heightmaps
// ---------------------------------------------------------------------------

/// `Heightmap.Types`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeightmapType {
    /// `WORLD_SURFACE_WG` — `!isAir`, updated during worldgen.
    WorldSurfaceWg,
    /// `WORLD_SURFACE` — `!isAir`.
    WorldSurface,
    /// `OCEAN_FLOOR_WG` — `blocksMotion`, updated during worldgen.
    OceanFloorWg,
    /// `OCEAN_FLOOR` — `blocksMotion`.
    OceanFloor,
    /// `MOTION_BLOCKING` — `blocksMotion() || !fluidState.isEmpty()`.
    MotionBlocking,
    /// `MOTION_BLOCKING_NO_LEAVES` — as above, excluding `LeavesBlock`.
    MotionBlockingNoLeaves,
}

impl HeightmapType {
    /// `Heightmap.Types.CODEC`.
    pub fn parse(s: &str) -> HeightmapType {
        match s {
            "WORLD_SURFACE_WG" => HeightmapType::WorldSurfaceWg,
            "WORLD_SURFACE" => HeightmapType::WorldSurface,
            "OCEAN_FLOOR_WG" => HeightmapType::OceanFloorWg,
            "OCEAN_FLOOR" => HeightmapType::OceanFloor,
            "MOTION_BLOCKING" => HeightmapType::MotionBlocking,
            "MOTION_BLOCKING_NO_LEAVES" => HeightmapType::MotionBlockingNoLeaves,
            other => panic!("unknown heightmap {other}"),
        }
    }

    /// `Heightmap.Types.keepAfterWorldgen`: the
    /// worldgen heightmaps are maintained incrementally by `ProtoChunk`;
    /// everything else is primed on demand (`ChunkAccess.getHeight`).
    pub fn is_worldgen(self) -> bool {
        matches!(
            self,
            HeightmapType::WorldSurfaceWg | HeightmapType::OceanFloorWg
        )
    }

    /// The `isOpaque` predicate, precomputed in a dense L1-resident bitmask
    /// table (`OPAQUE_BITS[state.0]`) so heightmap priming/updates avoid `physics()` + tag lookups.
    /// Bitmask of all `HeightmapType`s for which `state` is opaque (L1-resident table).
    #[inline(always)]
    pub(crate) fn opaque_mask(state: BlockState) -> u8 {
        static OPAQUE_BITS: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
            let leaves = mc_data::tags::block_bitset("minecraft:leaves");
            let mut table = Vec::with_capacity(BlockState::count());
            for id in 0..BlockState::count() {
                let s = BlockState(id as u16);
                let mut mask = 0u8;
                if !s.is_air() {
                    mask |= 1 << (HeightmapType::WorldSurfaceWg as u8);
                    mask |= 1 << (HeightmapType::WorldSurface as u8);
                }
                let bm = blocks_motion(s);
                if bm {
                    mask |= 1 << (HeightmapType::OceanFloorWg as u8);
                    mask |= 1 << (HeightmapType::OceanFloor as u8);
                }
                if bm || !fluid_state_of(s).is_empty() {
                    mask |= 1 << (HeightmapType::MotionBlocking as u8);
                    let is_leaf = leaves.is_some_and(|bits| mc_data::tags::bitset_contains(bits, s.block().0));
                    if !is_leaf {
                        mask |= 1 << (HeightmapType::MotionBlockingNoLeaves as u8);
                    }
                }
                table.push(mask);
            }
            table
        });
        OPAQUE_BITS[state.0 as usize]
    }

    #[inline(always)]
    pub fn is_opaque(self, state: BlockState) -> bool {
        (Self::opaque_mask(state) & (1u8 << (self as u8))) != 0
    }
}

// ---------------------------------------------------------------------------
// canSurvive / isFaceSturdy
// ---------------------------------------------------------------------------

/// `BlockBehaviour.BlockStateBase.isFaceSturdy(level, pos, direction)`
pub fn is_face_sturdy(state: BlockState, direction: crate::feature::Direction) -> bool {
    let bit = match direction {
        crate::feature::Direction::Down => 0,
        crate::feature::Direction::Up => 1,
        crate::feature::Direction::North => 2,
        crate::feature::Direction::South => 3,
        crate::feature::Direction::West => 4,
        crate::feature::Direction::East => 5,
    };
    state.physics().sturdy_faces & (1 << bit) != 0
}

/// `Block.isFaceFull(BlockState.getCollisionShape(), direction)`
/// the union bounds reach the block face.
pub fn is_face_full(state: BlockState, direction: crate::feature::Direction) -> bool {
    let shapes = state.collision_shape();
    if shapes.is_empty() {
        return false;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut min_z = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut max_z = f64::NEG_INFINITY;
    for aabb in shapes {
        min_x = min_x.min(aabb.min_x);
        min_y = min_y.min(aabb.min_y);
        min_z = min_z.min(aabb.min_z);
        max_x = max_x.max(aabb.max_x);
        max_y = max_y.max(aabb.max_y);
        max_z = max_z.max(aabb.max_z);
    }
    match direction {
        crate::feature::Direction::Down => min_y == 0.0,
        crate::feature::Direction::Up => max_y == 1.0,
        crate::feature::Direction::North => min_z == 0.0,
        crate::feature::Direction::South => max_z == 1.0,
        crate::feature::Direction::West => min_x == 0.0,
        crate::feature::Direction::East => max_x == 1.0,
    }
}

/// `BlockBehaviour.BlockStateBase.canSurvive(LevelReader, BlockPos)`.
///
/// Every block that appears in the worldgen data's `would_survive` block
/// predicates is ported — the enumeration over
///  is
/// exactly: the saplings (`VegetationBlock.canSurvive`
/// `BlockTags.SUPPORTS_VEGETATION` on the block below,44-47`), `firefly_bush` (same class), `mangrove_propagule`
/// (`MangrovePropaguleBlock.canSurvive`),
/// `sugar_cane` and `cactus`
/// ( `canSurvive`), and the hanging roots of `rooted_sulfur_spring`
/// (`sulfur`). An unlisted block means a `would_survive`
/// predicate or root state that was never audited: panic loudly.
#[derive(Clone, Copy)]
enum CanSurviveKind {
    Unported,
    AlwaysTrue,
    MangrovePropaguleGround,
    MangrovePropaguleHanging,
    HangingRoots,
    Vegetation,
    SugarCane,
    Cactus,
}

struct CanSurviveTable {
    kinds: Box<[CanSurviveKind]>,
    supports_vegetation: &'static [u64],
    supports_mangrove: &'static [u64],
    supports_hanging_mangrove: &'static [u64],
    supports_sugar_cane: &'static [u64],
    supports_sugar_cane_adj: &'static [u64],
    supports_cactus: &'static [u64],
    sugar_cane_block: Block,
    cactus_block: Block,
}

static CAN_SURVIVE_TABLE: std::sync::LazyLock<CanSurviveTable> = std::sync::LazyLock::new(|| {
    let count = BlockState::count();
    let mut kinds = vec![CanSurviveKind::Unported; count];
    for id in 0..count {
        let s = BlockState(id as u16);
        let name = s.block().name();
        kinds[id] = match name {
            "minecraft:sulfur" => CanSurviveKind::AlwaysTrue,
            "minecraft:mangrove_propagule" => {
                if s.property("hanging") == Some("true") {
                    CanSurviveKind::MangrovePropaguleHanging
                } else {
                    CanSurviveKind::MangrovePropaguleGround
                }
            }
            "minecraft:hanging_roots" => CanSurviveKind::HangingRoots,
            "minecraft:firefly_bush" => CanSurviveKind::Vegetation,
            "minecraft:sugar_cane" => CanSurviveKind::SugarCane,
            "minecraft:cactus" => CanSurviveKind::Cactus,
            _ if name.ends_with("_sapling") => CanSurviveKind::Vegetation,
            _ => CanSurviveKind::Unported,
        };
    }
    let req_bits = |tag: &str| -> &'static [u64] {
        mc_data::tags::block_bitset(tag).unwrap_or(&[])
    };
    CanSurviveTable {
        kinds: kinds.into_boxed_slice(),
        supports_vegetation: req_bits("minecraft:supports_vegetation"),
        supports_mangrove: req_bits("minecraft:supports_mangrove_propagule"),
        supports_hanging_mangrove: req_bits("minecraft:supports_hanging_mangrove_propagule"),
        supports_sugar_cane: req_bits("minecraft:supports_sugar_cane"),
        supports_sugar_cane_adj: req_bits("minecraft:supports_sugar_cane_adjacently"),
        supports_cactus: req_bits("minecraft:supports_cactus"),
        sugar_cane_block: Block::from_name("minecraft:sugar_cane").unwrap(),
        cactus_block: Block::from_name("minecraft:cactus").unwrap(),
    }
});

#[inline(always)]
fn bitset_has(bits: &[u64], state: BlockState) -> bool {
    mc_data::tags::bitset_contains(bits, state.block().0)
}

pub fn can_survive(state: BlockState, level: &dyn FeatureLevel, pos: BlockPos) -> bool {
    let t = &*CAN_SURVIVE_TABLE;
    match t.kinds[state.0 as usize] {
        CanSurviveKind::AlwaysTrue => true,
        CanSurviveKind::MangrovePropaguleHanging => {
            bitset_has(t.supports_hanging_mangrove, level.get_block_state(pos.above(1)))
        }
        CanSurviveKind::MangrovePropaguleGround => {
            bitset_has(t.supports_mangrove, level.get_block_state(pos.below(1)))
        }
        CanSurviveKind::HangingRoots => is_face_sturdy(
            level.get_block_state(pos.above(1)),
            crate::feature::Direction::Down,
        ),
        CanSurviveKind::Vegetation => {
            bitset_has(t.supports_vegetation, level.get_block_state(pos.below(1)))
        }
        CanSurviveKind::SugarCane => {
            let below = pos.below(1);
            let below_state = level.get_block_state(below);
            if below_state.block() == t.sugar_cane_block {
                true
            } else if bitset_has(t.supports_sugar_cane, below_state) {
                crate::feature::Direction::PLANE_HORIZONTAL
                    .iter()
                    .any(|direction| {
                        let neighbour = below.relative(*direction);
                        let ns = level.get_block_state(neighbour);
                        fluid_state_of(ns).is_water()
                            || bitset_has(t.supports_sugar_cane_adj, ns)
                    })
            } else {
                false
            }
        }
        CanSurviveKind::Cactus => {
            for direction in crate::feature::Direction::PLANE_HORIZONTAL {
                let neighbour = pos.relative(direction);
                let ns = level.get_block_state(neighbour);
                if is_solid(ns) || fluid_state_of(ns).is_lava() {
                    return false;
                }
            }
            let below = level.get_block_state(pos.below(1));
            (below.block() == t.cactus_block || bitset_has(t.supports_cactus, below))
                && level.get_fluid_state(pos.above(1)).is_empty()
        }
        CanSurviveKind::Unported => panic!("can_survive not ported for {}", block_name(state)),
    }
}

// ---------------------------------------------------------------------------
// Post-processing hook
// ---------------------------------------------------------------------------

/// `BlockBehaviour.BlockStateBase.getPostProcessPos`.
///
/// `Blocks` installs exactly four hooks: `postProcessSelf` on
/// `brown_mushroom`/`red_mushroom` and
/// `postProcessAbove` on `soul_sand`/`magma_block`.
/// Precomputed in an L1-resident per-`BlockState` byte table (`0 = none, 1 = self, 2 = above`).
#[inline(always)]
pub fn post_process_pos(state: BlockState, pos: BlockPos) -> Option<BlockPos> {
    static LUT: std::sync::LazyLock<Box<[u8]>> = std::sync::LazyLock::new(|| {
        let count = BlockState::count();
        let mut table = vec![0u8; count];
        for id in 0..count {
            table[id] = match BlockState(id as u16).block().name() {
                "minecraft:brown_mushroom" | "minecraft:red_mushroom" => 1,
                "minecraft:soul_sand" | "minecraft:magma_block" => 2,
                _ => 0,
            };
        }
        table.into_boxed_slice()
    });
    match LUT[state.0 as usize] {
        0 => None,
        1 => Some(pos),
        _ => Some(pos.above(1)),
    }
}
