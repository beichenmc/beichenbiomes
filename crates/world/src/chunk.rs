//! Chunk model for one level column.
//!
//! Mirrors the relevant parts of `chunk
//! {ChunkAccess,LevelChunk}`: section array, FINAL_HEIGHTMAPS heightmaps
//! (`ChunkStatus`), stored light layers, block entities (kept as raw
//! NBT compounds), and a cached copy of the encoded
//! `ClientboundLevelChunkWithLightPacket` body.
//!
//! The height range is per-level, from the level's `DimensionType`
//! (`DimensionType.minY`/`height`): the overworld is y -64..320 (24
//! sections), the_nether/the_end are 0..256 (16 sections) in 26.1.2
//! (`.vanilla/generated/data/minecraft/dimension_type/*.json`). Every
//! chunk stores its own `min_y`/`section_count` (set at creation from
//! the level, never recomputed per call), so bounds checks and index
//! math stay two field reads on the hot path.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Compound;
use rustc_hash::FxHashMap;

use crate::heightmap::{HeightmapKind, Heightmaps, HEIGHTMAP_KINDS};
use crate::light::{SectionLight, SkyLightSources};
use crate::section::Section;
use crate::packet::{PacketParts, PacketSnapshot};

/// Transient block-entity identities: every `BlockEntity` object vanilla installs gets a fresh one
/// (`LevelChunk.setBlockState` removes the old object, `LevelChunk`), and
/// `Container.stillValidBlockEntity` compares that object identity (`Container`).
/// The counter is process-wide because identity is only compared for equality.
static NEXT_BLOCK_ENTITY_ID: AtomicU64 = AtomicU64::new(1);

fn next_block_entity_id() -> u64 {
    NEXT_BLOCK_ENTITY_ID.fetch_add(1, Ordering::Relaxed)
}

/// Overworld height range (dimension `minecraft:overworld`, 26.1.2) —
/// the default every level without an explicit range gets.
pub const MIN_Y: i32 = -64;
pub const WORLD_HEIGHT: usize = 384;
pub const SECTIONS: usize = WORLD_HEIGHT / 16; // 24
pub const MIN_SECTION: i32 = MIN_Y >> 4; // -4
/// `LevelLightEngine.getMinLightSection` = minSection - 1 (-5).
pub const MIN_LIGHT_SECTION: i32 = MIN_SECTION - 1;
/// `getLightSectionCount` = sections + 2 (26).
pub const LIGHT_SECTIONS: usize = SECTIONS + 2;
/// The largest light-section count any 26.1.2 dimension type can
/// produce (the overworld's). Light-section index arithmetic on a
/// chunk of any dimension stays inside `0..LIGHT_SECTIONS`.
pub const MAX_LIGHT_SECTIONS: usize = LIGHT_SECTIONS;

/// Height range of one level: `min_y` inclusive, `min_y + height`
/// exclusive (`Level.getHeight`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeightRange {
    /// `DimensionType.minY` — the level's build floor.
    pub min_y: i32,
    /// `DimensionType.height` — blocks per column (`getHeight`).
    pub height: usize,
}

impl HeightRange {
    /// The overworld's range (`dimension_type/overworld.json`).
    pub const OVERWORLD: HeightRange = HeightRange { min_y: MIN_Y, height: WORLD_HEIGHT };

    /// `DimensionType.minY` for `dimension`, the level's range.
    /// Unknown ids get the overworld shape (custom datapack
    /// dimensions resolve through the runtime registry in W11).
    pub fn for_dimension(id: &str) -> HeightRange {
        match id {
            "minecraft:the_nether" | "minecraft:the_end" => {
                // `dimension_type/the_nether.json` + `the_end.json`:
                // min_y 0, height 256.
                HeightRange { min_y: 0, height: 256 }
            }
            _ => HeightRange::OVERWORLD,
        }
    }

    /// `min_y >> 4` (`SectionPos.blockToSectionCoord`).
    #[inline]
    pub fn min_section(self) -> i32 {
        self.min_y >> 4
    }

    /// Section count (`height / 16`).
    #[inline]
    pub fn section_count(self) -> usize {
        self.height / 16
    }

    /// `LevelLightEngine.getMinLightSection` = minSection - 1.
    #[inline]
    pub fn min_light_section(self) -> i32 {
        self.min_section() - 1
    }

    /// `getLightSectionCount` = sections + 2 (the border rows
    /// `LevelLightEngine` keeps around the content sections).
    #[inline]
    pub fn light_sections(self) -> usize {
        self.section_count() + 2
    }

    /// `min_y + height` (exclusive ceiling).
    #[inline]
    pub fn max_y(self) -> i32 {
        self.min_y + self.height as i32
    }

    /// `LevelHeightAccessor.isInsideBuildHeight`
    /// (`LevelHeightAccessor`): `min_y <= y < max_y`.
    #[inline]
    pub fn contains_y(self, y: i32) -> bool {
        y >= self.min_y && y < self.max_y()
    }
}

/// `BlendingData.Packed` (BlendingData): the section span the chunk generated
/// with (`min_section` inclusive, `max_section` exclusive) and, when the old terrain's surface
/// heights were recorded, the `CELL_COLUMN_COUNT` (16) column heights. `NO_VALUE` (3.4028235E38)
/// marks a column without a height.
#[derive(Clone, Debug, PartialEq)]
pub struct BlendingPacked {
    pub min_section: i32,
    pub max_section: i32,
    pub heights: Option<Vec<f32>>,
    /// Keys inside the stored `blending_data` compound that are not part
    /// of the packed codec (`min_section`/`max_section`/`heights`): a newer
    /// vanilla build or a datapack may add fields there, and a
    /// load-mutate-save round trip must not silently drop them. Written
    /// back after the modeled fields; empty for chunks this build blends.
    pub extra: Compound,
}

/// A level-height chunk column (16×`height`×16).
/// A scheduled block or fluid tick stored with its chunk (`SavedTick`, `SavedTick`): the block or fluid
/// `name`, its position, the `delay` in ticks (vanilla saves it relative to the game time, `t`) and the
/// `priority` (`p`).
#[derive(Clone, Debug, PartialEq)]
pub struct SavedTick {
    pub name: String,
    pub pos: BlockPos,
    pub delay: i32,
    pub priority: i32,
    /// Extension fields belonging to this pending tick, not to its location.
    pub extra: Option<Arc<Compound>>,
}

/// Compact representation of a chunk's `Status` NBT string (`minecraft:full`, etc.).
/// All 12 vanilla statuses are stored inline with zero heap allocation; rare custom
/// status strings fall back to a double-boxed thin pointer so the enum stays 16 bytes
/// (or 8 bytes with niche) instead of a 24-byte heap-allocated `String`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChunkStatusName {
    Empty,
    StructureStarts,
    StructureReferences,
    Biomes,
    Noise,
    Surface,
    Carvers,
    Features,
    InitializeLight,
    Light,
    Spawn,
    Full,
    Custom(Box<Box<str>>),
}

impl ChunkStatusName {
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Empty => "minecraft:empty",
            Self::StructureStarts => "minecraft:structure_starts",
            Self::StructureReferences => "minecraft:structure_references",
            Self::Biomes => "minecraft:biomes",
            Self::Noise => "minecraft:noise",
            Self::Surface => "minecraft:surface",
            Self::Carvers => "minecraft:carvers",
            Self::Features => "minecraft:features",
            Self::InitializeLight => "minecraft:initialize_light",
            Self::Light => "minecraft:light",
            Self::Spawn => "minecraft:spawn",
            Self::Full => "minecraft:full",
            Self::Custom(s) => s,
        }
    }

    pub fn from_name(s: &str) -> Self {
        match s {
            "minecraft:empty" | "empty" => Self::Empty,
            "minecraft:structure_starts" | "structure_starts" => Self::StructureStarts,
            "minecraft:structure_references" | "structure_references" => Self::StructureReferences,
            "minecraft:biomes" | "biomes" => Self::Biomes,
            "minecraft:noise" | "noise" => Self::Noise,
            "minecraft:surface" | "surface" => Self::Surface,
            "minecraft:carvers" | "carvers" => Self::Carvers,
            "minecraft:features" | "features" => Self::Features,
            "minecraft:initialize_light" | "initialize_light" => Self::InitializeLight,
            "minecraft:light" | "light" => Self::Light,
            "minecraft:spawn" | "spawn" => Self::Spawn,
            "minecraft:full" | "full" => Self::Full,
            other => Self::Custom(Box::new(other.into())),
        }
    }
}

impl Default for ChunkStatusName {
    #[inline]
    fn default() -> Self {
        Self::Full
    }
}

impl std::ops::Deref for ChunkStatusName {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for ChunkStatusName {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Display for ChunkStatusName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for ChunkStatusName {
    fn from(s: &str) -> Self {
        Self::from_name(s)
    }
}

impl From<String> for ChunkStatusName {
    fn from(s: String) -> Self {
        match s.as_str() {
            "minecraft:empty" => Self::Empty,
            "minecraft:structure_starts" => Self::StructureStarts,
            "minecraft:structure_references" => Self::StructureReferences,
            "minecraft:biomes" => Self::Biomes,
            "minecraft:noise" => Self::Noise,
            "minecraft:surface" => Self::Surface,
            "minecraft:carvers" => Self::Carvers,
            "minecraft:features" => Self::Features,
            "minecraft:initialize_light" => Self::InitializeLight,
            "minecraft:light" => Self::Light,
            "minecraft:spawn" => Self::Spawn,
            "minecraft:full" => Self::Full,
            _ => Self::Custom(Box::new(s.into_boxed_str())),
        }
    }
}

impl PartialEq<&str> for ChunkStatusName {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<str> for ChunkStatusName {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

/// Copy-on-write block-entity list (`Option<Arc<Vec<(BlockPos, Compound)>>>`):
/// 8 bytes inline on [`Chunk`] (zero heap when empty, 95%+ of chunks) and O(1)
/// zero-clone sharing in [`PacketSnapshot::of`]; mutations copy-on-write via
/// `Arc::make_mut` only when a snapshot is in flight.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BlockEntities(Option<Arc<Vec<(BlockPos, Compound)>>>);

impl BlockEntities {
    #[inline]
    pub const fn new() -> Self {
        Self(None)
    }

    #[inline]
    pub fn as_slice(&self) -> &[(BlockPos, Compound)] {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    pub fn push(&mut self, item: (BlockPos, Compound)) {
        let vec = Arc::make_mut(self.0.get_or_insert_with(|| Arc::new(Vec::new())));
        vec.push(item);
    }

    #[inline]
    pub fn retain<F: FnMut(&(BlockPos, Compound)) -> bool>(&mut self, f: F) {
        if let Some(arc) = self.0.as_mut() {
            let vec = Arc::make_mut(arc);
            vec.retain(f);
            if vec.is_empty() {
                self.0 = None;
            }
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0 = None;
    }

    #[inline]
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, (BlockPos, Compound)> {
        match self.0.as_mut() {
            Some(arc) => Arc::make_mut(arc).iter_mut(),
            None => [].iter_mut(),
        }
    }

    #[inline]
    pub fn to_vec(&self) -> Vec<(BlockPos, Compound)> {
        self.as_slice().to_vec()
    }
}

impl FromIterator<(BlockPos, Compound)> for BlockEntities {
    fn from_iter<T: IntoIterator<Item = (BlockPos, Compound)>>(iter: T) -> Self {
        let vec: Vec<_> = iter.into_iter().collect();
        vec.into()
    }
}

impl IntoIterator for BlockEntities {
    type Item = (BlockPos, Compound);
    type IntoIter = std::vec::IntoIter<(BlockPos, Compound)>;

    fn into_iter(self) -> Self::IntoIter {
        match self.0 {
            Some(arc) => Arc::unwrap_or_clone(arc).into_iter(),
            None => Vec::new().into_iter(),
        }
    }
}

impl From<Vec<(BlockPos, Compound)>> for BlockEntities {
    #[inline]
    fn from(v: Vec<(BlockPos, Compound)>) -> Self {
        if v.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::new(v)))
        }
    }
}

impl std::ops::Deref for BlockEntities {
    type Target = [(BlockPos, Compound)];
    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<'a> IntoIterator for &'a BlockEntities {
    type Item = &'a (BlockPos, Compound);
    type IntoIter = std::slice::Iter<'a, (BlockPos, Compound)>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl PartialEq<Vec<(BlockPos, Compound)>> for BlockEntities {
    #[inline]
    fn eq(&self, other: &Vec<(BlockPos, Compound)>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

/// Rare/cold per-chunk metadata boxed behind `Option<Box<ChunkCold>>` so the
/// common steady-state chunk (no pending ticks, no blending, no post-processing,
/// no block-entity id map) pays 8 bytes inline and 0 heap bytes.
#[derive(Clone, Debug, Default)]
pub struct ChunkCold {
    pub block_entity_ids: Option<FxHashMap<BlockPos, u64>>,
    pub post_processing: Option<Box<[Vec<u16>]>>,
    /// Unknown keys of a stored section compound, keyed by section Y
    /// (the `Y` byte). The keys `block_states`/`biomes` appear here only
    /// as a sub-compound of the *container's* unknown keys (everything in
    /// the stored `block_states`/`biomes` compound besides `palette`/
    /// `data`); they are merged back into the modeled containers on save,
    /// never emitted as a replacement container. Allocated only when a
    /// stored section carries such keys — the common chunk pays nothing.
    pub section_extra: Option<FxHashMap<i32, Compound>>,
    /// Stored light layers of section rows that own no content section
    /// (the border rows just outside the content range, plus any row
    /// outside the light range), keyed by section Y. Recorded at decode
    /// time for every stored light-only row; on save a row's recorded
    /// layer is written only when the live slot holds no layer
    /// (`Absent`/`Empty` — e.g. dropped by light-engine bookkeeping), so
    /// genuine relighting always wins and an untouched stored row is
    /// never lost. Content rows never record here: their live slot is
    /// authoritative.
    pub orphan_light: Option<FxHashMap<i32, SectionLight>>,
}

#[derive(Clone)]
pub struct Chunk {
    pub pos: ChunkPos,
    /// A stand-in for a chunk whose read failed, with no generator to replace it: never written, so the damaged entry stays on
    /// disk (vanilla `ChunkMap.handleChunkLoadFailure` marks the position replaceable, `ChunkMap`, and `ChunkMap.save`
    /// skips a replaceable proto-chunk).
    pub replaceable: bool,
    /// This level's height range (from its `DimensionType`) — read
    /// by every bounds check; two field reads, no per-call lookup.
    pub range: HeightRange,
    /// Sections for section Y `min_section..min_section+section_count`;
    /// `None` = all air. Always `range.section_count()` entries.
    ///
    /// Stored behind `Arc<Section>` for copy-on-write sharing: region/arena
    /// snapshots and off-thread packet encode snapshots clone pointers in O(1)
    /// without duplicating section palettes or block arrays; mutations call
    /// `Arc::make_mut` only on touched sections.
    pub sections: Vec<Option<Arc<Section>>>,
    /// Bitmask of content section indices (`< 32`) whose `Section::is_randomly_ticking()`
    /// is true. Lets random-tick loops skip inert sections via `trailing_zeros()` without
    /// chasing `Option<Arc<Section>>` pointers.
    pub random_tick_section_mask: u32,
    /// `FINAL_HEIGHTMAPS` in `HEIGHTMAP_KINDS` order
    /// [WorldSurface, OceanFloor, MotionBlocking, MotionBlockingNoLeaves],
    /// packed in a single heap allocation (8 B inline on `Chunk`).
    pub heightmaps: Heightmaps,
    /// Stored block entities — raw `block_entities` NBT compounds (each
    /// carries `id`/`x`/`y`/`z`, possibly `keepPacked`), CoW-shared via `Arc`.
    pub block_entities: BlockEntities,
    /// Boxed cold metadata (`block_entity_ids`, `post_processing`).
    cold: Option<Box<ChunkCold>>,
    /// Light layers for every light section
    /// (`min_light_section..min_light_section+light_sections`,
    /// index = `sec_y - min_light_section`): border rows live here
    /// too, so light exists for absent content sections (vanilla
    /// stores layers independently of `LevelChunkSection`s).
    pub light: Box<[SectionLight]>,
    /// `ChunkSkyLightSources` — per-column lowest sky-source Y, seeds the
    /// sky engine (`fillFrom` lazily on first edit/unlit pass).
    pub sky_sources: SkyLightSources,
    /// `Status` string, e.g. `minecraft:full`.
    pub status: ChunkStatusName,
    /// `isLightOn` — whether stored light arrays may be trusted.
    pub light_correct: bool,
    /// `LastUpdate` world time (informational).
    pub last_update: i64,
    /// `InhabitedTime`.
    pub inhabited_time: i64,
    /// Unhandled top-level NBT keys preserved verbatim on save
    /// (`structures`, …). Empty compounds occupy 8 B inline and 0 heap.
    pub extra: Compound,
    /// The block ticks pending in this chunk (`block_ticks`): scheduled during generation (a leaf's
    /// `ticks.scheduleTick(pos, this, 1)`, `ProtoChunkTicks`) or saved from the level's queue. They enter the
    /// level's scheduler when the chunk is installed.
    pub block_ticks: Vec<SavedTick>,
    /// The fluid ticks pending in this chunk (`fluid_ticks`), as `block_ticks`.
    pub fluid_ticks: Vec<SavedTick>,
    /// `ChunkAccess.blendingData` (`BlendingData.Packed`, BlendingData): present on a
    /// chunk that generated against older terrain. Such a chunk is "old" (`isOldNoiseGeneration`),
    /// and a newly generated neighbour blends with it (`Blender.of`). `None` for new chunks.
    pub blending: Option<BlendingPacked>,
    /// Set on any mutation (`markUnsaved`).
    dirty: bool,

    /// Cache generation — bumped on every `invalidate_cache`. Frame jobs
    /// carry the generation they snapshotted; a result is installed only
    /// when it still matches (a stale prebuilt frame is never sent).
    cache_generation: u64,
}

impl Chunk {
    /// New chunk at the level's height range (`ChunkAccess` constructor:
    /// the section/light arrays sized by the dimension type).
    pub fn new(pos: ChunkPos, range: HeightRange) -> Self {
        Self {
            pos,
            replaceable: false,
            range,
            sections: (0..range.section_count()).map(|_| None).collect(),
            random_tick_section_mask: 0,
            // `Heightmap(chunk, type)` sizes and offsets by the level range
            // (`Heightmap`) — an overworld-shaped map would read
            // every End/Nether height 64 blocks low.
            heightmaps: Heightmaps::new(range),
            block_entities: BlockEntities::new(),
            cold: None,
            light: (0..range.light_sections())
                .map(|_| SectionLight::default())
                .collect::<Box<[SectionLight]>>(),
            sky_sources: SkyLightSources::new(range),
            status: ChunkStatusName::Full,
            light_correct: false,
            last_update: 0,
            inhabited_time: 0,
            extra: Compound::new(),
            block_ticks: Vec::new(),
            fluid_ticks: Vec::new(),
            blending: None,
            dirty: false,
            cache_generation: 0,
        }
    }

    /// Populate [`Self::sky_sources`] lazily from chunk blocks if not yet built.
    #[inline]
    pub fn ensure_sky_sources(&mut self) {
        if !self.sky_sources.is_populated() {
            let sources = SkyLightSources::fill_from_new(self);
            self.sky_sources = sources;
        }
    }

    /// Lightweight shallow clone for parallel offline relighting: shares `Arc<Section>`
    /// pointers and copies `sky_sources`, leaving `light` fresh and skipping ticks,
    /// heightmaps, block entities, NBT extra, and cold metadata that the light engine
    /// never reads.
    pub fn light_shell_clone(&self) -> Self {
        Self {
            pos: self.pos,
            replaceable: false,
            range: self.range,
            sections: self.sections.clone(),
            random_tick_section_mask: 0,
            heightmaps: Heightmaps::new(self.range),
            block_entities: BlockEntities::new(),
            cold: None,
            light: (0..self.range.light_sections())
                .map(|_| SectionLight::default())
                .collect::<Box<[SectionLight]>>(),
            sky_sources: self.sky_sources.clone(),
            status: ChunkStatusName::Full,
            light_correct: false,
            last_update: 0,
            inhabited_time: 0,
            extra: Compound::new(),
            block_ticks: Vec::new(),
            fluid_ticks: Vec::new(),
            blending: None,
            dirty: false,
            cache_generation: 0,
        }
    }

    fn prune_cold_if_empty(&mut self) {
        if let Some(c) = self.cold.as_deref()
            && c.block_entity_ids.as_ref().is_none_or(FxHashMap::is_empty)
            && c.post_processing
                .as_deref()
                .is_none_or(|slots| slots.iter().all(Vec::is_empty))
            && c.section_extra.as_ref().is_none_or(FxHashMap::is_empty)
            && c.orphan_light.as_ref().is_none_or(FxHashMap::is_empty)
        {
            self.cold = None;
        }
    }

    /// Unknown keys stored with section `sec_y` (see `ChunkCold::section_extra`),
    /// if any. The `block_states`/`biomes` entries, when present, hold the
    /// container compounds' unknown keys.
    pub fn section_extra(&self, sec_y: i32) -> Option<&Compound> {
        self.cold
            .as_deref()
            .and_then(|c| c.section_extra.as_ref())
            .and_then(|m| m.get(&sec_y))
    }

    /// Record unknown keys for section `sec_y` (an empty compound records
    /// nothing). Replaces any previously recorded set for the section.
    pub fn set_section_extra(&mut self, sec_y: i32, extra: Compound) {
        if extra.is_empty() {
            return;
        }
        let cold = self.cold.get_or_insert_with(Default::default);
        cold.section_extra
            .get_or_insert_with(FxHashMap::default)
            .insert(sec_y, extra);
    }

    /// Whether section `sec_y` carries preserved unknown keys (so its
    /// stored row must be written even when it owns no content or light).
    pub fn has_section_extra(&self, sec_y: i32) -> bool {
        self.section_extra(sec_y).is_some()
    }

    /// Every section's preserved unknown keys, keyed by section Y — the
    /// cold-chunk tier's freeze/thaw walks this to round-trip them.
    pub fn section_extras(&self) -> Option<&FxHashMap<i32, Compound>> {
        self.cold.as_deref().and_then(|c| c.section_extra.as_ref())
    }

    /// Stored light layers of the light-only row at section Y `sec_y`
    /// (see `ChunkCold::orphan_light`), if a stored row carried any.
    pub fn orphan_light(&self, sec_y: i32) -> Option<&SectionLight> {
        self.cold
            .as_deref()
            .and_then(|c| c.orphan_light.as_ref())
            .and_then(|m| m.get(&sec_y))
    }

    /// Record the stored light layers of a light-only row at section Y
    /// `sec_y`. A pair with no existing layer records nothing; a repeat
    /// row replaces the previous record (last row wins, like the DOM).
    pub fn set_orphan_light(&mut self, sec_y: i32, light: SectionLight) {
        if !light.sky.exists() && !light.block.exists() {
            return;
        }
        let cold = self.cold.get_or_insert_with(Default::default);
        cold.orphan_light
            .get_or_insert_with(FxHashMap::default)
            .insert(sec_y, light);
    }

    /// Every light-only row's preserved stored light, keyed by section
    /// Y — the cold-chunk tier's freeze/thaw walks this to round-trip
    /// them, and the NBT writer emits rows outside the light range
    /// from it.
    pub fn orphan_lights(&self) -> Option<&FxHashMap<i32, SectionLight>> {
        self.cold.as_deref().and_then(|c| c.orphan_light.as_ref())
    }

    /// Cache generation (see `cache_generation` field docs).
    #[inline]
    pub fn cache_generation(&self) -> u64 {
        self.cache_generation
    }

    /// Assign a world-unique instance base generation on chunk install/reload
    /// so stale in-flight frame jobs from a previous residency cannot alias
    /// this chunk's cache generation.
    #[inline]
    pub fn set_cache_generation(&mut self, generation: u64) {
        self.cache_generation = generation;
    }

    #[inline]
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// `markUnsaved` / cleared after a successful save.
    #[inline]
    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
    }

    /// Release transient per-chunk heap memory (palette reverse hash maps on
    /// uniquely-owned sections, uniform 2 KiB light layers, and empty
    /// post-processing tables) without cloning CoW-shared snapshot sections or
    /// changing observable block, light, packet, or save data.
    pub fn compact(&mut self) {
        for section in self.sections.iter_mut().flatten() {
            if let Some(unique) = Arc::get_mut(section) {
                unique.compact();
            }
        }
        for light in self.light.iter_mut() {
            light.sky.compact_uniform();
            light.block.compact_uniform();
        }
        if !self.has_post_processing() {
            if let Some(c) = self.cold.as_deref_mut() {
                c.post_processing = None;
            }
            self.prune_cold_if_empty();
        }
    }

    /// `ProtoChunk.markPosForPostProcessing` (ProtoChunk):
    /// record `pos` in its section's list when it is inside the build height.
    /// A finished `LevelChunk` refuses marks (`ChunkAccess`);
    /// the port only records them while converting a proto chunk.
    pub fn mark_post_processing(&mut self, pos: BlockPos) {
        if !self.range.contains_y(pos.y) {
            return;
        }
        let index = ((pos.y >> 4) - self.range.min_section()) as usize;
        let packed = ((pos.x & 15) | ((pos.y & 15) << 4) | ((pos.z & 15) << 8)) as u16;
        self.push_post_processing(index, packed);
        self.dirty = true;
    }

    /// Append a packed offset to section `section` (allocating the per-section
    /// table lazily on first mark). No-op when `section` is out of range.
    pub fn push_post_processing(&mut self, section: usize, packed: u16) {
        let count = self.range.section_count();
        if section >= count {
            return;
        }
        let cold = self.cold.get_or_insert_with(Default::default);
        let slots = cold
            .post_processing
            .get_or_insert_with(|| vec![Vec::new(); count].into_boxed_slice());
        slots[section].push(packed);
    }

    /// Slice of packed marks for `section` (empty when no marks are allocated).
    #[inline]
    pub fn post_processing_section(&self, section: usize) -> &[u16] {
        self.cold
            .as_deref()
            .and_then(|c| c.post_processing.as_deref())
            .and_then(|s| s.get(section))
            .map_or(&[], Vec::as_slice)
    }

    /// Whether any section still holds marks (`postProcessGeneration` has
    /// work to do).
    pub fn has_post_processing(&self) -> bool {
        self.cold
            .as_deref()
            .and_then(|c| c.post_processing.as_deref())
            .is_some_and(|slots| slots.iter().any(|s| !s.is_empty()))
    }

    /// Take one section's marks in insertion order, leaving the list empty
    /// (`postProcessingSection.clear()`, LevelChunk). Releases the
    /// backing allocation once every section is empty.
    pub fn take_post_processing(&mut self, section: usize) -> Vec<u16> {
        let Some(slots) = self
            .cold
            .as_deref_mut()
            .and_then(|c| c.post_processing.as_deref_mut())
        else {
            return Vec::new();
        };
        let out = slots.get_mut(section).map(std::mem::take).unwrap_or_default();
        if !slots.iter().any(|s| !s.is_empty()) {
            if let Some(c) = self.cold.as_deref_mut() {
                c.post_processing = None;
            }
            self.prune_cold_if_empty();
        }
        out
    }

    /// `StructureStart.getReferences` (`StructureStart`) for the start of `structure`
    /// stored in this chunk (`structures.starts.<id>.references`): how many maps were handed that
    /// start. 0 when no start record or reference is stored.
    pub fn structure_references(&self, structure: &str) -> i32 {
        self.extra
            .get_compound("structures")
            .and_then(|s| s.get_compound("starts"))
            .and_then(|starts| starts.get_compound(structure))
            .and_then(|start| start.get_int("references"))
            .unwrap_or(0)
    }

    /// `StructureManager.addReference` → `StructureStart.addReference` (`StructureStart`)
    /// for the start of `structure` in this chunk: its record gains one reference and the chunk is
    /// marked unsaved. The record is `{id, ChunkX, ChunkZ, references}`; the pieces are not stored
    /// (the generator rebuilds them from the seed), so only what a reference needs is written.
    /// Every other key of `structures` (`References`, other starts) is kept as it was.
    pub fn add_structure_reference(&mut self, structure: &str) {
        let (x, z) = (self.pos.x, self.pos.z);
        let structures = compound_entry(&mut self.extra, "structures");
        let starts = compound_entry(structures, "starts");
        let start = compound_entry(starts, structure);
        if start.get_str("id").is_none() {
            start.put_str("id", structure);
            start.put_int("ChunkX", x);
            start.put_int("ChunkZ", z);
        }
        let references = start.get_int("references").unwrap_or(0);
        start.put_int("references", references.saturating_add(1));
        self.dirty = true;
    }

    /// Invalidate derived state (cached packet body + dirty flag).
    #[inline]
    pub fn invalidate_cache(&mut self) {
        self.dirty = true;
        self.cache_generation = self.cache_generation.wrapping_add(1);
    }

    /// Section index for a world Y (`getSectionIndex`), or `None` out of
    /// range (below `min_y` or at/above `min_y + height`).
    #[inline]
    pub fn section_index(&self, y: i32) -> Option<usize> {
        let r = self.range;
        if y < r.min_y {
            return None;
        }
        let s = (y - r.min_y) >> 4;
        (s < r.section_count() as i32).then_some(s as usize)
    }

    /// Section Y for a *light* section index (0 = `min_light_section`).
    #[inline]
    pub fn light_section_y(&self, light_idx: usize) -> i32 {
        self.range.min_light_section() + light_idx as i32
    }

    /// Light-section index for a section Y (`sec_y - min_light_section`).
    #[inline]
    pub fn light_index(&self, sec_y: i32) -> Option<usize> {
        let idx = sec_y - self.range.min_light_section();
        (0..self.range.light_sections() as i32)
            .contains(&idx)
            .then_some(idx as usize)
    }

    /// `LevelHeightAccessor.isInsideBuildHeight` (`LevelHeightAccessor`).
    #[inline]
    pub fn contains_y(&self, y: i32) -> bool {
        let r = self.range;
        y >= r.min_y && y < r.max_y()
    }

    /// Recompute [`Self::random_tick_section_mask`] from `self.sections`.
    #[inline]
    pub fn sync_random_tick_mask(&mut self) {
        let mut mask = 0u32;
        for (i, sec_opt) in self.sections.iter().enumerate().take(32) {
            if sec_opt.as_deref().is_some_and(Section::is_randomly_ticking) {
                mask |= 1u32 << i;
            }
        }
        self.random_tick_section_mask = mask;
    }

    /// Install section `idx` and keep [`Self::random_tick_section_mask`] in sync.
    #[inline]
    pub fn set_section(&mut self, idx: usize, section: Option<Arc<Section>>) {
        let ticking = section.as_deref().is_some_and(Section::is_randomly_ticking);
        self.sections[idx] = section;
        if idx < 32 {
            if ticking {
                self.random_tick_section_mask |= 1u32 << idx;
            } else {
                self.random_tick_section_mask &= !(1u32 << idx);
            }
        }
    }

    /// Read-only access to section `idx`.
    #[inline]
    pub fn section(&self, idx: usize) -> Option<&Section> {
        self.sections.get(idx).and_then(|s| s.as_deref())
    }

    /// Mutable access to section `idx`, cloning via copy-on-write (`Arc::make_mut`)
    /// only when the section is shared with a snapshot or packet encode job.
    #[inline]
    pub fn section_mut(&mut self, idx: usize) -> Option<&mut Section> {
        self.sections.get_mut(idx)?.as_mut().map(Arc::make_mut)
    }

    /// Ensure section `idx` exists and return a mutable copy-on-write reference.
    #[inline]
    pub fn ensure_section_mut(&mut self, idx: usize) -> &mut Section {
        let slot = self.sections[idx].get_or_insert_with(|| Arc::new(Section::empty()));
        Arc::make_mut(slot)
    }

    /// Read a block directly from `sections` and `range` — lets callers
    /// split-borrow `&mut self.heightmaps` and `&self.sections` without
    /// `std::mem::take(&mut self.heightmaps)` (which allocates a throwaway
    /// 1,280 B `Box<[Heightmap; 4]>`).
    #[inline]
    pub fn get_block_in_sections(
        sections: &[Option<Arc<Section>>],
        range: HeightRange,
        pos: BlockPos,
    ) -> BlockState {
        let idx = (pos.y >> 4) - range.min_section();
        if idx < 0 || (idx as usize) >= sections.len() {
            return BlockState::AIR;
        }
        sections[idx as usize]
            .as_deref()
            .map(|s| s.get_block(pos.x as usize & 15, pos.y as usize & 15, pos.z as usize & 15))
            .unwrap_or(BlockState::AIR)
    }

    /// `getBlockState` — AIR for absent sections / out of range.
    #[inline]
    pub fn get_block(&self, pos: BlockPos) -> BlockState {
        Self::get_block_in_sections(&self.sections, self.range, pos)
    }

    /// Write a block and update its stored block entity without live hooks.
    /// Used by bulk writes; the live level uses the phases of
    /// `LevelChunk` separately.
    pub fn set_block(&mut self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        let old = self.write_block_state(pos, state)?;
        if old.physics().has_block_entity && old.block() != state.block() && !keeps_block_entity(old, state) {
            self.remove_block_entity(pos);
        }
        if state.physics().has_block_entity {
            self.ensure_block_entity(pos, state);
        }
        Some(old)
    }

    /// Write the section, heightmaps and cache state without touching the
    /// block entity (`LevelChunk`).
    /// `None` means no change or out of build height.
    pub fn write_block_state(&mut self, pos: BlockPos, state: BlockState) -> Option<BlockState> {
        let idx = self.section_index(pos.y)?;
        let (lx, ly, lz) = (pos.x as usize & 15, pos.y as usize & 15, pos.z as usize & 15);
        // Check no-op writes BEFORE `Arc::make_mut` so writing an identical state
        // onto a copy-on-write shared section allocates nothing.
        match self.sections[idx].as_deref() {
            None => {
                if state.is_air() {
                    return None;
                }
            }
            Some(sec) => {
                if sec.has_only_air() && state.is_air() {
                    return None;
                }
                if sec.get_block(lx, ly, lz) == state {
                    return None;
                }
            }
        }
        let (old, now_ticking) = {
            let section = self.ensure_section_mut(idx);
            let old = section.set_block(lx, ly, lz, state);
            (old, section.is_randomly_ticking())
        };
        if old == state {
            return None;
        }
        if idx < 32 {
            if now_ticking {
                self.random_tick_section_mask |= 1u32 << idx;
            } else {
                self.random_tick_section_mask &= !(1u32 << idx);
            }
        }
        // Heightmap updates (LevelChunk) — split-borrow `heightmaps` and `sections`
        // directly so every block write avoids allocating a throwaway 1.25 KiB `Heightmaps` box.
        let range = self.range;
        let sections = &self.sections;
        for (m, &kind) in self.heightmaps.iter_mut().zip(HEIGHTMAP_KINDS.iter()) {
            m.update(lx, pos.y, lz, state, kind, |x, y, z| {
                Self::get_block_in_sections(sections, range, BlockPos { x, y, z })
            });
        }
        self.invalidate_cache();
        Some(old)
    }

    /// Create the stored compound for a newly placed block entity
    /// (`LevelChunk`).
    pub fn ensure_block_entity(&mut self, pos: BlockPos, state: BlockState) -> bool {
        let Some(kind) = state.block().block_entity_type() else { return false };
        if self.block_entities.iter().any(|(p, _)| *p == pos) {
            self.cold
                .get_or_insert_with(Default::default)
                .block_entity_ids
                .get_or_insert_with(Default::default)
                .entry(pos)
                .or_insert_with(next_block_entity_id);
            return false;
        }
        let mut tag = Compound::new();
        tag.put_str("id", kind);
        tag.put_int("x", pos.x);
        tag.put_int("y", pos.y);
        tag.put_int("z", pos.z);
        // `CrafterBlockEntity`:
        // the block entity's triggered data slot mirrors the placed state.
        if kind == "minecraft:crafter" {
            tag.put_int("triggered", i32::from(state.property("triggered") == Some("true")));
        } else if kind == "minecraft:comparator" {
            // A new unpowered comparator exposes zero even before its first update.
            tag.put_int("OutputSignal", 0);
        }
        self.block_entities.push((pos, tag));
        self.cold
            .get_or_insert_with(Default::default)
            .block_entity_ids
            .get_or_insert_with(Default::default)
            .insert(pos, next_block_entity_id());
        self.invalidate_cache();
        true
    }

    /// Transient identity of the block entity at `pos` — the port's `BlockEntity` object identity
    /// (`Container.stillValidBlockEntity`, `Container`). `None` when no block entity is
    /// stored there.
    pub fn block_entity_id(&self, pos: BlockPos) -> Option<u64> {
        self.cold
            .as_deref()?
            .block_entity_ids
            .as_ref()?
            .get(&pos)
            .copied()
    }

    /// Give a restored/loaded block entity that predates [`Self::block_entity_ids`] (a chunk read
    /// from disk or built directly by a test) its object identity.
    pub fn assign_block_entity_id(&mut self, pos: BlockPos) {
        if self.block_entities.iter().any(|(p, _)| *p == pos) {
            self.cold
                .get_or_insert_with(Default::default)
                .block_entity_ids
                .get_or_insert_with(Default::default)
                .entry(pos)
                .or_insert_with(next_block_entity_id);
        }
    }

    /// `Level.setBlockEntity` — replace or insert the BE compound at `pos`
    /// and dirty the packet body (`ClientboundLevelChunkWithLightPacket`
    /// re-reads it).
    pub fn set_block_entity(&mut self, pos: BlockPos, tag: Compound) {
        if let Some(e) = self.block_entities.iter_mut().find(|(p, _)| *p == pos) {
            // An identical compound changes nothing on disk or on the wire: keep the chunk clean (no autosave write) and its cached packet valid, so a
            // persist sweep over unchanged block entities costs no saves.
            if e.1 == tag {
                return;
            }
            e.1 = tag;
            self.cold
                .get_or_insert_with(Default::default)
                .block_entity_ids
                .get_or_insert_with(Default::default)
                .entry(pos)
                .or_insert_with(next_block_entity_id);
        } else {
            self.block_entities.push((pos, tag));
            self.cold
                .get_or_insert_with(Default::default)
                .block_entity_ids
                .get_or_insert_with(Default::default)
                .insert(pos, next_block_entity_id());
        }
        self.invalidate_cache();
    }

    /// `Level.removeBlockEntity`: drop the stored BE compound at `pos`, if any.
    pub fn remove_block_entity(&mut self, pos: BlockPos) {
        let before = self.block_entities.len();
        self.block_entities.retain(|(p, _)| *p != pos);
        if let Some(c) = self.cold.as_deref_mut()
            && let Some(ids) = c.block_entity_ids.as_mut()
        {
            ids.remove(&pos);
            if ids.is_empty() {
                c.block_entity_ids = None;
            }
        }
        self.prune_cold_if_empty();
        if self.block_entities.len() != before {
            self.invalidate_cache();
        }
    }

    /// Positions of every stored block-entity compound in this chunk.
    pub fn block_entity_positions(&self) -> Vec<BlockPos> {
        self.block_entities.iter().map(|(p, _)| *p).collect()
    }

    /// `Level.getBlockEntity` — read the stored BE compound, if any.
    pub fn block_entity(&self, pos: BlockPos) -> Option<&Compound> {
        self.block_entities
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, c)| c)
    }

    /// `primeHeightmaps` (Heightmap) for all tracked kinds — used
    /// when a chunk has no usable stored heightmap data.
    pub fn prime_heightmaps(&mut self) {
        let range = self.range;
        let sections = &self.sections;
        for (m, &kind) in self.heightmaps.iter_mut().zip(HEIGHTMAP_KINDS.iter()) {
            m.prime(kind, |x, y, z| {
                Self::get_block_in_sections(sections, range, BlockPos { x, y, z })
            });
        }
    }

    /// Pack 256 world-Y heights directly into `kind`'s inline heightmap storage
    /// without allocating intermediate `BitStorage` or `Vec<i64>` buffers.
    pub fn set_heightmap_values(&mut self, kind: HeightmapKind, values: &[i32; 256]) {
        let i = HEIGHTMAP_KINDS.iter().position(|&k| k == kind).unwrap();
        self.heightmaps[i].set_from_world_heights(values);
    }

    /// `setHeightmap` from stored data (Heightmap.setRawData); a length
    /// mismatch primes instead, like vanilla.
    pub fn set_heightmap_raw(&mut self, kind: HeightmapKind, data: &[i64]) {
        let i = HEIGHTMAP_KINDS.iter().position(|&k| k == kind).unwrap();
        if !self.heightmaps[i].set_raw(data) {
            tracing::warn!(
                "chunk ({}, {}): ignoring {} heightmap of {} longs; priming",
                self.pos.x,
                self.pos.z,
                kind.nbt_key(),
                data.len()
            );
            let range = self.range;
            let sections = &self.sections;
            self.heightmaps[i].prime(kind, |x, y, z| {
                Self::get_block_in_sections(sections, range, BlockPos { x, y, z })
            });
        }
    }

    /// Light storage for a *light* section index
    /// `0..range.light_sections()` (0 = section Y
    /// `min_light_section`). Border rows live in the same array,
    /// so light exists for absent content sections too.
    #[inline]
    pub fn light_for(&self, light_idx: usize) -> &SectionLight {
        &self.light[light_idx]
    }

    /// Mutable light accessor for a *light* section index.
    #[inline]
    pub fn light_for_mut(&mut self, light_idx: usize) -> &mut SectionLight {
        &mut self.light[light_idx]
    }

    /// WORLD_SURFACE first-available height for column (x, z).
    #[inline]
    pub fn surface_first_available(&self, x: usize, z: usize) -> i32 {
        self.heightmaps[0].first_available(x, z)
    }

    /// `ChunkAccess.getHeight(Heightmap.Types.MOTION_BLOCKING, x, z)` — the
    /// height `PortalForcer.createPortal` scans down from
    /// (`PortalForcer`). Index 2 = `HEIGHTMAP_KINDS` order
    /// (`WORLD_SURFACE`, `OCEAN_FLOOR`, `MOTION_BLOCKING`,
    /// `MOTION_BLOCKING_NO_LEAVES` — chunk.rs:14-15).
    #[inline]
    pub fn motion_blocking_first_available(&self, x: usize, z: usize) -> i32 {
        self.heightmaps[2].first_available(x, z)
    }

    /// `ChunkAccess.getHeight(Heightmap.Types.MOTION_BLOCKING_NO_LEAVES, x, z)`
    /// — index 3 in `HEIGHTMAP_KINDS` order (`chunk.rs:14-15`). This is the
    /// heightmap `Entity.changeDimension` uses to find the exit floor
    /// (`ServerLevel.makeObsidianPlatform` places the platform at
    /// `getHeight(MOTION_BLOCKING_NO_LEAVES, x, z)`), and it differs from
    /// WORLD_SURFACE on a leaves column.
    #[inline]
    pub fn motion_blocking_no_leaves_first_available(&self, x: usize, z: usize) -> i32 {
        self.heightmaps[3].first_available(x, z)
    }

    /// The cached `ClientboundLevelChunkWithLightPacket` body — encodes on
    /// first call, invalidated by `set_block`/`invalidate_cache`.
    pub fn packet_body(&mut self) -> bytes::Bytes {
        let mut buf = Vec::with_capacity(crate::packet::estimated_body_size(self.packet_parts()));
        crate::packet::encode_chunk_packet_body(self, &mut buf);
        bytes::Bytes::from(buf)
    }

    /// The fields the body encoder reads, borrowed (`packet::encode_packet_body`).
    pub fn packet_parts(&self) -> PacketParts<'_> {
        PacketParts {
            heightmaps: &self.heightmaps,
            sections: &self.sections,
            block_entities: &self.block_entities,
            light: &self.light,
            min_y: self.range.min_y,
        }
    }

    /// Copy of the body encoder's fields, for a frame job that encodes off the tick thread
    /// (`IoReq::Frame`): it replaces a deep `Chunk` clone.
    pub fn packet_snapshot(&self) -> PacketSnapshot {
        PacketSnapshot::of(self)
    }

    /// Fully framed chunk packet (`VarInt len | VarInt dataLen | payload`),
    /// cached per threshold alongside the body: steady-state chunk sends
    /// share one zlib pass across all viewers of the chunk. Cache key is
    /// the threshold option; the server runs one play threshold, so this
    /// hits after the first viewer. `x`/`z` ride inside the payload (the
    /// body cache covers everything after them — see the protocol packet
    /// docs), so callers queue the returned bytes verbatim.
    pub fn framed_packet(&mut self, threshold: Option<usize>) -> bytes::Bytes {
        // The body and its zlib frame come from one encode, with reused buffers
        // (`packet::frame_chunk_packet`); the bytes are those of body-then-frame.
        crate::packet::frame_chunk_packet(self.pos, self.packet_parts(), threshold)
    }
}

/// The compound under `key` in `parent`, created empty when absent or not a compound.
fn compound_entry<'a>(parent: &'a mut Compound, key: &str) -> &'a mut Compound {
    if parent.get_compound(key).is_none() {
        parent.insert(key.to_string(), mc_nbt::Tag::Compound(Compound::new()));
    }
    parent.get_compound_mut(key).expect("compound was just inserted")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nbt_conv::{chunk_from_nbt, chunk_to_nbt};
    use mc_nbt::Tag;

    #[test]
    fn memory_floor_invariants_m1_m4_m5_dm3() {
        use crate::light::{LightData, LAYER_BYTES};
        // M1: LightData::DataZero stays <= 16 B, non-empty, non-homogeneous, wire-identical to Data([0; 2048]).
        assert!(std::mem::size_of::<LightData>() <= 16);
        let mut z = LightData::from_bytes(Box::new([0u8; LAYER_BYTES]));
        z.compact_uniform();
        assert!(matches!(z, LightData::DataZero));
        assert!(z.exists());
        assert!(!z.is_empty());
        assert!(!z.is_homogeneous());
        assert_eq!(z.get(3, 5, 7), 0);
        let mut wb = Vec::new();
        z.write_bytes(&mut wb);
        assert_eq!(wb.len(), LAYER_BYTES);
        assert!(wb.iter().all(|&b| b == 0));

        // M5: Uniform section interning shares the exact same Arc allocation.
        let s1 = Section::intern_uniform(0, 1);
        let s2 = Section::intern_uniform(0, 1);
        assert!(Arc::ptr_eq(&s1, &s2));

        // DM3: Chunk inline size stays compact (<= 320 B vs ~560 B baseline) and
        // SkyLightSources stays unpopulated on fresh/lit chunks.
        assert!(
            std::mem::size_of::<Chunk>() <= 320,
            "Chunk inline size regressed to {} bytes",
            std::mem::size_of::<Chunk>()
        );
        let c = Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD);
        assert!(!c.sky_sources.is_populated());

        // M4: Round-tripping a clean chunk strips final Heightmaps and empty structures from `extra`,
        // while preserving rare `_WG` heightmaps and non-empty structures verbatim.
        let mut c2 = Chunk::new(ChunkPos::new(1, 2), HeightRange::OVERWORLD);
        c2.light_correct = true;
        let nbt = chunk_to_nbt(&c2);
        let loaded = chunk_from_nbt(&nbt, HeightRange::OVERWORLD).unwrap().unwrap();
        assert!(loaded.extra.is_empty(), "clean chunk extra should be empty, got {:?}", loaded.extra);
        assert!(!loaded.sky_sources.is_populated(), "isLightOn=true load should defer sky_sources");
    }

    /// A stored reference survives `chunk_to_nbt` → `chunk_from_nbt` (the region file round
    /// trip), counts up per reference, and leaves the other starts and `References` alone.
    #[test]
    fn structure_references_round_trip_through_chunk_nbt() {
        let range = HeightRange::OVERWORLD;
        let pos = ChunkPos::new(-53, 82);
        let mut chunk = Chunk::new(pos, range);
        assert_eq!(chunk.structure_references("minecraft:village_plains"), 0);
        chunk.add_structure_reference("minecraft:village_plains");
        chunk.add_structure_reference("minecraft:village_plains");
        chunk.add_structure_reference("minecraft:swamp_hut");
        assert_eq!(chunk.structure_references("minecraft:village_plains"), 2);
        assert!(chunk.is_dirty());

        let tag = chunk_to_nbt(&chunk);
        let back = chunk_from_nbt(&tag, range).expect("decodes").expect("a chunk");
        assert_eq!(back.structure_references("minecraft:village_plains"), 2);
        assert_eq!(back.structure_references("minecraft:swamp_hut"), 1);
        assert_eq!(back.structure_references("minecraft:village_desert"), 0);
    }

    /// A persist sweep rewrites every block-entity compound each autosave. An identical
    /// rewrite must leave the chunk clean (no save queued, cached packet kept); a changed
    /// compound must dirty it again.
    #[test]
    fn identical_block_entity_writes_keep_the_chunk_clean() {
        let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
        let pos = BlockPos::new(1, 64, 1);
        let mut tag = Compound::new();
        tag.insert("id", Tag::String("minecraft:chest".to_string()));
        chunk.set_block_entity(pos, tag.clone());
        assert!(chunk.is_dirty(), "a new block entity dirties its chunk");
        chunk.set_dirty(false);

        chunk.set_block_entity(pos, tag.clone());
        assert!(!chunk.is_dirty(), "an identical compound leaves the chunk clean");

        tag.insert("Lock", Tag::String("gold".to_string()));
        chunk.set_block_entity(pos, tag.clone());
        assert!(chunk.is_dirty(), "a changed compound dirties the chunk");
        assert_eq!(chunk.block_entity(pos), Some(&tag));
    }

    /// A sign replaced by a hanging sign (both block entities) gets the new block's entity: `LevelChunk.setBlockState`
    /// creates it in the same write, whatever happened to the old one. The old code took an `else if` after removing the
    /// old entity and dropped the new one.
    #[test]
    fn replacing_a_block_entity_block_with_another_creates_the_new_entity() {
        let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
        let pos = BlockPos::new(1, 64, 1);
        let sign = mc_data::block::state_from_name_and_props("minecraft:oak_sign", &[]).expect("oak_sign");
        let hanging = mc_data::block::state_from_name_and_props("minecraft:oak_hanging_sign", &[]).expect("oak_hanging_sign");
        chunk.set_block(pos, sign);
        chunk.set_block(pos, hanging);
        let be = chunk.block_entity(pos).expect("the hanging sign has a block entity");
        assert_eq!(be.get_str("id"), Some("minecraft:hanging_sign"));
    }

    /// `CopperChestBlock.shouldChangedStateKeepBlockEntity` (`CopperChestBlock`): a
    /// copper chest keeps its block entity — `Items`, custom name — across oxidation and waxing,
    /// and loses it when replaced by another block family.
    #[test]
    fn copper_chests_keep_their_block_entity_across_their_own_states() {
        let pos = BlockPos::new(1, 64, 1);
        let mut chunk = Chunk::new(ChunkPos { x: 0, z: 0 }, HeightRange::OVERWORLD);
        let chest = |name: &str| mc_data::block::state_from_name_and_props(name, &[]).unwrap_or_else(|| panic!("{name}"));
        chunk.set_block(pos, chest("minecraft:copper_chest"));
        let mut be = chunk.block_entity(pos).cloned().expect("copper chest BE");
        be.put_str("CustomName", "Hoarde");
        chunk.set_block_entity(pos, be);
        chunk.set_block(pos, chest("minecraft:exposed_copper_chest"));
        assert_eq!(
            chunk.block_entity(pos).and_then(|b| b.get_str("CustomName")),
            Some("Hoarde"),
            "oxidation keeps the copper chest's block entity"
        );
        chunk.set_block(pos, chest("minecraft:waxed_exposed_copper_chest"));
        assert_eq!(
            chunk.block_entity(pos).and_then(|b| b.get_str("CustomName")),
            Some("Hoarde"),
            "waxing keeps the copper chest's block entity"
        );
        chunk.set_block(pos, chest("minecraft:chest"));
        assert_eq!(
            chunk.block_entity(pos).and_then(|b| b.get_str("CustomName")),
            None,
            "a plain chest replaces the copper chest's block entity"
        );
    }
}

/// `BlockBehaviour.shouldChangedStateKeepBlockEntity` (`BlockBehaviour`): the NEW
/// state answers, from the OLD one — the default is `false`, and two vanilla overrides keep their
/// block entity across a same-family state change:
/// - `CopperGolemStatueBlock` (`CopperGolemStatueBlock`): a statue changing into
///   another statue (oxidation, waxing, unwaxing) keeps its custom name;
/// - `CopperChestBlock` (`CopperChestBlock`): waxing/oxidising keeps the chest's
///   `Items` — and, for the server, the `ContainerOpenersCounter` that lives on it.
///
/// `LevelChunk.setBlockState` (`LevelChunk`) calls this before the
/// removal side effects: a kept block entity is neither removed nor rebuilt.
/// `pub` so the host's `Level.setBlock` gate can ask the same question; shared with
/// `containers::replaces_container_block_entity`, which applies the same rule to the opener counter.
pub fn keeps_block_entity(old: BlockState, new: BlockState) -> bool {
    const STATUES: &str = "minecraft:copper_golem_statues";
    const CHESTS: &str = "minecraft:copper_chests";
    let same_tag = |tag: &str| new.block().is_in_tag(tag) && old.block().is_in_tag(tag);
    same_tag(STATUES) || same_tag(CHESTS)
}
