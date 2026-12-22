//! `StructureTemplate`
//! (NBT structure templates), `StructurePlaceSettings` and
//! `StructureTemplateManager` (embedded-asset subset).

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::RwLock;

use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, Vec3};
use mc_nbt::{Compound, List, Tag};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::feature::blocks::block;
use crate::feature::{Direction, PosExt};
use crate::structure::bounding_box::BoundingBox;
use crate::structure::piece::{mirror_state, rotate_state, Mirror, Rotation};
use crate::structure::pool::LiquidSettings;
use crate::structure::processor::Processor;
use crate::structure::StructureLevel;

/// `RandomSupport.SEED_UNIQUIFIER` (`RandomSupport`).
static SEED_UNIQUIFIER: AtomicI64 = AtomicI64::new(8682522807148012);

/// `RandomSupport.generateUniqueSeed` (`RandomSupport`):
/// `SEED_UNIQUIFIER.updateAndGet(c -> c * 1181783497276652981L) ^ nanoTime`.
fn generate_unique_seed() -> i64 {
    let updated = match SEED_UNIQUIFIER.fetch_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        |current| Some(current.wrapping_mul(1181783497276652981)),
    ) {
        // `fetch_update` returns the PREVIOUS value; the updated one is it
        // times the multiplier again.
        Ok(previous) | Err(previous) => previous.wrapping_mul(1181783497276652981),
    };
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    updated ^ nanos
}

/// `Mth.getSeed(Vec3i)` (`Mth`) — Java int overflow wraps.
pub(crate) fn get_seed(pos: BlockPos) -> i64 {
    // Java: `long seed = x * 3129871 ^ z * 116129781L ^ y;` — `x * 3129871`
    // is INT arithmetic (32-bit wrap) and only then widens to `long`, while
    // `z * 116129781L` widens first.
    let seed = (pos.x.wrapping_mul(3129871) as i64)
        ^ (pos.z as i64).wrapping_mul(116129781)
        ^ pos.y as i64;
    // `seed = seed * seed * 42317861L + seed * 11L; return seed >> 16;`
    let seed = seed
        .wrapping_mul(seed)
        .wrapping_mul(42317861)
        .wrapping_add(seed.wrapping_mul(11));
    seed >> 16
}

/// `Mth.wrapDegrees(float)` (`Mth`) — used by `Entity.rotate`/`mirror`.
fn wrap_degrees_f32(a: f32) -> f32 {
    let mut a = a % 360.0;
    if a >= 180.0 {
        a -= 360.0;
    }
    if a < -180.0 {
        a += 360.0;
    }
    a
}

// ---------------------------------------------------------------------------
// StructureTemplate
// ---------------------------------------------------------------------------

/// `StructureTemplate.Palette` (`StructureTemplate`): an ordered
/// `StructureBlockInfo` list plus the vanilla lazy jigsaw cache.
#[derive(Clone, Debug)]
pub struct Palette {
    blocks: Vec<StructureBlockInfo>,
    /// `Palette.cachedJigsaws` (`StructureTemplate`) — computed on
    /// first `jigsaws()` call exactly like vanilla's lazy field (`OnceLock`,
    /// not `OnceCell`, so `StructureTemplate` stays `Sync` for the registry).
    cached_jigsaws: OnceLock<Vec<JigsawBlockInfo>>,
}

impl Palette {
    /// `Palette.blocks()` (`StructureTemplate`).
    pub fn blocks(&self) -> &[StructureBlockInfo] {
        &self.blocks
    }

    /// `Palette.blocks(Block)` (`StructureTemplate`).
    pub fn blocks_of(&self, block: Block) -> Vec<&StructureBlockInfo> {
        self.blocks
            .iter()
            .filter(|b| b.state.block() == block)
            .collect()
    }

    /// `Palette.jigsaws()` (`StructureTemplate`) — the cached
    /// `JigsawBlockInfo` view of every `minecraft:jigsaw` block.
    pub fn jigsaws(&self) -> &[JigsawBlockInfo] {
        self.cached_jigsaws.get_or_init(|| {
            let jigsaw = Block::from_name("minecraft:jigsaw").unwrap();
            self.blocks
                .iter()
                .filter(|b| b.state.block() == jigsaw)
                .cloned()
                .map(JigsawBlockInfo::of)
                .collect()
        })
    }
}

/// One parsed `structure/**.nbt` file (`StructureTemplate`).
#[derive(Debug)]
pub struct StructureTemplate {
    pub id: String,
    /// `StructureTemplate.size` (`StructureTemplate`).
    pub size: (i32, i32, i32),
    /// `StructureTemplate.palettes` (`StructureTemplate`).
    pub palettes: Vec<Palette>,
    /// `StructureTemplate.entityInfoList` (`StructureTemplate`).
    pub entities: Vec<StructureEntityInfo>,
}

/// `StructureTemplate.StructureBlockInfo` (`StructureTemplate`).
///
/// `nbt` is boxed: an inline `Compound` is a 72-byte `IndexMap`, which made
/// this struct 88 bytes, and the embedded structure set holds 1,234,749 of
/// them (only 6,213 carry NBT — playtest row 44). Behind a `Box` the struct
/// is a position, a state and one pointer, and cloning still clones the
/// compound itself.
#[derive(Clone, Debug, PartialEq)]
pub struct StructureBlockInfo {
    pub pos: BlockPos,
    pub state: BlockState,
    pub nbt: Option<Box<Compound>>,
}

/// `StructureTemplate.StructureEntityInfo` (`StructureTemplate`).
#[derive(Clone, Debug)]
pub struct StructureEntityInfo {
    /// `StructureEntityInfo.pos` — a `Vec3` relative to the template origin.
    pub pos: Vec3,
    pub block_pos: BlockPos,
    pub nbt: Compound,
}

/// `StructureTemplate.JigsawBlockInfo` (`StructureTemplate`).
///
/// The string fields are `Arc<str>`: `StructureTemplate.getShuffledJigsawBlocks`
/// clones one of these per candidate rotation per piece expansion, and the
/// palette's extracted data is immutable once loaded, so the clones are
/// refcount bumps instead of fresh allocations.
#[derive(Clone, Debug)]
pub struct JigsawBlockInfo {
    pub info: StructureBlockInfo,
    pub joint_type: JointType,
    /// `name` nbt string, defaults `JigsawBlockEntity.EMPTY_ID`
    /// ("minecraft:empty", `JigsawBlockEntity`). `None` is vanilla's
    /// null name, which only `FeaturePoolElement` produces
    /// (`FeaturePoolElement`).
    pub name: Option<Arc<str>>,
    /// `pool` nbt string — a template-pool id, defaults `Pools.EMPTY`
    /// ("minecraft:empty", `Pools`).
    pub pool: Arc<str>,
    /// `target` nbt string (`JigsawBlockEntity`).
    pub target: Arc<str>,
    /// `placement_priority` nbt int (`JigsawBlockEntity`).
    pub placement_priority: i32,
    /// `selection_priority` nbt int (`JigsawBlockEntity`).
    pub selection_priority: i32,
}

/// `JigsawBlockEntity.JointType` (`JigsawBlockEntity`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointType {
    Rollable,
    Aligned,
}

impl JigsawBlockInfo {
    /// `JigsawBlockInfo.of` (`StructureTemplate`).
    pub fn of(info: StructureBlockInfo) -> Self {
        let empty = mc_nbt::Compound::new();
        let nbt = info.nbt.as_deref().unwrap_or(&empty);
        Self {
            joint_type: StructureTemplate::get_joint_type(nbt, info.state),
            name: Some(
                nbt.get_str("name")
                    .unwrap_or("minecraft:empty")
                    .into(),
            ),
            pool: nbt
                .get_str("pool")
                .unwrap_or("minecraft:empty")
                .into(),
            target: nbt
                .get_str("target")
                .unwrap_or("minecraft:empty")
                .into(),
            placement_priority: nbt.get_int("placement_priority").unwrap_or(0),
            selection_priority: nbt.get_int("selection_priority").unwrap_or(0),
            info,
        }
    }

    /// `JigsawBlockInfo.withInfo` (`StructureTemplate`).
    pub fn with_info(&self, info: StructureBlockInfo) -> Self {
        Self {
            info,
            joint_type: self.joint_type,
            name: self.name.clone(),
            pool: self.pool.clone(),
            target: self.target.clone(),
            placement_priority: self.placement_priority,
            selection_priority: self.selection_priority,
        }
    }
}


/// `blockEntity instanceof RandomizableContainer` (`StructureTemplate`):
/// true for the block entities that implement the interface —
/// `RandomizableContainerBlockEntity`'s subclasses (`ChestBlockEntity`,
/// `TrappedChestBlockEntity` via `ChestBlockEntity`,
/// `CopperChestBlock` → `BlockEntityTypes.CHEST`,
/// `BarrelBlockEntity`, `ShulkerBoxBlockEntity`,
/// `HopperBlockEntity`, `DispenserBlockEntity`,
/// `DropperBlockEntity` via `DispenserBlockEntity`,
/// `CrafterBlockEntity`) plus `DecoratedPotBlockEntity`,
/// which implements the interface directly.
///
/// Deliberately NOT the "declares a loot table" proxy: `BrushableBlockEntity`
/// (`suspicious_sand`/`suspicious_gravel`, `BrushableBlockEntity`)
/// stores `LootTable`/`LootTableSeed` but extends plain `BlockEntity`, so
/// vanilla draws no `LootTableSeed` for it.
pub(crate) fn is_randomizable_container(state: BlockState) -> bool {
    matches!(
        state.block().block_entity_type(),
        Some(
            "minecraft:chest"
                | "minecraft:trapped_chest"
                | "minecraft:barrel"
                | "minecraft:shulker_box"
                | "minecraft:hopper"
                | "minecraft:dispenser"
                | "minecraft:dropper"
                | "minecraft:crafter"
                | "minecraft:decorated_pot"
        )
    )
}

/// Read one `TAG_List` of numerics as `i32` (`ListTag.getIntOr`).
fn list_ints(list: Option<&List>) -> Vec<i32> {
    list.map(|l| {
        l.iter()
            .map(|t| t.as_f64().unwrap_or(0.0) as i32)
            .collect()
    })
    .unwrap_or_default()
}

/// Read one `TAG_List` of numerics as `f64` (`ListTag.getDoubleOr`).
fn list_doubles(list: Option<&List>) -> Vec<f64> {
    list.map(|l| {
        l.iter()
            .map(|t| t.as_f64().unwrap_or(0.0))
            .collect()
    })
    .unwrap_or_default()
}

/// `NbtUtils.readBlockState` (`NbtUtils`): `{Name, Properties}`
/// where unknown/missing properties keep the block defaults.
/// `StructureTemplate`'s palette entry for a block state. 26.3 renamed the
/// keys from `Name`/`Properties` to `id`/`properties`
/// (`docs/26.3-upgrade-diff.md` §4; the 26.3 structure `.nbt` files carry the
/// new spelling — verified against
/// `data/minecraft/structure/trial_chambers/corridor/end_2.nbt`, whose palette
/// is a list of bare `{id, properties}` compounds).
fn nbt_block_state(tag: &Compound) -> Option<BlockState> {
    let raw = tag
        .get_str("id")
        .or_else(|| tag.get_str("Name"))
        ?;
    let owned;
    let name = if raw.contains(':') {
        raw
    } else {
        owned = format!("minecraft:{raw}");
        &owned
    };
    let mut state = Block::from_name(name)?.default_state();
    if let Some(props) = tag.get_compound("properties").or_else(|| tag.get_compound("Properties")) {
        for (k, v) in props.iter() {
            if let Some(v) = v.as_str() {
                if let Some(s) = state.with_property(k, v) {
                    state = s;
                }
            }
        }
    }
    Some(state)
}

impl StructureTemplate {
    /// `StructureTemplate.load(HolderGetter<Block>, CompoundTag)`
    /// (`StructureTemplate`).
    pub fn load_nbt(id: &str, tag: &Compound) -> Result<Self, String> {
        let size_tag = list_ints(tag.get_list("size"));
        let size = (
            size_tag.first().copied().unwrap_or(0),
            size_tag.get(1).copied().unwrap_or(0),
            size_tag.get(2).copied().unwrap_or(0),
        );
        let empty_list = List::new();
        let block_list = tag.get_list("blocks").unwrap_or(&empty_list);

        let mut palettes = Vec::new();
        if let Some(palette_list_list) = tag.get_list("palettes") {
            for p in 0..palette_list_list.len() {
                let inner = palette_list_list
                    .get(p)
                    .and_then(Tag::as_list)
                    .unwrap_or(&empty_list);
                palettes.push(Self::load_palette(inner, block_list));
            }
        } else {
            let palette_list = tag.get_list("palette").unwrap_or(&empty_list);
            palettes.push(Self::load_palette(palette_list, block_list));
        }

        let mut entities = Vec::new();
        if let Some(entity_list) = tag.get_list("entities") {
            for i in 0..entity_list.len() {
                if let Some(entity_tag) = entity_list.get_compound(i) {
                    let pos = list_doubles(entity_tag.get_list("pos"));
                    let block_pos = list_ints(entity_tag.get_list("blockPos"));
                    if let Some(nbt) = entity_tag.get_compound("nbt") {
                        entities.push(StructureEntityInfo {
                            pos: Vec3::new(
                                pos.first().copied().unwrap_or(0.0),
                                pos.get(1).copied().unwrap_or(0.0),
                                pos.get(2).copied().unwrap_or(0.0),
                            ),
                            block_pos: BlockPos::new(
                                block_pos.first().copied().unwrap_or(0),
                                block_pos.get(1).copied().unwrap_or(0),
                                block_pos.get(2).copied().unwrap_or(0),
                            ),
                            nbt: nbt.clone(),
                        });
                    }
                }
            }
        }

        Ok(Self {
            id: id.to_string(),
            size,
            palettes,
            entities,
        })
    }

    /// `StructureTemplate.loadPalette` (`StructureTemplate`):
    /// builds the `SimplePalette` state table, partitions blocks into
    /// full/other/block-entity lists (`addToLists`), sorts each
    /// by y,x,z (`buildInfoList`) and concatenates.
    fn load_palette(palette_list: &List, block_list: &List) -> Palette {
        // `SimplePalette.addMapping(NbtUtils.readBlockState(...), i)`.
        let mut states = Vec::with_capacity(palette_list.len());
        for i in 0..palette_list.len() {
            states.push(
                palette_list
                    .get_compound(i)
                    .and_then(nbt_block_state)
                    .unwrap_or(BlockState::AIR),
            );
        }

        let mut full_block_list = Vec::new();
        let mut block_entities_list = Vec::new();
        let mut other_blocks_list = Vec::new();
        for i in 0..block_list.len() {
            let Some(block_tag) = block_list.get_compound(i) else {
                continue;
            };
            let pos_tag = list_ints(block_tag.get_list("pos"));
            let pos = BlockPos::new(
                pos_tag.first().copied().unwrap_or(0),
                pos_tag.get(1).copied().unwrap_or(0),
                pos_tag.get(2).copied().unwrap_or(0),
            );
            // `palette.stateFor(blockTag.getIntOr("state", 0))` — out-of-range
            // → `Blocks.AIR` (`SimplePalette.stateFor`).
            let index = block_tag.get_int("state").unwrap_or(0);
            let state = usize::try_from(index)
                .ok()
                .and_then(|u| states.get(u))
                .copied()
                .unwrap_or(BlockState::AIR);
            let info = StructureBlockInfo {
                pos,
                state,
                nbt: block_tag.get_compound("nbt").cloned().map(Box::new),
            };
            // `addToLists` (`StructureTemplate`): block entities
            // first, then full-collision-shape blocks (`hasDynamicShape` is
            // `false` for every vanilla block — `Block`), else
            // the rest.
            if info.nbt.is_some() {
                block_entities_list.push(info);
            } else if info.state.physics().is_collision_shape_full_block {
                full_block_list.push(info);
            } else {
                other_blocks_list.push(info);
            }
        }
        // `buildInfoList` (`StructureTemplate`).
        let key = |b: &StructureBlockInfo| (b.pos.y, b.pos.x, b.pos.z);
        full_block_list.sort_by_key(key);
        other_blocks_list.sort_by_key(key);
        block_entities_list.sort_by_key(key);
        let mut blocks = full_block_list;
        blocks.extend(other_blocks_list);
        blocks.extend(block_entities_list);
        Palette {
            blocks,
            cached_jigsaws: OnceLock::new(),
        }
    }

    /// Load one embedded template by id (`assets/structure/<path>.nbt`).
    ///
    /// `NbtIo.readCompressed` (`NbtIo`) reads through a
    /// `GZIPInputStream`; every embedded `structure/**.nbt` is gzip-compressed
    /// (verified for all 1202 files), but the magic is sniffed so an
    /// uncompressed file still loads.
    pub fn load(id: &str) -> Result<Self, String> {
        let bytes = crate::structure::assets::structure_nbt(id)
            .ok_or_else(|| format!("unknown structure template {id}"))?;
        Self::load_bytes(id, bytes)
    }

    /// Load one template from raw `.nbt` bytes — the datapack-overlay
    /// twin of [`Self::load`] (`RegistrySet::template_nbt`). Same
    /// gzip sniffing (`NbtIo.readCompressed`, `NbtIo`).
    ///
    /// Uses a zero-DOM streaming binary NBT parser (`EG10`) so the ~99.5% of
    /// template blocks without block-entity NBT allocate zero `IndexMap`/`String`s,
    /// falling back to the full DOM loader on any non-standard NBT layout.
    pub fn load_bytes(id: &str, bytes: &[u8]) -> Result<Self, String> {
        if let Some(template) = try_load_template_streaming(id, bytes) {
            return Ok(template);
        }
        Self::load_bytes_dom(id, bytes)
    }

    fn load_bytes_dom(id: &str, bytes: &[u8]) -> Result<Self, String> {
        let (name, tag) = if bytes.starts_with(&[0x1f, 0x8b]) {
            mc_nbt::binary::read_gzip_named_with(bytes, &mut mc_nbt::Accounter::unlimited())
        } else {
            mc_nbt::read_named(bytes)
        }
        .map_err(|e| format!("{id}: {e}"))?;
        let _ = name;
        Self::load_nbt(id, &tag)
    }

    /// `new StructureTemplate()` (`StructureTemplate`): no palettes,
    /// `size = Vec3i.ZERO`. `StructureTemplateManager.getOrCreate` hands this
    /// out for an id no source has (`StructureTemplateManager`).
    pub fn empty(id: &str) -> Self {
        Self {
            id: id.to_string(),
            size: (0, 0, 0),
            palettes: Vec::new(),
            entities: Vec::new(),
        }
    }

    /// `StructureTemplate.getSize` (`StructureTemplate`).
    pub fn size(&self) -> (i32, i32, i32) {
        self.size
    }

    /// `StructureTemplate.getSize(Rotation)` (`StructureTemplate`).
    pub fn get_size_rotated(&self, rotation: Rotation) -> (i32, i32, i32) {
        match rotation {
            Rotation::CounterClockwise90 | Rotation::Clockwise90 => {
                (self.size.2, self.size.1, self.size.0)
            }
            _ => self.size,
        }
    }

    /// `StructureTemplate.getJigsaws` (`StructureTemplate`).
    pub fn get_jigsaws(&self, position: BlockPos, rotation: Rotation) -> Vec<JigsawBlockInfo> {
        if self.palettes.is_empty() {
            return Vec::new();
        }
        let mut settings = StructurePlaceSettings {
            rotation,
            ..StructurePlaceSettings::default()
        };
        let jigsaws = settings
            .get_random_palette(&self.palettes, Some(position))
            .jigsaws();
        jigsaws
            .iter()
            .map(|jigsaw| {
                // The transformed info drops the block NBT: every reader of
                // `JigsawBlockInfo` (`JigsawPlacement`, `canAttach`, the
                // expansion-hack pool sizing) uses the position, state and
                // the fields `of` extracted at load, and deep-cloning the
                // compound per query was the bulk of `getShuffledJigsawBlocks`'s
                // allocation. Vanilla keeps it because `withInfo` shares the
                // immutable `StructureBlockInfo` shape; here the fields carry
                // everything the consumers read (`StructureTemplate`).
                jigsaw.with_info(StructureBlockInfo {
                    pos: Self::calculate_relative_position(&settings, jigsaw.info.pos)
                        .offset(position.x, position.y, position.z),
                    state: rotate_state(jigsaw.info.state, settings.rotation),
                    nbt: None,
                })
            })
            .collect()
    }

    /// `StructureTemplate.filterBlocks(pos, settings, block)` /
    /// `filterBlocks(pos, settings, block, absolute)`
    /// (`StructureTemplate`).
    pub fn filter_blocks(
        &self,
        position: BlockPos,
        settings: &mut StructurePlaceSettings,
        block: Block,
        absolute: bool,
    ) -> Vec<StructureBlockInfo> {
        let mut result = Vec::new();
        let bounding_box = settings.bounding_box;
        if self.palettes.is_empty() {
            return result;
        }
        // `settings.getRandomPalette(this.palettes, position).blocks(block)`
        //  — streamed to avoid the vanilla cache's extra vector.
        let palette = settings.get_random_palette(&self.palettes, Some(position));
        for block_info in palette.blocks() {
            if block_info.state.block() != block {
                continue;
            }
            let pos = if absolute {
                Self::calculate_relative_position(settings, block_info.pos)
                    .offset(position.x, position.y, position.z)
            } else {
                block_info.pos
            };
            if bounding_box.is_none() || bounding_box.is_some_and(|bb| bb.is_inside_pos(pos)) {
                result.push(StructureBlockInfo {
                    pos,
                    state: rotate_state(block_info.state, settings.rotation),
                    nbt: block_info.nbt.clone(),
                });
            }
        }
        result
    }

    /// `StructureTemplate.calculateConnectedPosition`
    /// (`StructureTemplate`).
    pub fn calculate_connected_position(
        settings1: &StructurePlaceSettings,
        connection1: BlockPos,
        settings2: &StructurePlaceSettings,
        connection2: BlockPos,
    ) -> BlockPos {
        let marker_pos1 = Self::calculate_relative_position(settings1, connection1);
        let marker_pos2 = Self::calculate_relative_position(settings2, connection2);
        marker_pos1.offset(-marker_pos2.x, -marker_pos2.y, -marker_pos2.z)
    }

    /// `StructureTemplate.calculateRelativePosition`
    /// (`StructureTemplate`).
    pub fn calculate_relative_position(
        settings: &StructurePlaceSettings,
        pos: BlockPos,
    ) -> BlockPos {
        Self::transform(pos, settings.mirror, settings.rotation, settings.rotation_pivot)
    }

    /// `StructureTemplate.placeInWorld` (`StructureTemplate`).
    ///
    /// `StructureLevel` divergences (documented in `world.rs`): `setBlock`
    /// never fails, `LiquidBlockContainer` is approximated by the
    /// `waterlogged` property, neighbor-shape updates become
    /// `mark_pos_for_postprocessing` marks, and entity spawning forwards the
    /// raw template NBT.
    ///
    /// `random` is `placeInWorld`'s `RandomSource` argument; this port reads it
    /// only for the `LootTableSeed` draw (`StructureTemplate`).
    /// Structure pieces pass their generation `WorldgenRandom` wrapped in
    /// `WrngAdapter`, so that draw is `WorldgenRandom.nextLong`
    /// (`BitRandomSource.nextLong`, `BitRandomSource`: two counted `next(32)` draws).
    #[allow(clippy::too_many_arguments)]
    pub fn place_in_world(
        &self,
        level: &mut dyn StructureLevel,
        pos: BlockPos,
        reference_pos: BlockPos,
        settings: &mut StructurePlaceSettings,
        random: &mut dyn crate::feature::Rng,
        flags: i32,
    ) -> bool {
        if self.palettes.is_empty() {
            return false;
        }
        // `settings.getRandomPalette(this.palettes, position)`.
        let block_info_list: &[StructureBlockInfo] = settings
            .get_random_palette(&self.palettes, Some(pos))
            .blocks();
        if (block_info_list.is_empty()
            && (settings.ignore_entities || self.entities.is_empty()))
            || self.size.0 < 1
            || self.size.1 < 1
            || self.size.2 < 1
        {
            return false;
        }

        let bounding_box = settings.bounding_box;
        let apply_waterlogging = settings.should_apply_waterlogging();
        let mut to_fill: Vec<BlockPos> =
            Vec::with_capacity(if apply_waterlogging { block_info_list.len() } else { 0 });
        // `lockedFluids` membership tests are linear in vanilla too; a set
        // keeps the same observable behavior.
        let mut locked_fluids: FxHashSet<BlockPos> = FxHashSet::default();
        let mut placed: Vec<(BlockPos, Option<Box<Compound>>)> =
            Vec::with_capacity(block_info_list.len());
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut min_z = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        let mut max_z = i32::MIN;
        let processed = Self::process_block_infos(
            level,
            pos,
            reference_pos,
            settings,
            block_info_list,
        );

        for block_info in &processed {
            let block_pos = block_info.pos;
            if bounding_box.is_some() && !bounding_box.unwrap().is_inside_pos(block_pos) {
                continue;
            }
            // `level.getFluidState(blockPos)` — read through the
            // written block's physics; `fluid_source`/`waterlogged` mirror
            // `FluidState.isSource`/`is(WATER)`.
            let prev = level.block_state(block_pos).physics();
            let prev_is_source = prev.fluid_source;
            let prev_is_water = prev.waterlogged;
            let mut state = mirror_state(block_info.state, settings.mirror);
            state = rotate_state(state, settings.rotation);
            if block_info.nbt.is_some() {
                // `StructureTemplate`:
                // silently discard the old block entity before loading the template NBT.
                level.set_block_state_flags(block_pos, block("minecraft:barrier"), 820);
            }
            // `level.setBlock(blockPos, state, updateMode)` — the
            // protochunk write path never rejects, but the flags still decide
            // whether the position is marked for post-processing
            // (`WorldGenRegion`): `SinglePoolElement.place`
            // passes 18, so structure templates never mark.
            level.set_block_state_flags(block_pos, state, flags);
            min_x = min_x.min(block_pos.x);
            min_y = min_y.min(block_pos.y);
            min_z = min_z.min(block_pos.z);
            max_x = max_x.max(block_pos.x);
            max_y = max_y.max(block_pos.y);
            max_z = max_z.max(block_pos.z);
            placed.push((block_pos, block_info.nbt.clone()));
            if let Some(nbt) = block_info.nbt.as_deref() {
                // `BlockEntity blockEntity = level.getBlockEntity(...)` — only
                // when the freshly-placed block carries one.
                if level.block_entity(block_pos).is_some() {
                    let mut tag = nbt.clone();
                    // `if (!DEBUG_STRUCTURE_EDIT_MODE && blockEntity instanceof
                    // RandomizableContainer) nbt.putLong("LootTableSeed",
                    // random.nextLong())` (`StructureTemplate`).
                    // The gate is the block entity's CLASS, not whether the NBT
                    // declares a loot table: a `BrushableBlockEntity`
                    // (`suspicious_sand`/`suspicious_gravel`, `BrushableBlockEntity`
                    // extends `BlockEntity`) holds `LootTable`/`LootTableSeed`
                    // in its own fields but is NOT a `RandomizableContainer`
                    // (`RandomizableContainer`), so vanilla draws
                    // NOTHING for it. Gating on the NBT instead burned two
                    // `nextLong` draws of the shared decoration RNG per
                    // archaeology cell.
                    if is_randomizable_container(state) {
                        tag.put_long("LootTableSeed", random.next_long());
                    }
                    let loot_table = tag.get_str("LootTable").map(str::to_string);
                    let loot_seed = tag.get_long("LootTableSeed").unwrap_or(0);
                    // `blockEntity.loadWithComponents(nbt)` —
                    // the level's in-place block-entity NBT; when the level has
                    // no BE store for this position, the loot pair still goes
                    // through `set_loot_block_entity` (the chunk's own
                    // `ChestBlockEntity.setLootTable` path).
                    match level.block_entity_nbt_mut(block_pos) {
                        Some(be_nbt) => {
                            // `blockEntity.loadWithComponents(nbt)` (StructureTemplate)
                            // updates the in-place BE: the type and position stay with the BE
                            // object, and a template's NBT carries no position (vanilla writes it
                            // with `saveWithId`, BlockEntity, which stores `id` only,
                            // and AppendLoot may add loot data to a block that had none). Only the
                            // data fields are replaced; overwriting the whole compound dropped the
                            // `id`/`x`/`y`/`z` skeleton and persisted entries that load at 0,0,0.
                            let mut merged = Compound::new();
                            for key in ["id", "x", "y", "z"] {
                                if let Some(v) = be_nbt.get(key) {
                                    merged.insert(key, v.clone());
                                }
                            }
                            for (key, v) in tag.iter() {
                                if !matches!(key, "id" | "x" | "y" | "z") {
                                    merged.insert(key, v.clone());
                                }
                            }
                            *be_nbt = merged;
                        }
                        None => {
                            if let Some(loot_table) = loot_table {
                                level.set_loot_block_entity(block_pos, &loot_table, loot_seed);
                            }
                        }
                    }
                }
            }

            if apply_waterlogging {
                // `previousFluidState != null` is always true here.
                let new_physics = state.physics();
                if new_physics.fluid_source {
                    // `state.getFluidState().isSource()`.
                    locked_fluids.insert(block_pos);
                } else if state.property("waterlogged").is_some() {
                    // `state.getBlock() instanceof LiquidBlockContainer`
                    //  — approximated by the presence of the
                    // `waterlogged` property (covers every worldgen case;
                    // Seagrass-style containers lack it and fall through).
                    // `canPlaceLiquid` accepts WATER only
                    // (`LiquidBlockContainer.placeLiquid`).
                    if prev_is_water {
                        if let Some(waterlogged) = state.with_property("waterlogged", "true")
                        {
                            level.set_block_state(block_pos, waterlogged);
                        }
                        level.schedule_fluid_tick(block_pos);
                    }
                    if !prev_is_source {
                        to_fill.push(block_pos);
                    }
                }
            }
        }

        // The water-flood pass (`StructureTemplate`): fill
        // `LiquidBlockContainer` blocks whose neighborhood found a source.
        let directions = [
            Direction::Up,
            Direction::North,
            Direction::East,
            Direction::South,
            Direction::West,
        ];
        let mut filled = true;
        while filled && !to_fill.is_empty() {
            filled = false;
            let mut i = 0;
            while i < to_fill.len() {
                let pos = to_fill[i];
                // `toPlace` is the cell's own fluid, or the first non-locked source neighbour in
                // `directions` order. Lava sources count too (`isSource()` takes any
                // fluid), so the chosen fluid's type decides below.
                let cell = level.block_state(pos).physics();
                let mut to_place_is_source = cell.fluid_source;
                let mut to_place_is_water = cell.waterlogged;
                for d in directions {
                    if to_place_is_source {
                        break;
                    }
                    let neighbor_pos = pos.relative(d);
                    let neighbor = level.block_state(neighbor_pos).physics();
                    if neighbor.fluid_source && !locked_fluids.contains(&neighbor_pos) {
                        to_place_is_source = true;
                        to_place_is_water = neighbor.waterlogged;
                    }
                }
                if to_place_is_source {
                    let state = level.block_state(pos);
                    if state.property("waterlogged").is_some() {
                        // `LiquidBlockContainer.placeLiquid` -> `SimpleWaterloggedBlock.placeLiquid`
                        // (SimpleWaterloggedBlock): only `fluidState.is(Fluids.WATER)` waterlogs, and a
                        // rejected lava source leaves the cell untouched. The removal from `toFill` happens either way.
                        if to_place_is_water {
                            if let Some(waterlogged) = state.with_property("waterlogged", "true")
                            {
                                level.set_block_state(pos, waterlogged);
                            }
                            level.schedule_fluid_tick(pos);
                        }
                        filled = true;
                        to_fill.remove(i);
                        continue;
                    }
                }
                i += 1;
            }
        }

        if min_x <= max_x {
            // The host's `Block.updateFromNeighbourShapes`; `None` on levels
            // without block behaviour (mc-worldgen's own test levels) keeps
            // the deferred postprocessing approximation.
            let shape_updater = level.shape_updater();
            if !settings.known_shape {
                // `BitSetDiscreteVoxelShape` filled with every placed pos
                // then `updateShapeAtEdge`.
                let mut shape: FxHashSet<(i32, i32, i32)> = FxHashSet::default();
                for (block_pos, _) in &placed {
                    shape.insert((block_pos.x - min_x, block_pos.y - min_y, block_pos.z - min_z));
                }
                Self::update_shape_at_edge(
                    level,
                    shape_updater.as_deref(),
                    flags,
                    &shape,
                    min_x,
                    min_y,
                    min_z,
                );
            }
            for (block_pos, nbt) in &placed {
                if !settings.known_shape {
                    match shape_updater.as_deref() {
                        Some(updater) => {
                            // `BlockState state = level.getBlockState(blockPos);
                            // BlockState newState = Block.updateFromNeighbourShapes(
                            // state, level, blockPos); if (state != newState)
                            // level.setBlock(blockPos, newState, updateMode & -2 | 16);`
                            // (StructureTemplate). The flag bit 16
                            // suppresses a postprocessing mark on this surface
                            // too: the state is settled here.
                            let state = level.block_state(*block_pos);
                            let new_state = updater.update_from_neighbour_shapes(
                                level,
                                *block_pos,
                                state,
                            );
                            if state != new_state {
                                level.set_block_state_no_postprocess(*block_pos, new_state);
                            }
                            // `level.updateNeighborsAt(blockPos,
                            // newState.getBlock())` — the protochunk
                            // surface runs no neighbour updates during
                            // generation (`StructurePiece.placeBlock` writes
                            // with flags 2 as well).
                        }
                        None => {
                            // Deferred: re-run the shape pass when the chunk
                            // is promoted (`post_process_generation`).
                            level.mark_pos_for_postprocessing(*block_pos);
                        }
                    }
                }
                if nbt.is_some() && level.block_entity(*block_pos).is_some() {
                    // `blockEntity.setChanged()` — no state on
                    // the protochunk side.
                }
            }
        }

        if !settings.ignore_entities {
            // `placeEntities`; `settings.shouldFinalizeEntities()`
            // (`SinglePoolElement.getSettings` sets it, `SinglePoolElement`)
            // decides whether the mob's `finalizeSpawn` runs.
            let finalize_entities = settings.should_finalize_entities();
            self.place_entities(
                level,
                pos,
                settings.mirror,
                settings.rotation,
                settings.rotation_pivot,
                bounding_box,
                finalize_entities,
            );
        }
        true
    }

    /// `StructureTemplate.updateShapeAtEdge` (`StructureTemplate`).
    ///
    /// Every face of the filled shape that looks out of the shape gets the
    /// two-sided `updateShape` retest, in the same write-then-read order
    /// vanilla's `forAllFaces` runs (`state.updateShape(...)`, write when it
    /// changed, then the neighbour against the *new* state). Without a shape
    /// host (`shape_updater == None`) both positions are registered for
    /// postprocessing instead, and the protochunk replays the pass when it
    /// becomes a full chunk.
    ///
    /// Divergence: vanilla enumerates faces through `DiscreteVoxelShape
    /// .forAllFaces`'s axis-cycle order; the port walks the cells and the
    /// six directions in a fixed sorted order. Each face is still applied
    /// once with the same arguments, so only cascades where two faces of the
    /// same pass feed each other could observe the order.
    fn update_shape_at_edge(
        level: &mut dyn StructureLevel,
        shape_updater: Option<&dyn crate::structure::world::ShapeUpdater>,
        flags: i32,
        shape: &FxHashSet<(i32, i32, i32)>,
        start_x: i32,
        start_y: i32,
        start_z: i32,
    ) {
        let mut cells: Vec<(i32, i32, i32)> = shape.iter().copied().collect();
        cells.sort_unstable();
        for (x, y, z) in cells {
            let pos = BlockPos::new(start_x + x, start_y + y, start_z + z);
            for direction in Direction::VALUES {
                let neighbor = pos.relative(direction);
                let local = (neighbor.x - start_x, neighbor.y - start_y, neighbor.z - start_z);
                if !shape.contains(&local) {
                    match shape_updater {
                        Some(updater) => {
                            // `BlockState state = level.getBlockState(pos);
                            // BlockState neighborState = level.getBlockState(neighborPos);
                            // BlockState newState = state.updateShape(...);
                            // if (state != newState) level.setBlock(pos, newState, updateMode & -2);`
                            let state = level.block_state(pos);
                            let neighbor_state = level.block_state(neighbor);
                            let new_state = updater.update_shape(
                                level,
                                pos,
                                state,
                                direction,
                                neighbor,
                                neighbor_state,
                            );
                            if state != new_state {
                                // `level.setBlock(pos, newState, updateMode & -2)`
                                // : the flag bits (including 16, "no
                                // postprocessing mark") survive the `& -2`.
                                level.set_block_state_flags(pos, new_state, flags & -2);
                            }
                            let new_neighbor_state = updater.update_shape(
                                level,
                                neighbor,
                                neighbor_state,
                                direction.opposite(),
                                pos,
                                new_state,
                            );
                            if neighbor_state != new_neighbor_state {
                                level.set_block_state_flags(neighbor, new_neighbor_state, flags & -2);
                            }
                        }
                        None => {
                            level.mark_pos_for_postprocessing(pos);
                            level.mark_pos_for_postprocessing(neighbor);
                        }
                    }
                }
            }
        }
    }

    /// `StructureTemplate.placeEntities` (`StructureTemplate`):
    /// transformed block pos, `Pos` list rewrite, `UUID` removal and the
    /// `Entity.rotate`/`Entity.mirror` yaw math (`Entity`).
    fn place_entities(
        &self,
        level: &mut dyn StructureLevel,
        position: BlockPos,
        mirror: Mirror,
        rotation: Rotation,
        pivot: BlockPos,
        bounding_box: Option<BoundingBox>,
        finalize_entities: bool,
    ) {
        for entity_info in &self.entities {
            let block_pos = Self::transform(entity_info.block_pos, mirror, rotation, pivot)
                .offset(position.x, position.y, position.z);
            if bounding_box.is_some() && !bounding_box.unwrap().is_inside_pos(block_pos) {
                continue;
            }
            let mut tag = entity_info.nbt.clone();
            let relative = Self::transform_vec(entity_info.pos, mirror, rotation, pivot);
            let pos = Vec3::new(
                relative.x + position.x as f64,
                relative.y + position.y as f64,
                relative.z + position.z as f64,
            );
            tag.put_list(
                "Pos",
                List::from_vec(vec![
                    Tag::Double(pos.x),
                    Tag::Double(pos.y),
                    Tag::Double(pos.z),
                ]),
            );
            tag.remove("UUID");
            // `Entity.rotate(rotation)` then `+ entity.mirror(mirror) -
            // entity.getYRot()` (`StructureTemplate`,
            // `Entity`) — `mirror` acts on the ORIGINAL yaw.
            let rot_tag = tag.get_list("Rotation");
            let yaw = rot_tag
                .and_then(|l| l.first())
                .and_then(Tag::as_f64)
                .unwrap_or(0.0) as f32;
            let pitch = rot_tag
                .and_then(|l| l.get(1))
                .and_then(Tag::as_f64)
                .unwrap_or(0.0) as f32;
            let angle = wrap_degrees_f32(yaw);
            let rotated = match rotation {
                Rotation::Clockwise180 => angle + 180.0,
                Rotation::CounterClockwise90 => angle + 270.0,
                Rotation::Clockwise90 => angle + 90.0,
                Rotation::None => angle,
            };
            let mirrored = match mirror {
                Mirror::FrontBack => -angle,
                Mirror::LeftRight => 180.0 - angle,
                Mirror::None => angle,
            };
            let y_rot = rotated + mirrored - yaw;
            tag.put_list(
                "Rotation",
                List::from_vec(vec![Tag::Float(y_rot), Tag::Float(pitch)]),
            );
            // `EntityType.create(tag, ...)` needs the `id` (`EntityType`);
            // missing ids are skipped like vanilla's `Optional.empty()`.
            if let Some(id) = tag.get_str("id") {
                let id = id.to_string();
                // `if (finalizeEntities && entity instanceof Mob)
                // mob.finalizeSpawn(level, level.getCurrentDifficultyAt(
                // BlockPos.containing(pos)), EntitySpawnReason.STRUCTURE, null)`
                // (`StructureTemplate`): run BEFORE
                // `addFreshEntityWithPassengers`, because the spawn
                // chain draws from the region random.
                let finalized = if finalize_entities {
                    let block = BlockPos::new(
                        pos.x.floor() as i32,
                        pos.y.floor() as i32,
                        pos.z.floor() as i32,
                    );
                    crate::structure::finalize_spawn::finalize_structure_entity(
                        level, &id, block, tag,
                    )
                } else {
                    crate::structure::finalize_spawn::Finalized::plain(tag)
                };
                finalized.add_to(level, &id, pos.x, pos.y, pos.z);
            }
        }
    }

    /// `StructureTemplate.processBlockInfos`
    /// (`StructureTemplate`): relative-position transform,
    /// processor chain per block, then each processor's `finalizeProcessing`.
    pub fn process_block_infos(
        level: &dyn StructureLevel,
        position: BlockPos,
        reference_pos: BlockPos,
        settings: &mut StructurePlaceSettings,
        block_info_list: &[StructureBlockInfo],
    ) -> Vec<StructureBlockInfo> {
        let mut original_block_info_list = Vec::new();
        let mut processed_block_info_list = Vec::new();
        // `processOnlyInCurrentChunk` (`StructureTemplate`, 26.2): unless a processor
        // evaluates the entire piece state, blocks outside the chunk's bounding box skip processing.
        let process_only_in_current_chunk = !settings
            .processors
            .iter()
            .any(|p| p.as_processor().evaluates_entire_piece_state());
        let chunk_bb = settings.bounding_box;
        for block_info in block_info_list {
            let block_pos = Self::calculate_relative_position(settings, block_info.pos)
                .offset(position.x, position.y, position.z);
            if process_only_in_current_chunk && chunk_bb.is_some_and(|bb| !bb.is_inside_pos(block_pos)) {
                continue;
            }
            let mut processed = Some(StructureBlockInfo {
                pos: block_pos,
                state: block_info.state,
                nbt: block_info.nbt.clone(),
            });
            // Take the list so `&mut settings` can reach `get_random` inside
            // `process_block` (observationally identical: the processors vec
            // itself is never mutated during processing).
            let processors = std::mem::take(&mut settings.processors);
            for processor in &processors {
                let Some(current) = processed.take() else {
                    break;
                };
                processed = processor.as_processor().process_block(
                    level,
                    position,
                    reference_pos,
                    block_info.pos,
                    &current,
                    settings,
                );
            }
            settings.processors = processors;
            if let Some(processed_info) = processed {
                processed_block_info_list.push(processed_info);
                original_block_info_list.push(block_info.clone());
            }
        }
        let processors = std::mem::take(&mut settings.processors);
        for processor in &processors {
            processed_block_info_list = processor.as_processor().finalize_processing(
                level,
                position,
                reference_pos,
                &original_block_info_list,
                processed_block_info_list,
                settings,
            );
        }
        settings.processors = processors;
        processed_block_info_list
    }

    /// `StructureTemplate.transform(BlockPos, Mirror, Rotation, BlockPos)`
    /// (`StructureTemplate`).
    pub fn transform(
        pos: BlockPos,
        mirror: Mirror,
        rotation: Rotation,
        pivot: BlockPos,
    ) -> BlockPos {
        let mut x = pos.x;
        let y = pos.y;
        let mut z = pos.z;
        let mut was_mirrored = true;
        match mirror {
            Mirror::LeftRight => z = -z,
            Mirror::FrontBack => x = -x,
            Mirror::None => was_mirrored = false,
        }
        let pivot_x = pivot.x;
        let pivot_z = pivot.z;
        match rotation {
            Rotation::CounterClockwise90 => {
                BlockPos::new(pivot_x - pivot_z + z, y, pivot_x + pivot_z - x)
            }
            Rotation::Clockwise90 => {
                BlockPos::new(pivot_x + pivot_z - z, y, pivot_z - pivot_x + x)
            }
            Rotation::Clockwise180 => {
                BlockPos::new(pivot_x + pivot_x - x, y, pivot_z + pivot_z - z)
            }
            Rotation::None => {
                if was_mirrored {
                    BlockPos::new(x, y, z)
                } else {
                    pos
                }
            }
        }
    }

    /// `StructureTemplate.transform(Vec3, Mirror, Rotation, BlockPos)`
    /// (`StructureTemplate`).
    pub fn transform_vec(
        pos: Vec3,
        mirror: Mirror,
        rotation: Rotation,
        pivot: BlockPos,
    ) -> Vec3 {
        let mut x = pos.x;
        let y = pos.y;
        let mut z = pos.z;
        let mut was_mirrored = true;
        match mirror {
            Mirror::LeftRight => z = 1.0 - z,
            Mirror::FrontBack => x = 1.0 - x,
            Mirror::None => was_mirrored = false,
        }
        let pivot_x = pivot.x as f64;
        let pivot_z = pivot.z as f64;
        match rotation {
            Rotation::CounterClockwise90 => Vec3::new(
                pivot_x - pivot_z + z,
                y,
                pivot_x + pivot_z + 1.0 - x,
            ),
            Rotation::Clockwise90 => Vec3::new(
                pivot_x + pivot_z + 1.0 - z,
                y,
                pivot_z - pivot_x + x,
            ),
            Rotation::Clockwise180 => Vec3::new(
                pivot_x + pivot_x + 1.0 - x,
                y,
                pivot_z + pivot_z + 1.0 - z,
            ),
            Rotation::None => {
                if was_mirrored {
                    Vec3::new(x, y, z)
                } else {
                    pos
                }
            }
        }
    }

    /// `StructureTemplate.getZeroPositionWithTransform`
    /// (`StructureTemplate`).
    pub fn get_zero_position_with_transform(
        &self,
        zero_pos: BlockPos,
        mirror: Mirror,
        rotation: Rotation,
    ) -> BlockPos {
        Self::zero_position_with_transform(zero_pos, mirror, rotation, self.size.0, self.size.2)
    }

    /// `StructureTemplate.getZeroPositionWithTransform(pos, mirror, rotation,
    /// sizeX, sizeZ)` (`StructureTemplate`).
    pub fn zero_position_with_transform(
        zero_pos: BlockPos,
        mirror: Mirror,
        rotation: Rotation,
        size_x: i32,
        size_z: i32,
    ) -> BlockPos {
        let size_x = size_x - 1;
        let size_z = size_z - 1;
        let mirror_delta_x = if mirror == Mirror::FrontBack { size_x } else { 0 };
        let mirror_delta_z = if mirror == Mirror::LeftRight { size_z } else { 0 };
        match rotation {
            Rotation::CounterClockwise90 => zero_pos.offset(
                mirror_delta_z,
                0,
                size_x - mirror_delta_x,
            ),
            Rotation::Clockwise90 => zero_pos.offset(
                size_z - mirror_delta_z,
                0,
                mirror_delta_x,
            ),
            Rotation::Clockwise180 => zero_pos.offset(
                size_x - mirror_delta_x,
                0,
                size_z - mirror_delta_z,
            ),
            Rotation::None => zero_pos.offset(mirror_delta_x, 0, mirror_delta_z),
        }
    }

    /// `StructureTemplate.getBoundingBox(StructurePlaceSettings, BlockPos)`
    /// (`StructureTemplate`).
    pub fn get_bounding_box(
        &self,
        pos: BlockPos,
        settings: &StructurePlaceSettings,
    ) -> BoundingBox {
        Self::get_bounding_box_transformed(
            pos,
            settings.rotation,
            settings.rotation_pivot,
            settings.mirror,
            self.size,
        )
    }

    /// `StructureTemplate.getBoundingBox(position, rotation, pivot, mirror)`
    /// (`StructureTemplate`).
    pub fn get_bounding_box_rotated(
        &self,
        position: BlockPos,
        rotation: Rotation,
        pivot: BlockPos,
        mirror: Mirror,
    ) -> BoundingBox {
        Self::get_bounding_box_transformed(position, rotation, pivot, mirror, self.size)
    }

    /// `StructureTemplate.getBoundingBox` (5-arg, `StructureTemplate`):
    /// transform `ZERO` and `size-1` through the settings' mirror/rotation/
    /// pivot, `BoundingBox.fromCorners`, `move(position)`.
    pub fn get_bounding_box_transformed(
        position: BlockPos,
        rotation: Rotation,
        pivot: BlockPos,
        mirror: Mirror,
        size: (i32, i32, i32),
    ) -> BoundingBox {
        let corner1 = Self::transform(BlockPos::ZERO, mirror, rotation, pivot);
        let corner2 = Self::transform(
            BlockPos::new(size.0 - 1, size.1 - 1, size.2 - 1),
            mirror,
            rotation,
            pivot,
        );
        BoundingBox::from_corners(corner1, corner2).moved(position.x, position.y, position.z)
    }

    /// `StructureTemplate.getJointType` (`StructureTemplate`):
    /// nbt `joint`, defaulting to `getDefaultJointType`.
    pub fn get_joint_type(nbt: &Compound, state: BlockState) -> JointType {
        match nbt.get_str("joint") {
            Some("rollable") => JointType::Rollable,
            Some("aligned") => JointType::Aligned,
            _ => Self::get_default_joint_type(state),
        }
    }

    /// `StructureTemplate.getDefaultJointType` (`StructureTemplate`):
    /// `JigsawBlock.getFrontFacing(state).getAxis().isHorizontal()`. The front
    /// face is the direction part of the `orientation` (`FrontAndTop`)
    /// property — the `<front>_<top>` serialized form's first token.
    pub fn get_default_joint_type(state: BlockState) -> JointType {
        let front_horizontal = state
            .property("orientation")
            .and_then(|o| o.split('_').next())
            .map(|front| !matches!(front, "up" | "down"))
            .unwrap_or(false);
        if front_horizontal {
            JointType::Aligned
        } else {
            JointType::Rollable
        }
    }
}

// ---------------------------------------------------------------------------
// StructurePlaceSettings
// ---------------------------------------------------------------------------

/// The `RandomSource` `StructurePlaceSettings.getRandom` hands out
/// (`StructurePlaceSettings`): either a mutable borrow of the
/// configured shared `random`, or a fresh positional source seeded with
/// `Mth.getSeed(pos)`.
pub enum SettingsRandom<'a> {
    /// `this.random != null` — the same instance every call.
    Shared(std::cell::RefMut<'a, mc_random::RandomSource>),
    /// `this.random == null` — `RandomSource.create(Mth.getSeed(pos))`, new
    /// per call (vanilla never caches it).
    Fresh(mc_random::RandomSource),
}

impl Deref for SettingsRandom<'_> {
    type Target = mc_random::RandomSource;
    fn deref(&self) -> &mc_random::RandomSource {
        match self {
            SettingsRandom::Shared(r) => r,
            SettingsRandom::Fresh(r) => r,
        }
    }
}

impl DerefMut for SettingsRandom<'_> {
    fn deref_mut(&mut self) -> &mut mc_random::RandomSource {
        match self {
            SettingsRandom::Shared(r) => r,
            SettingsRandom::Fresh(r) => r,
        }
    }
}

/// `SettingsRandom` forwards the whole `RandomSource` surface, so processors
/// can hand it to anything expecting `&mut dyn Rng` (`RuleTest::test`,
/// `Direction::get_random_horizontal`, …).
impl crate::feature::Rng for SettingsRandom<'_> {
    fn next_int(&mut self) -> i32 {
        self.deref_mut().next_int()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.deref_mut().next_int_bound(bound)
    }
    fn next_long(&mut self) -> i64 {
        self.deref_mut().next_long()
    }
    fn next_boolean(&mut self) -> bool {
        self.deref_mut().next_boolean()
    }
    fn next_float(&mut self) -> f32 {
        self.deref_mut().next_float()
    }
    fn next_double(&mut self) -> f64 {
        self.deref_mut().next_double()
    }
    fn next_gaussian(&mut self) -> f64 {
        self.deref_mut().next_gaussian()
    }
    fn consume_count(&mut self, rounds: i32) {
        self.deref_mut().consume_count(rounds)
    }
    /// The settings' own source (the shared borrow, or the fresh positional
    /// one) — nested template placement keeps drawing from it.
    fn as_random_source(&mut self) -> Option<&mut mc_random::RandomSource> {
        Some(self.deref_mut())
    }
}

/// `StructurePlaceSettings` (`StructurePlaceSettings`).
#[derive(Clone, Debug)]
pub struct StructurePlaceSettings {
    /// `mirror`.
    pub mirror: Mirror,
    /// `rotation`.
    pub rotation: Rotation,
    /// `rotationPivot`.
    pub rotation_pivot: BlockPos,
    /// `ignoreEntities`.
    pub ignore_entities: bool,
    /// `boundingBox`.
    pub bounding_box: Option<BoundingBox>,
    /// `liquidSettings` — `APPLY_WATERLOGGING` default.
    pub liquid_settings: LiquidSettings,
    /// `random` — a shared source inside a `RefCell` so
    /// `get_random` works from `&self` exactly like vanilla's mutable field.
    pub random: Option<RefCell<mc_random::RandomSource>>,
    /// `palette` — kept for parity; vanilla retains the field.
    pub palette: i32,
    /// `processors` — applied in order by `process_block_infos`.
    pub processors: Vec<Processor>,
    /// `knownShape`.
    pub known_shape: bool,
    /// `finalizeEntities`.
    pub finalize_entities: bool,
}

impl Default for StructurePlaceSettings {
    fn default() -> Self {
        Self {
            mirror: Mirror::None,
            rotation: Rotation::None,
            rotation_pivot: BlockPos::ZERO,
            ignore_entities: false,
            bounding_box: None,
            liquid_settings: LiquidSettings::ApplyWaterlogging,
            random: None,
            palette: 0,
            processors: Vec::new(),
            known_shape: false,
            finalize_entities: false,
        }
    }
}

impl StructurePlaceSettings {
    /// `StructurePlaceSettings.copy` (`StructurePlaceSettings`).
    pub fn copy(&self) -> Self {
        self.clone()
    }

    /// `setMirror`.
    pub fn set_mirror(&mut self, mirror: Mirror) -> &mut Self {
        self.mirror = mirror;
        self
    }

    /// `setRotation`.
    pub fn set_rotation(&mut self, rotation: Rotation) -> &mut Self {
        self.rotation = rotation;
        self
    }

    /// `setRotationPivot`.
    pub fn set_rotation_pivot(&mut self, pivot: BlockPos) -> &mut Self {
        self.rotation_pivot = pivot;
        self
    }

    /// `setIgnoreEntities`.
    pub fn set_ignore_entities(&mut self, ignore_entities: bool) -> &mut Self {
        self.ignore_entities = ignore_entities;
        self
    }

    /// `setBoundingBox`.
    pub fn set_bounding_box(&mut self, bounding_box: BoundingBox) -> &mut Self {
        self.bounding_box = Some(bounding_box);
        self
    }

    /// `setRandom`.
    pub fn set_random(&mut self, random: mc_random::RandomSource) -> &mut Self {
        self.random = Some(RefCell::new(random));
        self
    }

    /// `setLiquidSettings`.
    pub fn set_liquid_settings(&mut self, liquid_settings: LiquidSettings) -> &mut Self {
        self.liquid_settings = liquid_settings;
        self
    }

    /// `setKnownShape`.
    pub fn set_known_shape(&mut self, known_shape: bool) -> &mut Self {
        self.known_shape = known_shape;
        self
    }

    /// `clearProcessors`.
    pub fn clear_processors(&mut self) -> &mut Self {
        self.processors.clear();
        self
    }

    /// `addProcessor`.
    pub fn add_processor(&mut self, processor: Processor) -> &mut Self {
        self.processors.push(processor);
        self
    }

    /// `getMirror`.
    pub fn get_mirror(&self) -> Mirror {
        self.mirror
    }

    /// `getRotation`.
    pub fn get_rotation(&self) -> Rotation {
        self.rotation
    }

    /// `getRotationPivot`.
    pub fn get_rotation_pivot(&self) -> BlockPos {
        self.rotation_pivot
    }

    /// `StructurePlaceSettings.getRandom` (`StructurePlaceSettings`):
    /// the configured source when set (same instance across calls — a
    /// `RefCell` borrow), else a NEW `RandomSource.create(Mth.getSeed(pos))`
    /// per call; `pos == None` → `RandomSource.create(Util.getMillis())`,
    /// ported as `generateUniqueSeed`.
    pub fn get_random(&self, pos: Option<BlockPos>) -> SettingsRandom<'_> {
        if let Some(random) = &self.random {
            SettingsRandom::Shared(random.borrow_mut())
        } else {
            SettingsRandom::Fresh(mc_random::RandomSource::create(match pos {
                Some(pos) => get_seed(pos),
                None => generate_unique_seed(),
            }))
        }
    }

    /// `isIgnoreEntities`.
    pub fn is_ignore_entities(&self) -> bool {
        self.ignore_entities
    }

    /// `getBoundingBox`.
    pub fn get_bounding_box(&self) -> Option<BoundingBox> {
        self.bounding_box
    }

    /// `getKnownShape`.
    pub fn get_known_shape(&self) -> bool {
        self.known_shape
    }

    /// `shouldApplyWaterlogging`.
    pub fn should_apply_waterlogging(&self) -> bool {
        self.liquid_settings == LiquidSettings::ApplyWaterlogging
    }

    /// `getRandomPalette` (`StructurePlaceSettings`).
    pub fn get_random_palette<'a>(
        &mut self,
        palettes: &'a [Palette],
        pos: Option<BlockPos>,
    ) -> &'a Palette {
        assert!(
            !palettes.is_empty(),
            "No palettes"
        );
        let index = self
            .get_random(pos)
            .next_int_bound(palettes.len() as i32);
        &palettes[index as usize]
    }

    /// `setFinalizeEntities`.
    pub fn set_finalize_entities(&mut self, finalize_entities: bool) -> &mut Self {
        self.finalize_entities = finalize_entities;
        self
    }

    /// `shouldFinalizeEntities`.
    pub fn should_finalize_entities(&self) -> bool {
        self.finalize_entities
    }
}

// ---------------------------------------------------------------------------
// StructureTemplateManager
// ---------------------------------------------------------------------------

/// `StructureTemplateManager` (`StructureTemplateManager`): the
/// embedded-asset template source. Templates parse lazily and are cached
/// (`structureRepository` is a `ConcurrentHashMap` of `Optional`).
///
/// The manager answers `.nbt` lookups from the datapack overlay first
/// (`pack_nbt`, the `RegistrySet` snapshot built by
/// [`Self::with_set`]) and falls back to the embedded
/// `assets/structure/**.nbt` — the `RegistryDataLoader`/
/// `RepositorySource` pack-over-vanilla precedence.
pub struct StructureTemplateManager {
    cache: RwLock<FxHashMap<String, Arc<StructureTemplate>>>,
}

impl Default for StructureTemplateManager {
    fn default() -> Self {
        Self::new()
    }
}

impl StructureTemplateManager {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(FxHashMap::default()),
        }
    }

    /// The datapack-overlay manager. Vanilla loads the packs' templates over
    /// the built-in ones (`RegistryDataLoader`) and reads them
    /// from `data/<ns>/structure/**.nbt` (`StructureTemplateManager`).
    /// Every pack template is parsed here, so a malformed `.nbt` is a datapack
    /// load error (`Err`, reported at startup) and never a failure on a
    /// chunkgen worker. Pack templates are cached and win over the embedded
    /// assets in [`Self::get_or_create`].
    pub fn with_set(set: &mc_data::registry_set::RegistrySet) -> Result<Self, String> {
        let mut cache: FxHashMap<String, Arc<StructureTemplate>> = FxHashMap::default();
        for id in set.template_ids() {
            let bytes = set
                .template_nbt(&id)
                .expect("template id listed by template_ids");
            let template = StructureTemplate::load_bytes(&id, bytes)
                .map_err(|e| format!("structure template {id}: {e}"))?;
            cache.insert(id, Arc::new(template));
        }
        Ok(Self {
            cache: RwLock::new(cache),
        })
    }

    /// `StructureTemplateManager.getOrCreate(Identifier)`
    /// (`StructureTemplateManager`): overlay NBT first,
    /// then the embedded assets, parsed on first use. An id no
    /// source has resolves to vanilla's empty template
    /// (`StructureTemplateManager` — the shipped
    /// `ancient_city/walls/no_corners` pool references
    /// `minecraft:ancient_city/walls/intact_horizontal_wall_stairs_5`,
    /// which the jar does not contain); a malformed embedded template is
    /// still an error.
    pub fn get_or_create(&self, id: &str) -> Result<Arc<StructureTemplate>, String> {
        if let Some(t) = self.cache.read().get(id) {
            return Ok(t.clone());
        }
        let template = match StructureTemplate::load(id) {
            Ok(template) => template,
            Err(_) if crate::structure::assets::structure_nbt(id).is_none() => {
                StructureTemplate::empty(id)
            }
            Err(e) => return Err(e),
        };
        let template = Arc::new(template);
        let mut cache = self.cache.write();
        Ok(cache.entry(id.to_string()).or_insert(template).clone())
    }

    /// `StructureTemplateManager.get(Identifier)` (`StructureTemplateManager`):
    /// `tryLoad` over every source, empty when none has the id
    /// (`StructureTemplateManager`). The overlay's
    /// pack templates count as a source.
    pub fn get(&self, id: &str) -> Option<Arc<StructureTemplate>> {
        if let Some(t) = self.cache.read().get(id) {
            return Some(t.clone());
        }
        crate::structure::assets::structure_nbt(id)?;
        self.get_or_create(id).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Playtest row 44: `StructureBlockInfo` must stay small. The embedded
    /// structure set holds 1,234,749 of them; an inline `Compound` (a 72-byte
    /// `IndexMap`) made the struct 88 bytes, and only 6,213 blocks carry NBT.
    /// Behind a `Box` it is a position, a state and one pointer.
    /// Item-3 regression: `get_jigsaws` keeps every extracted jigsaw field
    /// (name/pool/target/priorities/joint) of the palette's cached entries,
    /// in order, while transforming position and state. The NBT clone the
    /// transform used to carry was never read by consumers; these fields are
    /// the whole contract `JigsawPlacement` relies on.
    #[test]
    fn get_jigsaws_preserves_extracted_fields_across_transform() {
        let template = StructureTemplate::load(
            "minecraft:village/plains/houses/plains_armorer_house_1",
        )
        .expect("village template");
        let palette_jigsaws: Vec<JigsawBlockInfo> = template.palettes[0].jigsaws().to_vec();
        assert!(!palette_jigsaws.is_empty(), "village template carries jigsaws");
        let position = BlockPos::new(100, 64, -32);
        let transformed = template.get_jigsaws(position, Rotation::None);
        assert_eq!(transformed.len(), palette_jigsaws.len());
        for (got, original) in transformed.iter().zip(palette_jigsaws.iter()) {
            assert_eq!(got.name.as_deref(), original.name.as_deref());
            assert_eq!(&*got.pool, &*original.pool);
            assert_eq!(&*got.target, &*original.target);
            assert_eq!(got.joint_type, original.joint_type);
            assert_eq!(got.placement_priority, original.placement_priority);
            assert_eq!(got.selection_priority, original.selection_priority);
            // Rotation::None + offset: the position shifts by exactly `position`.
            assert_eq!(
                (got.info.pos.x - original.info.pos.x, got.info.pos.y - original.info.pos.y, got.info.pos.z - original.info.pos.z),
                (position.x, position.y, position.z),
                "jigsaw at {:?}",
                original.info.pos
            );
        }
    }

    #[test]
    fn structure_block_info_stays_small() {
        assert!(
            std::mem::size_of::<StructureBlockInfo>() <= 24,
            "StructureBlockInfo grew to {} bytes",
            std::mem::size_of::<StructureBlockInfo>()
        );
    }

    #[test]
    fn loads_empty_and_village_templates() {
        let empty = StructureTemplate::load("minecraft:empty").expect("empty template");
        assert!(
            !empty.palettes.is_empty(),
            "minecraft:empty should carry one palette"
        );
        let village = StructureTemplate::load(
            "minecraft:village/plains/houses/plains_armorer_house_1",
        )
        .expect("village template");
        assert!(village.size.0 >= 1 && village.size.1 >= 1 && village.size.2 >= 1);
        assert!(!village.palettes.is_empty());
        assert!(!village.palettes[0].blocks().is_empty());
    }

    #[test]
    fn transform_and_bounding_box() {
        // `getBoundingBox(settings, pos)` sanity: 3x2x5 template, 90° rotation
        // about origin pivot mirrors extents into -x.
        let mut settings = StructurePlaceSettings::default();
        settings.set_rotation(Rotation::Clockwise90);
        let size = (3, 2, 5);
        let bb = StructureTemplate::get_bounding_box_transformed(
            BlockPos::ZERO,
            settings.rotation,
            settings.rotation_pivot,
            settings.mirror,
            size,
        );
        assert_eq!(bb.x_span(), 5);
        assert_eq!(bb.z_span(), 3);
    }
    /// `StructurePlaceSettings.getRandom` (`StructurePlaceSettings`):
    /// without a configured source every call is a NEW
    /// `RandomSource.create(Mth.getSeed(pos))`; with one, the SAME source
    /// continues its sequence.
    #[test]
    fn get_random_positional_and_shared_semantics() {
        let settings = StructurePlaceSettings::default();
        let pos = BlockPos::new(1, 2, 3);
        let mut expected = mc_random::RandomSource::create(get_seed(pos));
        let expected_first = expected.next_int();
        let mut first = settings.get_random(Some(pos));
        let mut second = settings.get_random(Some(pos));
        // Both calls are FRESH sources over the same positional seed, so both
        // start the sequence from the top (vanilla never caches the source).
        assert_eq!(first.next_int(), expected_first);
        assert_eq!(second.next_int(), expected_first);
        drop(first);
        drop(second);

        let mut shared = StructurePlaceSettings::default();
        shared.set_random(mc_random::RandomSource::create(42));
        let mut reference = mc_random::RandomSource::create(42);
        let a = {
            let mut r = shared.get_random(None);
            r.next_int()
        };
        let b = {
            let mut r = shared.get_random(None);
            r.next_int()
        };
        assert_eq!(a, reference.next_int());
        assert_eq!(b, reference.next_int());
    }
    /// End-to-end `placeInWorld` (`StructureTemplate`) against a
    /// minimal in-memory level: identity transform places every palette block
    /// at `block.pos + position`, and `knownShape = false` registers the
    /// deferred shape updates.
    #[test]
    fn place_in_world_places_the_whole_palette() {
        struct TestLevel {
            blocks: FxHashMap<(i32, i32, i32), BlockState>,
            marked: Vec<BlockPos>,
            random: mc_random::RandomSource,
        }
        impl StructureLevel for TestLevel {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                *self
                    .blocks
                    .get(&(pos.x, pos.y, pos.z))
                    .unwrap_or(&BlockState::AIR)
            }
            fn biome_at(&self, _pos: BlockPos) -> u16 {
                unreachable!("placeInWorld reads no biome")
            }
            fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
                self.blocks.insert((pos.x, pos.y, pos.z), state);
            }
            fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
                true
            }
            fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
            fn mark_pos_for_postprocessing(&mut self, pos: BlockPos) {
                self.marked.push(pos);
            }
            fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
                64
            }
            fn min_y(&self) -> i32 {
                -64
            }
            fn height_span(&self) -> i32 {
                384
            }
            fn block_entity(&self, _pos: BlockPos) -> Option<Compound> {
                None
            }
            fn block_entity_nbt_mut(&mut self, _pos: BlockPos) -> Option<&mut Compound> {
                None
            }
            fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {}
            fn add_fresh_entity(
                &mut self,
                _ty: &str,
                _x: f64,
                _y: f64,
                _z: f64,
                _nbt: Option<&Compound>,
            ) {
            }
            fn seed(&self) -> i64 {
                20260930
            }
            fn random(&mut self) -> &mut mc_random::RandomSource {
                &mut self.random
            }
        }

        let template = StructureTemplate::load(
            "minecraft:village/plains/houses/plains_small_house_1",
        )
        .expect("village template");
        let palette_blocks = template.palettes[0].blocks().len();
        assert!(palette_blocks > 10, "house should have blocks");

        let position = BlockPos::new(100, 64, -100);
        let mut level = TestLevel {
            blocks: FxHashMap::default(),
            marked: Vec::new(),
            random: mc_random::RandomSource::create(1),
        };
        let mut settings = StructurePlaceSettings::default();
        settings.ignore_entities = true;
        settings.known_shape = true;
        let mut random = mc_random::RandomSource::create(2);
        assert!(template.place_in_world(
            &mut level,
            position,
            position,
            &mut settings,
            &mut random,
            2,
        ));

        // Identity mirror/rotation: every palette block lands at `pos + offset`.
        for block_info in template.palettes[0].blocks() {
            let expected_pos = BlockPos::new(
                position.x + block_info.pos.x,
                position.y + block_info.pos.y,
                position.z + block_info.pos.z,
            );
            assert_eq!(
                level.block_state(expected_pos),
                block_info.state,
                "block at {expected_pos:?}"
            );
        }
        assert!(level.marked.is_empty(), "knownShape skips the shape updates");

        // `knownShape = false` registers the deferred neighbour-shape updates.
        let mut level2 = TestLevel {
            blocks: FxHashMap::default(),
            marked: Vec::new(),
            random: mc_random::RandomSource::create(1),
        };
        let mut settings2 = StructurePlaceSettings::default();
        settings2.ignore_entities = true;
        settings2.known_shape = false;
        let mut random2 = mc_random::RandomSource::create(2);
        assert!(template.place_in_world(
            &mut level2,
            position,
            position,
            &mut settings2,
            &mut random2,
            2,
        ));
        assert!(!level2.marked.is_empty());
    }

    /// `StructureTemplate.placeInWorld` (`StructureTemplate`)
    /// draws `random.nextLong()` for a placed block entity only when
    /// `blockEntity instanceof RandomizableContainer`. A `BrushableBlockEntity`
    /// (`suspicious_sand`/`suspicious_gravel`) carries `LootTable` NBT but is
    /// NOT one (`BrushableBlockEntity` extends `BlockEntity`), so the
    /// shared decoration `WorldgenRandom` must stay untouched — this is the
    /// 60-stray-draw residual of the trail-ruins rect (2 draws per
    /// archaeology cell, one commit's worth of downstream feature drift).
    #[test]
    fn place_in_world_draws_the_loot_seed_only_for_randomizable_containers() {
        /// One-block template whose single block carries `LootTable` NBT.
        struct OneBlock {
            blocks: FxHashMap<(i32, i32, i32), BlockState>,
        }
        impl StructureLevel for OneBlock {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                *self
                    .blocks
                    .get(&(pos.x, pos.y, pos.z))
                    .unwrap_or(&BlockState::AIR)
            }
            fn biome_at(&self, _pos: BlockPos) -> u16 {
                unreachable!("placeInWorld reads no biome")
            }
            fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
                self.blocks.insert((pos.x, pos.y, pos.z), state);
            }
            fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
                true
            }
            fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
            fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
            fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
                64
            }
            fn min_y(&self) -> i32 {
                -64
            }
            fn height_span(&self) -> i32 {
                384
            }
            fn block_entity(&self, pos: BlockPos) -> Option<Compound> {
                let state = self.block_state(pos);
                let be = state.block().block_entity_type()?;
                let mut tag = Compound::new();
                tag.insert("id", Tag::String(be.to_string()));
                tag.insert("x", Tag::Int(pos.x));
                tag.insert("y", Tag::Int(pos.y));
                tag.insert("z", Tag::Int(pos.z));
                Some(tag)
            }
            fn block_entity_nbt_mut(&mut self, _pos: BlockPos) -> Option<&mut Compound> {
                None
            }
            fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {}
            fn add_fresh_entity(
                &mut self,
                _ty: &str,
                _x: f64,
                _y: f64,
                _z: f64,
                _nbt: Option<&Compound>,
            ) {
            }
            fn seed(&self) -> i64 {
                0
            }
            fn random(&mut self) -> &mut mc_random::RandomSource {
                unreachable!("placement reads no level random")
            }
        }

        /// Place one block with `LootTable` NBT at `position` and report the
        /// `nextLong` the shared source yields afterwards.
        fn next_long_after_placing(block_state: BlockState) -> i64 {
            let mut loot = Compound::new();
            loot.insert(
                "LootTable",
                Tag::String("minecraft:archaeology/trail_ruins_common".to_string()),
            );
            let template = StructureTemplate {
                id: "test:loot".to_string(),
                size: (1, 1, 1),
                palettes: vec![Palette {
                    blocks: vec![StructureBlockInfo {
                        pos: BlockPos::new(0, 0, 0),
                        state: block_state,
                        nbt: Some(Box::new(loot)),
                    }],
                    cached_jigsaws: OnceLock::new(),
                }],
                entities: Vec::new(),
            };
            let position = BlockPos::new(0, 64, 0);
            let mut level = OneBlock {
                blocks: FxHashMap::default(),
            };
            let mut settings = StructurePlaceSettings::default();
            settings.ignore_entities = true;
            settings.known_shape = true;
            let mut random = mc_random::RandomSource::create(7);
            assert!(template.place_in_world(&mut level, position, position, &mut settings, &mut random, 2));
            random.next_long()
        }

        // `suspicious_gravel` (`BrushableBlockEntity`) — NOT a
        // `RandomizableContainer`: no draw.
        let gravel = block("minecraft:suspicious_gravel");
        let mut reference = mc_random::RandomSource::create(7);
        assert_eq!(
            next_long_after_placing(gravel),
            reference.next_long(),
            "a brushable block entity must not consume the placement RNG"
        );

        // A chest IS one (`ChestBlockEntity extends
        // RandomizableContainerBlockEntity`): one `nextLong`.
        let chest = block("minecraft:chest");
        let mut reference = mc_random::RandomSource::create(7);
        reference.next_long();
        assert_eq!(
            next_long_after_placing(chest),
            reference.next_long(),
            "a chest draws exactly one LootTableSeed long"
        );
    }

    /// Regression (staging beichen-meetups, bank48): placing a template whose
    /// block-entity NBT carries only data (no `id`, no position) must keep the
    /// in-place block entity's `id`/`x`/`y`/`z` — vanilla `loadWithComponents`
    /// updates the existing BE (`StructureTemplate`) instead of
    /// replacing it. Before the fix the stored entry lost its identity and
    /// loaded at 0,0,0 with no type.
    #[test]
    fn place_in_world_keeps_block_entity_identity() {
        /// Block-entity store that creates the `{id, x, y, z}` skeleton on
        /// placement like `FeatureChunk::set_block_state` does.
        struct BeLevel {
            blocks: FxHashMap<(i32, i32, i32), BlockState>,
            entities: FxHashMap<(i32, i32, i32), Compound>,
            random: mc_random::RandomSource,
        }
        impl StructureLevel for BeLevel {
            fn block_state(&self, pos: BlockPos) -> BlockState {
                *self
                    .blocks
                    .get(&(pos.x, pos.y, pos.z))
                    .unwrap_or(&BlockState::AIR)
            }
            fn biome_at(&self, _pos: BlockPos) -> u16 {
                unreachable!("placeInWorld reads no biome")
            }
            fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
                let key = (pos.x, pos.y, pos.z);
                self.blocks.insert(key, state);
                let be = state.block().block_entity_type().unwrap_or("");
                if be.is_empty() {
                    self.entities.remove(&key);
                } else if !self.entities.contains_key(&key) {
                    let mut tag = Compound::new();
                    tag.insert("id", Tag::String(be.to_string()));
                    tag.insert("x", Tag::Int(pos.x));
                    tag.insert("y", Tag::Int(pos.y));
                    tag.insert("z", Tag::Int(pos.z));
                    self.entities.insert(key, tag);
                }
            }
            fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
                true
            }
            fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
            fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
            fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
                64
            }
            fn min_y(&self) -> i32 {
                -64
            }
            fn height_span(&self) -> i32 {
                384
            }
            fn block_entity(&self, pos: BlockPos) -> Option<Compound> {
                self.entities.get(&(pos.x, pos.y, pos.z)).cloned()
            }
            fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut Compound> {
                self.entities.get_mut(&(pos.x, pos.y, pos.z))
            }
            fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {
                unreachable!("the chest has a block entity skeleton; the merge path owns the loot pair");
            }
            fn add_fresh_entity(
                &mut self,
                _ty: &str,
                _x: f64,
                _y: f64,
                _z: f64,
                _nbt: Option<&Compound>,
            ) {
            }
            fn seed(&self) -> i64 {
                20260930
            }
            fn random(&mut self) -> &mut mc_random::RandomSource {
                &mut self.random
            }
        }

        // Saved templates carry the BE data without a position (`saveWithId`).
        let chest = block("minecraft:chest");
        let mut loot = Compound::new();
        loot.insert("LootTable", Tag::String("minecraft:chests/simple_dungeon".to_string()));
        let template = StructureTemplate {
            id: "test:loot_chest".to_string(),
            size: (1, 1, 1),
            palettes: vec![Palette {
                blocks: vec![StructureBlockInfo {
                    pos: BlockPos::new(0, 0, 0),
                    state: chest,
                    nbt: Some(Box::new(loot)),
                }],
                cached_jigsaws: OnceLock::new(),
            }],
            entities: Vec::new(),
        };

        let position = BlockPos::new(100, 64, -100);
        let mut level = BeLevel {
            blocks: FxHashMap::default(),
            entities: FxHashMap::default(),
            random: mc_random::RandomSource::create(1),
        };
        let mut settings = StructurePlaceSettings::default();
        settings.ignore_entities = true;
        settings.known_shape = true;
        let mut random = mc_random::RandomSource::create(2);
        assert!(template.place_in_world(&mut level, position, position, &mut settings, &mut random, 2));

        assert_eq!(level.block_state(position), chest);
        let be = level
            .block_entity(position)
            .expect("the chest keeps its block entity");
        assert_eq!(be.get_str("id"), Some("minecraft:chest"));
        assert_eq!(be.get_int("x"), Some(100));
        assert_eq!(be.get_int("y"), Some(64));
        assert_eq!(be.get_int("z"), Some(-100));
        assert_eq!(
            be.get_str("LootTable"),
            Some("minecraft:chests/simple_dungeon")
        );
        assert!(be.get_long("LootTableSeed").is_some(), "loot seed rolled");
    }

    /// `processBlockInfos` (`StructureTemplate`) with a real
    /// `Processor` chain: `RuleProcessor` rewrites matching states,
    /// `BlockIgnoreProcessor` drops air, and `finalizeProcessing` runs
    /// (`CappedProcessor` is covered by the processor codec test).
    #[test]
    fn process_block_infos_applies_processors_in_order() {
        struct TestLevel;
        impl StructureLevel for TestLevel {
            fn block_state(&self, _pos: BlockPos) -> BlockState {
                BlockState::AIR
            }
            fn biome_at(&self, _pos: BlockPos) -> u16 {
                unreachable!("placeInWorld reads no biome")
            }
            fn set_block_state(&mut self, _pos: BlockPos, _state: BlockState) {}
            fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
                true
            }
            fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
            fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
            fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
                0
            }
            fn min_y(&self) -> i32 {
                0
            }
            fn height_span(&self) -> i32 {
                1
            }
            fn block_entity(&self, _pos: BlockPos) -> Option<Compound> {
                None
            }
            fn block_entity_nbt_mut(&mut self, _pos: BlockPos) -> Option<&mut Compound> {
                None
            }
            fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {}
            fn add_fresh_entity(
                &mut self,
                _ty: &str,
                _x: f64,
                _y: f64,
                _z: f64,
                _nbt: Option<&Compound>,
            ) {
            }
            fn seed(&self) -> i64 {
                0
            }
            fn random(&mut self) -> &mut mc_random::RandomSource {
                unreachable!()
            }
        }

        let stone = crate::feature::blocks::block("minecraft:stone");
        let gold = crate::feature::blocks::block("minecraft:gold_block");
        let dirt = crate::feature::blocks::block("minecraft:dirt");
        let level = TestLevel;
        let input = vec![
            StructureBlockInfo { pos: BlockPos::new(0, 0, 0), state: stone, nbt: None },
            StructureBlockInfo { pos: BlockPos::new(1, 0, 0), state: dirt, nbt: None },
            StructureBlockInfo { pos: BlockPos::new(2, 0, 0), state: BlockState::AIR, nbt: None },
        ];
        let mut settings = StructurePlaceSettings::default();
        settings.processors.push(crate::structure::processor::Processor::Rule(
            crate::structure::processor::RuleProcessor {
                rules: vec![crate::structure::processor::ProcessorRule {
                    input_predicate: crate::feature::rule_test::RuleTest::BlockMatch(
                        stone.block(),
                    ),
                    location_predicate: crate::feature::rule_test::RuleTest::AlwaysTrue,
                    pos_predicate: crate::structure::processor::PosRuleTest::AlwaysTrue,
                    output_state: gold,
                    block_entity_modifier:
                        crate::structure::processor::BlockEntityModifier::Passthrough,
                }],
            },
        ));
        settings.processors.push(crate::structure::processor::Processor::BlockIgnore(
            crate::structure::processor::BlockIgnoreProcessor::air(),
        ));

        let out = StructureTemplate::process_block_infos(
            &level,
            BlockPos::ZERO,
            BlockPos::ZERO,
            &mut settings,
            &input,
        );
        assert_eq!(out.len(), 2, "air is dropped by BlockIgnoreProcessor");
        assert_eq!(out[0].pos, BlockPos::new(0, 0, 0));
        assert_eq!(out[0].state, gold, "stone rewritten by the rule");
        assert_eq!(out[1].state, dirt, "non-matching state passes through");

        // `processOnlyInCurrentChunk` (`StructureTemplate`, 26.2): with a chunk box and
        // no entire-piece processor, blocks outside the box are neither processed nor kept.
        settings.bounding_box = Some(BoundingBox::new(0, 0, 0, 0, 0, 0));
        let boxed = StructureTemplate::process_block_infos(
            &level,
            BlockPos::ZERO,
            BlockPos::ZERO,
            &mut settings,
            &input,
        );
        assert_eq!(boxed.len(), 1, "only the block inside the chunk box survives");
        assert_eq!(boxed[0].pos, BlockPos::new(0, 0, 0));
        assert_eq!(boxed[0].state, gold);
    }

    /// `StructureTemplate.placeInWorld` forwards its `updateMode` to every
    /// write, and `WorldGenRegion.setBlock` marks a
    /// position for post-processing only when bit 16 is clear
    /// (`WorldGenRegion`). `SinglePoolElement.place` passes 18
    /// (`SinglePoolElement`), so a jigsaw piece's template writes
    /// never leave a `soul_sand` `postProcessAbove` mark
    /// (`Blocks`) behind for the promotion replay to apply.
    #[test]
    fn place_in_world_forwards_update_flags_to_post_processing_marks() {
        struct FlagsLevel {
            /// Flags of every write, in order.
            writes: Vec<(BlockPos, i32)>,
            marked: Vec<BlockPos>,
        }
        impl StructureLevel for FlagsLevel {
            fn block_state(&self, _pos: BlockPos) -> BlockState {
                BlockState::AIR
            }
            fn biome_at(&self, _pos: BlockPos) -> u16 {
                unreachable!("placeInWorld reads no biome")
            }
            fn set_block_state(&mut self, pos: BlockPos, _state: BlockState) {
                // The legacy entry point is `setBlock(pos, state, 2)`.
                self.writes.push((pos, 2));
            }
            fn set_block_state_flags(&mut self, pos: BlockPos, state: BlockState, flags: i32) {
                self.writes.push((pos, flags));
                if flags & 16 == 0 {
                    self.mark_pos_for_postprocessing(pos);
                }
                let _ = state;
            }
            fn fluid_state_is_empty(&self, _pos: BlockPos) -> bool {
                true
            }
            fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
            fn mark_pos_for_postprocessing(&mut self, pos: BlockPos) {
                self.marked.push(pos);
            }
            fn height(&self, _ty: crate::structure::HeightmapType, _x: i32, _z: i32) -> i32 {
                0
            }
            fn min_y(&self) -> i32 {
                0
            }
            fn height_span(&self) -> i32 {
                256
            }
            fn block_entity(&self, _pos: BlockPos) -> Option<Compound> {
                None
            }
            fn block_entity_nbt_mut(&mut self, _pos: BlockPos) -> Option<&mut Compound> {
                None
            }
            fn set_loot_block_entity(&mut self, _pos: BlockPos, _loot: &str, _seed: i64) {}
            fn add_fresh_entity(
                &mut self,
                _ty: &str,
                _x: f64,
                _y: f64,
                _z: f64,
                _nbt: Option<&Compound>,
            ) {
            }
            fn seed(&self) -> i64 {
                0
            }
            fn random(&mut self) -> &mut mc_random::RandomSource {
                unreachable!()
            }
        }

        let template = StructureTemplate {
            id: "test:flags".to_string(),
            size: (1, 1, 1),
            palettes: vec![Palette {
                blocks: vec![StructureBlockInfo {
                    pos: BlockPos::new(0, 0, 0),
                    state: block("minecraft:soul_sand"),
                    nbt: None,
                }],
                cached_jigsaws: OnceLock::new(),
            }],
            entities: Vec::new(),
        };
        let position = BlockPos::new(0, 0, 0);

        // `SinglePoolElement.place` (`SinglePoolElement`): flag 18.
        let mut piece = FlagsLevel {
            writes: Vec::new(),
            marked: Vec::new(),
        };
        let mut settings = StructurePlaceSettings::default();
        settings.known_shape = true;
        let mut random = mc_random::RandomSource::create(1);
        assert!(template.place_in_world(
            &mut piece,
            position,
            position,
            &mut settings,
            &mut random,
            18,
        ));
        assert_eq!(piece.writes, vec![(position, 18)], "the caller's flags reach the write");
        assert!(piece.marked.is_empty(), "flag 16 suppresses the post-processing mark");

        // `TemplateStructurePiece.postProcess` (`TemplateStructurePiece`)
        // passes 2, which does mark.
        let mut template_piece = FlagsLevel {
            writes: Vec::new(),
            marked: Vec::new(),
        };
        let mut settings = StructurePlaceSettings::default();
        settings.known_shape = true;
        let mut random = mc_random::RandomSource::create(1);
        assert!(template.place_in_world(
            &mut template_piece,
            position,
            position,
            &mut settings,
            &mut random,
            2,
        ));
        assert_eq!(template_piece.writes, vec![(position, 2)]);
        assert_eq!(template_piece.marked, vec![position]);
    }

    /// `EG10` parity: streaming binary NBT template loader matches the full DOM loader
    /// bit-for-bit across diverse real embedded templates (multi-palette, BEs, entities).
    #[test]
    fn streaming_template_loader_matches_dom_loader() {
        let mut tested = 0usize;
        let ids: Vec<&str> = crate::structure::assets::structure_nbt_ids()
            .into_iter()
            .take(80)
            .collect();
        for id in ids {
            let bytes = crate::structure::assets::structure_nbt(id).expect("embedded bytes");
            let dom = StructureTemplate::load_bytes_dom(id, bytes).expect("dom load");
            let stream = try_load_template_streaming(id, bytes)
                .unwrap_or_else(|| panic!("streaming parser fell back on vanilla template {id}"));
            assert_eq!(stream.size, dom.size, "{id} size");
            assert_eq!(stream.palettes.len(), dom.palettes.len(), "{id} palettes.len");
            for (pi, (sp, dp)) in stream.palettes.iter().zip(dom.palettes.iter()).enumerate() {
                assert_eq!(sp.blocks, dp.blocks, "{id} palette {pi} blocks");
            }
            assert_eq!(stream.entities.len(), dom.entities.len(), "{id} entities.len");
            for (ei, (se, de)) in stream.entities.iter().zip(dom.entities.iter()).enumerate() {
                assert_eq!(se.pos.x.to_bits(), de.pos.x.to_bits(), "{id} entity {ei} x");
                assert_eq!(se.pos.y.to_bits(), de.pos.y.to_bits(), "{id} entity {ei} y");
                assert_eq!(se.pos.z.to_bits(), de.pos.z.to_bits(), "{id} entity {ei} z");
                assert_eq!(se.block_pos, de.block_pos, "{id} entity {ei} block_pos");
                assert_eq!(se.nbt, de.nbt, "{id} entity {ei} nbt");
            }
            tested += 1;
        }
        assert!(tested >= 50, "expected >= 50 embedded templates tested, got {tested}");
    }

}

// ---------------------------------------------------------------------------
// EG10: Zero-DOM streaming binary NBT reader for StructureTemplate
// ---------------------------------------------------------------------------

struct NbtCursor<'a> {
    cur: &'a [u8],
}

impl<'a> NbtCursor<'a> {
    #[inline]
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.cur.len() < n {
            return None;
        }
        let (head, tail) = self.cur.split_at(n);
        self.cur = tail;
        Some(head)
    }

    #[inline]
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    #[inline]
    fn u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    #[inline]
    fn i32(&mut self) -> Option<i32> {
        let b = self.take(4)?;
        Some(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn f64(&mut self) -> Option<f64> {
        let b = self.take(8)?;
        Some(f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    /// Zero-copy ASCII MUTF-8 string reader; returns `None` on non-ASCII so caller
    /// falls back cleanly to full MUTF-8 DOM decoding.
    #[inline]
    fn ascii_utf(&mut self) -> Option<&'a str> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        if bytes.iter().all(|&b| b != 0 && b < 0x80) {
            // SAFETY: all bytes are 1..=127, valid UTF-8.
            Some(unsafe { std::str::from_utf8_unchecked(bytes) })
        } else {
            None
        }
    }

    fn skip_payload(&mut self, tag_id: u8, depth: u32) -> Option<()> {
        if depth > 512 {
            return None;
        }
        const FIXED: [usize; 7] = [0, 1, 2, 4, 8, 4, 8];
        match tag_id {
            1..=6 => {
                self.take(FIXED[tag_id as usize])?;
            }
            7 | 11 | 12 => {
                let n = usize::try_from(self.i32()?).ok()?;
                let width = match tag_id {
                    7 => 1,
                    11 => 4,
                    _ => 8,
                };
                self.take(n.checked_mul(width)?)?;
            }
            8 => {
                let len = self.u16()? as usize;
                self.take(len)?;
            }
            9 => {
                let elem = self.u8()?;
                let n = usize::try_from(self.i32()?).ok()?;
                if n > 0 {
                    match elem {
                        0 => return None,
                        1..=6 => {
                            self.take(n.checked_mul(FIXED[elem as usize])?)?;
                        }
                        _ => {
                            for _ in 0..n {
                                self.skip_payload(elem, depth + 1)?;
                            }
                        }
                    }
                }
            }
            10 => loop {
                let eid = self.u8()?;
                if eid == 0 {
                    break;
                }
                let klen = self.u16()? as usize;
                self.take(klen)?;
                self.skip_payload(eid, depth + 1)?;
            },
            _ => return None,
        }
        Some(())
    }

    fn read_int_list3(&mut self) -> Option<[i32; 3]> {
        let elem = self.u8()?;
        let count = usize::try_from(self.i32()?).ok()?;
        let mut out = [0i32; 3];
        if count == 0 {
            return Some(out);
        }
        if elem != 3 {
            return None;
        }
        for i in 0..count {
            let v = self.i32()?;
            if i < 3 {
                out[i] = v;
            }
        }
        Some(out)
    }

    fn read_double_list3(&mut self) -> Option<[f64; 3]> {
        let elem = self.u8()?;
        let count = usize::try_from(self.i32()?).ok()?;
        let mut out = [0.0f64; 3];
        if count == 0 {
            return Some(out);
        }
        if elem != 6 {
            return None;
        }
        for i in 0..count {
            let v = self.f64()?;
            if i < 3 {
                out[i] = v;
            }
        }
        Some(out)
    }

    fn read_block_state_compound(&mut self) -> Option<BlockState> {
        let mut name_id: Option<&'a str> = None;
        let mut name_legacy: Option<&'a str> = None;
        let mut props_slice: Option<&'a [u8]> = None;
        let mut props_legacy: Option<&'a [u8]> = None;
        loop {
            let eid = self.u8()?;
            if eid == 0 {
                break;
            }
            let key = self.ascii_utf()?;
            match (key, eid) {
                ("id", 8) => name_id = Some(self.ascii_utf()?),
                ("Name", 8) => name_legacy = Some(self.ascii_utf()?),
                ("properties", 10) => {
                    props_slice = Some(self.cur);
                    self.skip_payload(10, 1)?;
                }
                ("Properties", 10) => {
                    props_legacy = Some(self.cur);
                    self.skip_payload(10, 1)?;
                }
                _ => self.skip_payload(eid, 1)?,
            }
        }
        let raw_name = name_id.or(name_legacy)?;
        let owned;
        let name = if raw_name.contains(':') {
            raw_name
        } else {
            owned = format!("minecraft:{raw_name}");
            &owned
        };
        let mut state = Block::from_name(name)?.default_state();
        if let Some(pbytes) = props_slice.or(props_legacy) {
            let mut pc = NbtCursor { cur: pbytes };
            loop {
                let peid = pc.u8()?;
                if peid == 0 {
                    break;
                }
                let pk = pc.ascii_utf()?;
                if peid == 8 {
                    let pv = pc.ascii_utf()?;
                    if let Some(s) = state.with_property(pk, pv) {
                        state = s;
                    }
                } else {
                    pc.skip_payload(peid, 2)?;
                }
            }
        }
        Some(state)
    }

    fn read_palette_list(&mut self) -> Option<Vec<BlockState>> {
        let elem = self.u8()?;
        let count = usize::try_from(self.i32()?).ok()?;
        if count == 0 {
            return Some(Vec::new());
        }
        if elem != 10 {
            return None;
        }
        let mut states = Vec::with_capacity(count);
        for _ in 0..count {
            // `nbt_block_state` returns `None` for unknown block names -> `BlockState::AIR`.
            // Our `read_block_state_compound` may return `None` on non-ASCII or unknown block;
            // fall back cleanly on `None` so unknown blocks still match DOM exactly.
            states.push(self.read_block_state_compound()?);
        }
        Some(states)
    }

    fn read_named_compound_at(&mut self, entry_start: &'a [u8]) -> Option<Compound> {
        let mut sub = entry_start;
        let (_, tag) = mc_nbt::binary::read_named_from(&mut sub).ok()?;
        self.cur = sub;
        match tag {
            Tag::Compound(c) => Some(c),
            _ => None,
        }
    }
}

fn build_palette_from_raw(
    states: &[BlockState],
    raw_blocks: &[(BlockPos, i32, Option<Box<Compound>>)],
) -> Palette {
    let mut full_block_list = Vec::with_capacity(raw_blocks.len());
    let mut block_entities_list = Vec::new();
    let mut other_blocks_list = Vec::new();
    for (pos, index, nbt) in raw_blocks {
        let state = usize::try_from(*index)
            .ok()
            .and_then(|u| states.get(u))
            .copied()
            .unwrap_or(BlockState::AIR);
        let info = StructureBlockInfo {
            pos: *pos,
            state,
            nbt: nbt.clone(),
        };
        if info.nbt.is_some() {
            block_entities_list.push(info);
        } else if info.state.physics().is_collision_shape_full_block {
            full_block_list.push(info);
        } else {
            other_blocks_list.push(info);
        }
    }
    let key = |b: &StructureBlockInfo| (b.pos.y, b.pos.x, b.pos.z);
    full_block_list.sort_by_key(key);
    other_blocks_list.sort_by_key(key);
    block_entities_list.sort_by_key(key);
    let mut blocks = full_block_list;
    blocks.extend(other_blocks_list);
    blocks.extend(block_entities_list);
    Palette {
        blocks,
        cached_jigsaws: OnceLock::new(),
    }
}

fn build_palette_from_raw_owned(
    states: &[BlockState],
    raw_blocks: Vec<(BlockPos, i32, Option<Box<Compound>>)>,
) -> Palette {
    let mut full_block_list = Vec::with_capacity(raw_blocks.len());
    let mut block_entities_list = Vec::new();
    let mut other_blocks_list = Vec::new();
    for (pos, index, nbt) in raw_blocks {
        let state = usize::try_from(index)
            .ok()
            .and_then(|u| states.get(u))
            .copied()
            .unwrap_or(BlockState::AIR);
        let info = StructureBlockInfo { pos, state, nbt };
        if info.nbt.is_some() {
            block_entities_list.push(info);
        } else if info.state.physics().is_collision_shape_full_block {
            full_block_list.push(info);
        } else {
            other_blocks_list.push(info);
        }
    }
    let key = |b: &StructureBlockInfo| (b.pos.y, b.pos.x, b.pos.z);
    full_block_list.sort_by_key(key);
    other_blocks_list.sort_by_key(key);
    block_entities_list.sort_by_key(key);
    let mut blocks = full_block_list;
    blocks.extend(other_blocks_list);
    blocks.extend(block_entities_list);
    Palette {
        blocks,
        cached_jigsaws: OnceLock::new(),
    }
}

fn try_load_template_streaming(id: &str, bytes: &[u8]) -> Option<StructureTemplate> {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        thread_local! {
            static GZIP_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        GZIP_BUF.with(|cell| {
            let mut raw = cell.borrow_mut();
            raw.clear();
            let mut dec = flate2::read::GzDecoder::new(bytes);
            std::io::Read::read_to_end(&mut dec, &mut raw).ok()?;
            let res = parse_template_nbt_streaming(id, &raw);
            if raw.capacity() > 1024 * 1024 {
                *raw = Vec::new();
            }
            res
        })
    } else {
        parse_template_nbt_streaming(id, bytes)
    }
}

fn parse_template_nbt_streaming(id: &str, raw: &[u8]) -> Option<StructureTemplate> {
    let mut c = NbtCursor { cur: raw };
    if c.u8()? != 10 {
        return None;
    }
    let root_name_len = c.u16()? as usize;
    c.take(root_name_len)?;

    let mut size = (0i32, 0i32, 0i32);
    let mut single_palette: Option<Vec<BlockState>> = None;
    let mut multi_palettes: Option<Vec<Vec<BlockState>>> = None;
    let mut raw_blocks: Vec<(BlockPos, i32, Option<Box<Compound>>)> = Vec::new();
    let mut entities: Vec<StructureEntityInfo> = Vec::new();

    loop {
        let eid = c.u8()?;
        if eid == 0 {
            break;
        }
        let key = c.ascii_utf()?;
        match (key, eid) {
            ("size", 9) => {
                let s = c.read_int_list3()?;
                size = (s[0], s[1], s[2]);
            }
            ("palette", 9) => {
                single_palette = Some(c.read_palette_list()?);
            }
            ("palettes", 9) => {
                let elem = c.u8()?;
                let count = usize::try_from(c.i32()?).ok()?;
                let mut plist = Vec::with_capacity(count);
                if count > 0 {
                    if elem != 9 {
                        return None;
                    }
                    for _ in 0..count {
                        plist.push(c.read_palette_list()?);
                    }
                }
                multi_palettes = Some(plist);
            }
            ("blocks", 9) => {
                let elem = c.u8()?;
                let count = usize::try_from(c.i32()?).ok()?;
                raw_blocks.clear();
                if count > 0 {
                    if elem != 10 {
                        return None;
                    }
                    raw_blocks.reserve(count);
                    for _ in 0..count {
                        let mut pos = BlockPos::ZERO;
                        let mut state_idx = 0i32;
                        let mut nbt: Option<Box<Compound>> = None;
                        loop {
                            let entry_start = c.cur;
                            let bid = c.u8()?;
                            if bid == 0 {
                                break;
                            }
                            let bk = c.ascii_utf()?;
                            match (bk, bid) {
                                ("pos", 9) => {
                                    let p = c.read_int_list3()?;
                                    pos = BlockPos::new(p[0], p[1], p[2]);
                                }
                                ("state", 3) => state_idx = c.i32()?,
                                ("nbt", 10) => {
                                    nbt = Some(Box::new(c.read_named_compound_at(entry_start)?));
                                }
                                _ => c.skip_payload(bid, 2)?,
                            }
                        }
                        raw_blocks.push((pos, state_idx, nbt));
                    }
                }
            }
            ("entities", 9) => {
                let elem = c.u8()?;
                let count = usize::try_from(c.i32()?).ok()?;
                entities.clear();
                if count > 0 {
                    if elem != 10 {
                        return None;
                    }
                    entities.reserve(count);
                    for _ in 0..count {
                        let mut pos = [0.0f64; 3];
                        let mut bpos = [0i32; 3];
                        let mut nbt: Option<Compound> = None;
                        loop {
                            let entry_start = c.cur;
                            let fid = c.u8()?;
                            if fid == 0 {
                                break;
                            }
                            let fk = c.ascii_utf()?;
                            match (fk, fid) {
                                ("pos", 9) => pos = c.read_double_list3()?,
                                ("blockPos", 9) => bpos = c.read_int_list3()?,
                                ("nbt", 10) => {
                                    nbt = Some(c.read_named_compound_at(entry_start)?);
                                }
                                _ => c.skip_payload(fid, 2)?,
                            }
                        }
                        if let Some(nbt) = nbt {
                            entities.push(StructureEntityInfo {
                                pos: Vec3::new(pos[0], pos[1], pos[2]),
                                block_pos: BlockPos::new(bpos[0], bpos[1], bpos[2]),
                                nbt,
                            });
                        }
                    }
                }
            }
            _ => c.skip_payload(eid, 1)?,
        }
    }

    let palettes = if let Some(multi) = multi_palettes {
        multi
            .iter()
            .map(|states| build_palette_from_raw(states, &raw_blocks))
            .collect()
    } else {
        let states = single_palette.unwrap_or_default();
        vec![build_palette_from_raw_owned(&states, raw_blocks)]
    };

    Some(StructureTemplate {
        id: id.to_string(),
        size,
        palettes,
        entities,
    })
}
