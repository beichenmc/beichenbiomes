//! Block and block-state tables extracted from vanilla 26.3.
//!
//! Global block-state ids and property ordering match vanilla exactly:
//! `Block.BLOCK_STATE_REGISTRY` ids (state_min..=state_max per block, index =
//! mixed-radix over `property_keys` where the LAST key is least significant —
//! verified in build.rs against the extractor output) and `StateHolder.getValues()`
//! iteration order.

use crate::blob;
use crate::math::Aabb;

/// A global block state id (palette index). Vanilla `BlockState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockState(pub u16);

/// A block type (registry id). Vanilla `Block`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Block(pub u16);

/// Per-state physics/lookup data (array-indexed, `state.physics()`).
/// Field values are extracted from live vanilla BlockState methods.
#[derive(Clone, Copy, Debug)]
pub struct BlockStatePhysics {
    /// `getDestroySpeed` (hardness; -1 = unbreakable, e.g. bedrock).
    pub destroy_speed: f32,
    /// `getBlock().getExplosionResistance()`.
    pub explosion_resistance: f32,
    /// `getBlock().getFriction()` (slipperiness; vanilla default 0.6).
    pub friction: f32,
    /// `getBlock().getSpeedFactor()` (vanilla default 1.0).
    pub speed_factor: f32,
    /// `getBlock().getJumpFactor()` (vanilla default 1.0).
    pub jump_factor: f32,
    /// `getBlock().getBounceRestitution()` (26.2): `1.0`
    /// on slime blocks and `0.75` on beds, `0.0`
    /// elsewhere; consumed by `Entity.getBlockBounciness`
    pub bounce_restitution: f32,
    /// `getLightEmission()` 0..=15.
    pub light_emission: u8,
    /// `getLightDampening()` — the "light block" opacity used by the light engine.
    pub light_dampening: u8,
    /// `canOcclude()`.
    pub can_occlude: bool,
    /// `isSolidRender()` — occlusion shape is a full block.
    pub solid_render: bool,
    /// `propagatesSkylightDown()`.
    pub propagates_skylight_down: bool,
    /// `useShapeForLightOcclusion()`.
    pub use_shape_for_light_occlusion: bool,
    /// `isSolid()` (legacy solid check).
    pub solid: bool,
    /// `blocksMotion()`.
    pub blocks_motion: bool,
    /// `isAir()`.
    pub is_air: bool,
    /// `canBeReplaced()`.
    pub replaceable: bool,
    /// `isRandomlyTicking()`.
    pub randomly_ticking: bool,
    /// `getMapColor(..).col` — RGB color for maps.
    pub map_color: u32,
    /// `getMapColor(..).id` — 0..=63 MapColor id (id 62+ = per-brightness pattern colors).
    pub map_color_id: u8,
    /// `liquid()` — deprecated vanilla flag.
    pub liquid: bool,
    /// `ignitedByLava()`.
    pub ignited_by_lava: bool,
    /// `shouldSpawnTerrainParticles()`.
    pub spawn_terrain_particles: bool,
    /// `getPistonPushReaction()`.
    pub push_reaction: PushReaction,
    /// index into `INSTRUMENTS` (serialized NoteBlockInstrument name).
    pub instrument: u8,
    /// index into `SOUND_TYPES`.
    pub sound_type: u8,
    /// `emissiveRendering(EmptyBlockGetter.INSTANCE, ZERO)`.
    pub emissive_rendering: bool,
    /// `isRedstoneConductor(EmptyBlockGetter.INSTANCE, ZERO)`.
    pub is_redstone_conductor: bool,
    /// `isSuffocating(EmptyBlockGetter.INSTANCE, ZERO)`.
    pub is_suffocating: bool,
    /// `isViewBlocking(EmptyBlockGetter.INSTANCE, ZERO)`.
    pub is_view_blocking: bool,
    /// `hasOffsetFunction()` — foliage-like random offset.
    pub has_offset_function: bool,
    /// `isCollisionShapeFullBlock(EmptyBlockGetter.INSTANCE, ZERO)`.
    pub is_collision_shape_full_block: bool,
    /// `isFaceSturdy(.., d, SupportType.FULL)` per `Direction.values()` ordinal
    /// (down=bit0, up=bit1, north=bit2, south=bit3, west=bit4, east=bit5).
    pub sturdy_faces: u8,
    /// `isFaceSturdy(., d, SupportType.CENTER)` per `Direction.values()` ordinal, same
    /// bit layout as `sturdy_faces`. Stored in `fl` bits 24..29.
    pub sturdy_center_faces: u8,
    /// `isFaceSturdy(., d, SupportType.RIGID)` per `Direction.values()` ordinal, same bit layout as `sturdy_faces`
    /// (the support shape minus the 12x12 centre column). One byte after the physics row.
    pub sturdy_rigid_faces: u8,
    /// `!getCollisionShape(..).getFaceShape(d).isEmpty()` per `Direction.values()` ordinal, same bit layout as
    /// `sturdy_faces`. One byte after `sturdy_rigid_faces`.
    pub collision_faces: u8,
    /// `hasBlockEntity()` — block implements EntityBlock.
    pub has_block_entity: bool,
    /// `getFluidState().isEmpty()` is false.
    pub has_fluid: bool,
    /// `getFluidState().getType()` fluid registry id (0 = minecraft:empty).
    pub fluid_type: u16,
    /// `getFluidState().getAmount()` 0..=8.
    pub fluid_amount: u8,
    /// `getFluidState().isSource()`.
    pub fluid_source: bool,
    /// `getFluidState().getValue(FlowingFluid.FALLING)` when present.
    pub fluid_falling: bool,
    /// `getFluidState().isRandomlyTicking()`.
    pub fluid_randomly_ticking: bool,
    /// `getFluidState().is(FluidTags.WATER)` — the vanilla "waterlogged" predicate.
    pub waterlogged: bool,
    /// `isPathfindable(level, pos, PathComputationType.LAND)` — `BlockBehaviour` with
    /// the ~49 block overrides that answer `false` ( and friends). The AI
    /// pathfinder reads this to decide OPEN vs BLOCKED, so a chest is not walk-through.
    pub pathfindable_land: bool,
    /// `isPathfindable(..., PathComputationType.WATER)` — `Waterloggable` blocks and `LiquidBlock`
    /// (non-lava) answer `true`.
    pub pathfindable_water: bool,
    /// Precomputed 1-byte collision fast-path class for `mc_physics::collide`.
    pub collision_class: CollisionClass,
    /// True when any collision AABB extends outside `[0, 1]^3` (`BlockCollisions` shell=1 gate).
    pub has_large_collision_shape: bool,
    /// Precomputed `stepOn` callback class (`0` = none, `1` = `minecraft:magma_block`,
    /// `2` = redstone_ore / deepslate_redstone_ore / slime_block / turtle_egg / sculk_sensor /
    /// calibrated_sculk_sensor / sculk_shrieker).
    pub step_on_kind: u8,
    /// Precomputed vanilla `#minecraft:climbable` membership (checked O(1) when no tag overlay is active).
    pub climbable: bool,
}

/// 1-byte fast-path collision classification for [`BlockStatePhysics::collision_class`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CollisionClass {
    /// Empty static collision shape (not a context-dependent special block).
    Empty = 0,
    /// Exact unit cube `[0,0,0]..[1,1,1]`, non-large, not a special block.
    FullCube = 1,
    /// Non-empty, non-full-cube static collision shape (slabs, stairs, fences, walls, etc.).
    StaticShape = 2,
    /// Context-dependent collision shape (`moving_piston`, `scaffolding`, `powder_snow`, `lava`).
    Special = 3,
}

/// Piston push reaction. `#[repr(u8)]` matches `PushReaction.ordinal()`
/// (26.3 renamed the
/// constants from NORMAL/DESTROY/BLOCK/IGNORE/PUSH_ONLY to
/// PUSH_PULL/PUSH/POPPED/IMMOVEABLE/IGNORE_ENTITY — the ordinals are unchanged).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PushReaction {
    PushPull = 0,
    Push = 1,
    Popped = 2,
    Immoveable = 3,
    IgnoreEntity = 4,
}

/// All `NoteBlockInstrument` serialized names indexed by `BlockStatePhysics::instrument`.
#[inline]
pub fn instruments() -> &'static [&'static str] {
    blob::store().instruments
}

/// All `SoundType` names indexed by `BlockStatePhysics::sound_type`.
/// (Vanilla SoundTypes have no registry; names are the lowercase static-field names.)
#[inline]
pub fn sound_types() -> &'static [&'static str] {
    blob::store().sound_types
}

/// Total number of block states (size of the global palette).
#[inline]
pub fn state_count() -> usize {
    blob::store().state_count
}

/// Total number of registered blocks.
#[inline]
pub fn block_count() -> usize {
    blob::store().block_count
}

/// Inline stack-allocated list of `(property_name, value)` pairs for a
/// [`BlockState`], computed directly from [`BlockRecord`]'s mixed-radix strides
/// without storing a redundant ~2.6 MiB `prop_pairs` table across all states.
#[derive(Clone, Copy, Eq)]
pub struct StateProperties {
    entries: [(&'static str, &'static str); 12],
    len: u8,
}

impl StateProperties {
    #[inline]
    pub fn as_slice(&self) -> &[(&'static str, &'static str)] {
        &self.entries[..self.len as usize]
    }
}

impl PartialEq for StateProperties {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<[(&'static str, &'static str)]> for StateProperties {
    #[inline]
    fn eq(&self, other: &[(&'static str, &'static str)]) -> bool {
        self.as_slice() == other
    }
}

impl std::fmt::Debug for StateProperties {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl std::ops::Deref for StateProperties {
    type Target = [(&'static str, &'static str)];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[(&'static str, &'static str)]> for StateProperties {
    #[inline]
    fn as_ref(&self) -> &[(&'static str, &'static str)] {
        self.as_slice()
    }
}

impl IntoIterator for StateProperties {
    type Item = (&'static str, &'static str);
    type IntoIter = std::iter::Take<std::array::IntoIter<(&'static str, &'static str), 12>>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter().take(self.len as usize)
    }
}

impl<'a> IntoIterator for &'a StateProperties {
    type Item = &'a (&'static str, &'static str);
    type IntoIter = std::slice::Iter<'a, (&'static str, &'static str)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl BlockState {
    /// `minecraft:air` default state — global id 0.
    pub const AIR: BlockState = BlockState(0);

    /// Total number of block states (size of the global palette).
    #[inline]
    pub fn count() -> usize {
        blob::store().state_count
    }

    /// Wrap a raw global id; `None` if out of range.
    #[inline]
    pub fn from_id(id: u16) -> Option<BlockState> {
        if (id as usize) < blob::store().state_count { Some(BlockState(id)) } else { None }
    }

    /// The block this state belongs to.
    #[inline]
    pub fn block(self) -> Block {
        Block(blob::store().state_block[self.0 as usize])
    }

    #[inline]
    pub fn is_air(self) -> bool {
        self.physics().is_air
    }

    /// Value of a named property, e.g. `oak_log.property("axis") == Some("y")`.
    #[inline]
    pub fn property(self, name: &str) -> Option<&'static str> {
        let block = &blob::store().block_tables.blocks[self.block().0 as usize];
        let idx = self.0 as usize - block.state_min as usize;
        for (i, &k) in block.property_keys.iter().enumerate() {
            if k == name {
                let vals = block.property_values[i];
                let vi = (idx / block.prop_strides[i] as usize) % vals.len();
                return Some(vals[vi]);
            }
        }
        None
    }

    /// All `name → value` property pairs of this state, in declaration order
    /// (vanilla `StateHolder.getValues()` order).
    #[inline]
    pub fn properties(self) -> StateProperties {
        let block = &blob::store().block_tables.blocks[self.block().0 as usize];
        let idx = self.0 as usize - block.state_min as usize;
        let keys = block.property_keys;
        debug_assert!(keys.len() <= 12, "block {} has >12 properties", block.name);
        let mut entries = [("", ""); 12];
        let n = keys.len().min(12);
        for i in 0..n {
            let vals = block.property_values[i];
            let vi = (idx / block.prop_strides[i] as usize) % vals.len();
            entries[i] = (keys[i], vals[vi]);
        }
        StateProperties {
            entries,
            len: n as u8,
        }
    }

    /// State with one property changed. `None` if the block has no such property
    /// or the value is invalid — vanilla `StateHolder.setValue` semantics.
    #[inline]
    pub fn with_property(self, name: &str, value: &str) -> Option<BlockState> {
        let block = &blob::store().block_tables.blocks[self.block().0 as usize];
        let idx = self.0 as usize - block.state_min as usize;
        let keys = block.property_keys;
        let values = block.property_values;
        let strides = block.prop_strides;
        for (i, k) in keys.iter().enumerate() {
            if *k == name {
                let vi = values[i].iter().position(|v| *v == value)?;
                let cur = (idx / strides[i] as usize) % values[i].len();
                if cur == vi {
                    return Some(self);
                }
                let new_idx = (idx as isize + (vi as isize - cur as isize) * strides[i] as isize) as usize;
                debug_assert!(new_idx < (block.state_max - block.state_min + 1) as usize);
                return Some(BlockState(block.state_min + new_idx as u16));
            }
        }
        None
    }

    /// Physics table for this state.
    #[inline]
    pub fn physics(self) -> &'static BlockStatePhysics {
        let store = blob::store();
        &store.physics_unique[store.state_physics_idx[self.0 as usize] as usize]
    }

    /// Collision shape AABBs (`getCollisionShape(EmptyBlockGetter.INSTANCE, ZERO)`).
    /// Empty slice = no collision.
    #[inline]
    pub fn collision_shape(self) -> &'static [Aabb] {
        let store = blob::store();
        let (s, e) = store.shape_ranges[store.collision_idx[self.0 as usize] as usize];
        &store.shape_flat[s as usize..e as usize]
    }

    /// Outline/raycast shape AABBs (`getShape`).
    #[inline]
    pub fn outline_shape(self) -> &'static [Aabb] {
        let store = blob::store();
        let (s, e) = store.shape_ranges[store.shape_idx[self.0 as usize] as usize];
        &store.shape_flat[s as usize..e as usize]
    }

    /// Vanilla block offset (`BlockBehaviour` offset type `XZ`) for this state at
    /// column (`x`, `z`): the pseudorandom XZ translation vanilla applies to the
    /// shape (`Vec3` with `y = 0`). `(0, 0)` for states without an offset
    /// function ([`BlockStatePhysics::has_offset_function`]).
    ///
    /// The offset depends only on `x`/`z` (never the world seed): with
    /// `seed = Mth.getSeed(x, 0, z)` (see [`mc_random::block_seed`], whose mixing
    /// constants are the offset hash), each axis reads a nibble of the seed,
    /// `((nibble / 15) - 0.5) * 0.5`, clamped to `±0.125` for pointed dripstone
    /// and sulfur spikes and `±0.25` (the formula's own range) for the rest.
    pub fn shape_offset(self, x: i32, z: i32) -> (f64, f64) {
        if !self.physics().has_offset_function {
            return (0.0, 0.0);
        }
        let seed = mc_random::block_seed(x, 0, z);
        let axis = |shift: i64| (((seed >> shift) & 15) as f64 / 15.0 - 0.5) * 0.5;
        let limit = match self.block().name() {
            "minecraft:pointed_dripstone" | "minecraft:sulfur_spike" => 0.125,
            _ => 0.25,
        };
        (axis(0).clamp(-limit, limit), axis(8).clamp(-limit, limit))
    }

    /// The offset delta between the shape at column (`x`, `z`) and the extracted
    /// shape. Extraction ran `getCollisionShape(EmptyBlockGetter, ZERO)`, which
    /// already applies `shape_offset(0, 0)` — `(-0.25, -0.25)` for bamboo,
    /// `(-0.125, -0.125)` clamped for pointed dripstone — so the shape at a real
    /// position is the extracted shape translated by this delta. Zero for every
    /// state without an offset function; hot paths add it to the block position
    /// when moving boxes to world space instead of materializing a shifted shape.
    pub fn shape_offset_delta(self, x: i32, z: i32) -> (f64, f64) {
        if !self.physics().has_offset_function {
            return (0.0, 0.0);
        }
        let (ox, oz) = self.shape_offset(x, z);
        let (bx, bz) = self.shape_offset(0, 0);
        (ox - bx, oz - bz)
    }

    fn shifted_shape(
        self,
        shape: &'static [Aabb],
        x: i32,
        z: i32,
    ) -> std::borrow::Cow<'static, [Aabb]> {
        let (dx, dz) = self.shape_offset_delta(x, z);
        if shape.is_empty() || (dx == 0.0 && dz == 0.0) {
            std::borrow::Cow::Borrowed(shape)
        } else {
            std::borrow::Cow::Owned(shape.iter().map(|b| b.moved(dx, 0.0, dz)).collect())
        }
    }

    /// Run `f` over `shape` translated by this state's offset delta at
    /// (`x`, `z`), without heap allocation for shapes of up to 16 boxes (every
    /// offset block's collision/outline shape fits): the shifted boxes live in
    /// a stack buffer. Larger shapes fall back to one heap buffer. A zero
    /// delta passes the borrowed extracted slice straight through.
    fn with_shifted<R>(
        self,
        shape: &'static [Aabb],
        x: i32,
        z: i32,
        f: impl FnOnce(&[Aabb]) -> R,
    ) -> R {
        let (dx, dz) = self.shape_offset_delta(x, z);
        if shape.is_empty() || (dx == 0.0 && dz == 0.0) {
            return f(shape);
        }
        if shape.len() <= 16 {
            let mut buf = [Aabb::UNIT; 16];
            for (i, b) in shape.iter().enumerate() {
                buf[i] = b.moved(dx, 0.0, dz);
            }
            f(&buf[..shape.len()])
        } else {
            let owned: Vec<Aabb> = shape.iter().map(|b| b.moved(dx, 0.0, dz)).collect();
            f(&owned)
        }
    }

    /// [`Self::with_collision_shape_at`] over the collision shape: run `f` with
    /// the offset-shifted boxes at column (`x`, `z`) (stack-buffered, no heap
    /// allocation on the shapes offset blocks carry).
    pub fn with_collision_shape_at<R>(
        self,
        x: i32,
        z: i32,
        f: impl FnOnce(&[Aabb]) -> R,
    ) -> R {
        self.with_shifted(self.collision_shape(), x, z, f)
    }

    /// [`Self::with_collision_shape_at`] over the outline shape.
    pub fn with_outline_shape_at<R>(
        self,
        x: i32,
        z: i32,
        f: impl FnOnce(&[Aabb]) -> R,
    ) -> R {
        self.with_shifted(self.outline_shape(), x, z, f)
    }

    /// Collision shape AABBs at column (`x`, `z`) — [`Self::collision_shape`]
    /// shifted by the block offset delta (see [`Self::shape_offset_delta`]).
    /// Borrowed (zero-cost) whenever the delta is zero, which is every
    /// non-offset state; otherwise one owned copy. Prefer
    /// [`Self::shape_offset_delta`] or [`Self::with_collision_shape_at`] on
    /// per-tick paths so no heap allocation happens per shape.
    pub fn collision_shape_at(self, x: i32, z: i32) -> std::borrow::Cow<'static, [Aabb]> {
        self.shifted_shape(self.collision_shape(), x, z)
    }

    /// Outline/raycast shape AABBs at column (`x`, `z`), offset like
    /// [`Self::collision_shape_at`].
    pub fn outline_shape_at(self, x: i32, z: i32) -> std::borrow::Cow<'static, [Aabb]> {
        self.shifted_shape(self.outline_shape(), x, z)
    }

    /// Occlusion shape AABBs (`getOcclusionShape`) — what the light engine uses
    /// when `can_occlude`.
    #[inline]
    pub fn occlusion_shape(self) -> &'static [Aabb] {
        let store = blob::store();
        let (s, e) = store.shape_ranges[store.occlusion_idx[self.0 as usize] as usize];
        &store.shape_flat[s as usize..e as usize]
    }

    /// `isFaceSturdy(.., direction, SupportType.FULL)`; `direction` is a
    /// `Direction.values()` ordinal (down=0, up=1, north=2, south=3, west=4, east=5).
    #[inline]
    pub fn is_face_sturdy(self, direction: u8) -> bool {
        self.physics().sturdy_faces & (1 << direction) != 0
    }

    /// `isFaceSturdy(., direction, SupportType.CENTER)`; same
    /// `direction` ordinals as [`Self::is_face_sturdy`].
    #[inline]
    pub fn is_face_center_sturdy(self, direction: u8) -> bool {
        self.physics().sturdy_center_faces & (1 << direction) != 0
    }

    /// `isFaceSturdy(., direction, SupportType.RIGID)`; same `direction` ordinals as
    /// [`Self::is_face_sturdy`]. `Block.canSupportRigidBlock` reads the UP bit.
    #[inline]
    pub fn is_face_rigid_sturdy(self, direction: u8) -> bool {
        self.physics().sturdy_rigid_faces & (1 << direction) != 0
    }

    /// `!getCollisionShape(.).getFaceShape(direction).isEmpty()`; same `direction`
    /// ordinals as [`Self::is_face_sturdy`]. Weaker than FULL sturdy: a face with any collision box in its plane
    /// counts. `SeaPickleBlock.mayPlaceOn` reads the UP bit.
    #[inline]
    pub fn has_collision_face(self, direction: u8) -> bool {
        self.physics().collision_faces & (1 << direction) != 0
    }

    /// Tag membership on the state's block (`state.is(tag)` checks block tags).
    #[inline]
    pub fn is_in_tag(self, tag_name: &str) -> bool {
        self.block().is_in_tag(tag_name)
    }

    /// Fast O(1) `#minecraft:climbable` check (uses precomputed `BlockStatePhysics::climbable`
    /// when no datapack tag overlay is active; falls back to `is_in_tag` otherwise).
    #[inline]
    pub fn is_climbable(self) -> bool {
        if !crate::tags::has_overlay() {
            self.physics().climbable
        } else {
            self.is_in_tag("minecraft:climbable")
        }
    }
}

/// Per-block record (generated table row).
#[derive(Clone, Copy, Debug)]
pub struct BlockRecord {
    /// Block registry id (as in `Block(n)`).
    pub id: u16,
    /// Registry name, e.g. "minecraft:stone".
    pub name: &'static str,
    /// Block-item form registry name, if any (`Item.BY_BLOCK`).
    pub item: Option<&'static str>,
    /// Property names in declaration order.
    pub property_keys: &'static [&'static str],
    /// Possible serialized values per property, same order as `property_keys`.
    pub property_values: &'static [&'static [&'static str]],
    /// Mixed-radix stride per property: product of `property_values[i+1..]` lengths.
    /// `global_state_index_in_block = Σ digit[i] * stride[i]` (last key least significant).
    pub prop_strides: &'static [u16],
    /// First global state id of this block.
    pub state_min: u16,
    /// Last global state id (inclusive).
    pub state_max: u16,
    /// Default state id.
    pub default_state: u16,
    /// `hasBlockEntity()`.
    pub has_block_entity: bool,
    /// Block entity type registry name, if known (via `newBlockEntity` on default state).
    pub block_entity_type: Option<&'static str>,
    /// The class's `updateShape` reschedules the water tick when waterlogged (vanilla `if (WATERLOGGED)
    /// scheduleTick(WATER)`); see `build.rs` `WATER_RESCHEDULE_CLASSES`.
    pub reschedules_water_on_shape: bool,
}

impl Block {
    /// Total number of registered blocks.
    #[inline]
    pub fn count() -> usize {
        blob::store().block_count
    }

    #[inline]
    pub fn record(self) -> &'static BlockRecord {
        &blob::store().block_tables.blocks[self.0 as usize]
    }

    /// Registry name, e.g. "minecraft:stone".
    #[inline]
    pub fn name(self) -> &'static str {
        self.record().name
    }

    /// Look up a block by registry name.
    #[inline]
    pub fn from_name(name: &str) -> Option<Block> {
        let by_name = &blob::store().block_tables.blocks_by_name;
        // `ResourceLocation` codec default: a bare path is `minecraft:<path>`
        // (datapack JSON legitimately writes `"stone"`).
        let normalized;
        let key = if name.contains(':') {
            name
        } else {
            normalized = format!("minecraft:{name}");
            normalized.as_str()
        };
        by_name
            .binary_search_by(|(n, _)| (*n).cmp(key))
            .ok()
            .map(|i| Block(by_name[i].1))
    }

    /// `block.defaultBlockState()`.
    #[inline]
    pub fn default_state(self) -> BlockState {
        BlockState(self.record().default_state)
    }

    /// All global state ids of this block (`state_min..=state_max`).
    #[inline]
    pub fn states(self) -> core::ops::RangeInclusive<u16> {
        self.record().state_min..=self.record().state_max
    }

    /// `Block.byItem(item)` (`item instanceof BlockItem
    /// ? blockItem.getBlock(): Blocks.AIR`) — `Item.BY_BLOCK` reversed.
    /// Unlike
    /// [`Block::from_name`] this resolves the seed/plant block: the
    /// `minecraft:wheat_seeds` item places `minecraft:wheat`
    /// ( `new ItemNameBlockItem(Blocks.WHEAT, …)`).
    #[inline]
    pub fn by_item(item: crate::item::Item) -> Option<Block> {
        blob::store()
            .block_tables
            .blocks_by_item
            .get(item.name())
            .copied()
            .map(Block)
    }

    /// The item form of this block (`Item.BY_BLOCK`), if it has one.
    #[inline]
    pub fn item(self) -> Option<crate::item::Item> {
        self.record()
            .item
            .and_then(crate::item::Item::from_name)
    }

    /// Block entity type name if this is an entity block.
    #[inline]
    pub fn block_entity_type(self) -> Option<&'static str> {
        self.record().block_entity_type
    }

    /// Block-tag membership: `tag_name` like "minecraft:leaves" or "leaves".
    #[inline]
    pub fn is_in_tag(self, tag_name: &str) -> bool {
        crate::tags::block_contains(tag_name, self.0)
    }
}

/// Build a block state from a registry name and property overrides; missing
/// properties take the block's default values. `None` on unknown name/property.
/// Vanilla `state_from_name_and_props` equivalent.
pub fn state_from_name_and_props(name: &str, props: &[(&str, &str)]) -> Option<BlockState> {
    let block = Block::from_name(name)?;
    let rec = block.record();
    let mut idx = (rec.default_state - rec.state_min) as usize;
    for &(k, v) in props {
        let i = rec.property_keys.iter().position(|key| *key == k)?;
        let vi = rec.property_values[i].iter().position(|val| *val == v)?;
        let cur = (idx / rec.prop_strides[i] as usize) % rec.property_values[i].len();
        idx = ((idx as isize) + (vi as isize - cur as isize) * rec.prop_strides[i] as isize) as usize;
    }
    Some(BlockState(rec.state_min + idx as u16))
}

/// `BlockState.CODEC` encode at 26.3: a state
/// equal to its block's default state is the bare id; any other state is `{id, properties}`.
pub fn block_state_to_tag(state: BlockState) -> mc_nbt::Tag {
    let block = state.block();
    if state == block.default_state() {
        return mc_nbt::Tag::String(block.name().to_string());
    }
    let mut props = mc_nbt::Compound::new();
    for (name, value) in state.properties() {
        props.put_str(name, value);
    }
    let mut c = mc_nbt::Compound::new();
    c.put_str("id", block.name());
    c.insert("properties", mc_nbt::Tag::Compound(props));
    mc_nbt::Tag::Compound(c)
}

/// `BlockState.CODEC` decode: the bare id, `{id, properties}`, the `{"": id}` wrapper that NbtOps
/// writes inside compound lists, and the 26.2 `{Name, Properties}` map. `None` on an unknown
/// name or property.
pub fn block_state_from_tag(tag: &mc_nbt::Tag) -> Option<BlockState> {
    let (name, props) = match tag {
        mc_nbt::Tag::String(name) => (name.as_str(), None),
        mc_nbt::Tag::Compound(c) => {
            if let Some(id) = c.get_str("id") {
                (id, c.get_compound("properties"))
            } else if let Some(name) = c.get_str("Name") {
                (name, c.get_compound("Properties"))
            } else {
                (c.get_str("")?, None)
            }
        }
        _ => return None,
    };
    let props: Vec<(&str, &str)> = props
        .map(|c| {
            c.iter()
                .filter_map(|(k, v)| match v {
                    mc_nbt::Tag::String(s) => Some((k, s.as_str())),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    state_from_name_and_props(name, &props)
}
