//! Vanilla 26.1.2 structure generation: structure sets and placements,
//! structure starts and pieces, the template (NBT) system, jigsaw assembly and
//! the per-type structure ports.
//!
//! Ports:
//! - `{Structure,StructureStart,StructurePiece,
//!   BoundingBox,StructureSet,StructureCheck,PoolElementStructurePiece,TemplateStructurePiece,
//!   ScatteredFeaturePiece,SinglePieceStructure,TerrainAdjustment,StructureSpawnOverride} Java`
//! - `{placement,pools,templatesystem,structures}**`
//! - `ChunkGeneratorStructureState`
//!   (structure-set placement state and stronghold ring positions)
//! - `{StructurePiecesBuilder,
//!   PiecesContainer,StructurePieceType,StructurePieceSerializationContext} Java`
//! - `StructureManager` (start lookup subset)
//!
//! Assets: `crates/worldgen/assets/{structure,worldgen/{structure,structure_set,
//! template_pool,processor_list}}`, refreshed with `cargo xtask worldgen-assets`,
//! embedded by `build.rs` (JSON as minified tables, NBT as one concatenated blob).

pub mod assets;
pub mod beardifier;
pub mod bounding_box;
pub mod check;
pub mod finalize_spawn;
pub mod column;
pub mod jigsaw;
pub mod piece;
pub mod placement;
pub mod pool;
pub mod processor;
pub mod registry;
pub mod set;
pub mod structures;
pub mod template;
#[cfg(test)]
pub(crate) mod test_support;
pub mod world;

use mc_data::math::{BlockPos, ChunkPos};
use mc_random::{RandomSource, WorldgenRandom};
use serde_json::Value;

use crate::mob_spawns::{MobCategory, SpawnerData};

pub use bounding_box::BoundingBox;
pub use check::{StartRecord, StartsResult, StructureCheckResult};
pub use piece::{
    BlockSelector, Direction, Mirror, PieceState, Rotation, StructurePiece, StructurePieceAccessor,
};
pub use placement::{
    ConcentricRingsStructurePlacement, ExclusionZone, FrequencyReductionMethod,
    RandomSpreadStructurePlacement, RandomSpreadType, StructurePlacement,
};
pub use pool::StructurePoolElement;
pub use set::{StructureSelectionEntry, StructureSet, StructureState};
pub use template::{StructureTemplate, StructureTemplateManager};
pub use world::{ChunkGeneratorAccess, HeightAccessor, HeightmapType, NoiseColumn, StructureLevel};

/// `GenerationStep.Decoration` (`GenerationStep`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Decoration {
    RawGeneration,
    Lakes,
    LocalModifications,
    UndergroundStructures,
    SurfaceStructures,
    Strongholds,
    UndergroundOres,
    UndergroundDecoration,
    FluidSprings,
    VegetalDecoration,
    TopLayerModification,
}

impl Decoration {
    /// `GenerationStep.Decoration.values()[index]` (`GenerationStep`).
    /// Index 10+ folds into `TOP_LAYER_MODIFICATION`, the last variant.
    pub fn from_step_index(index: u8) -> Self {
        match index {
            0 => Self::RawGeneration,
            1 => Self::Lakes,
            2 => Self::LocalModifications,
            3 => Self::UndergroundStructures,
            4 => Self::SurfaceStructures,
            5 => Self::Strongholds,
            6 => Self::UndergroundOres,
            7 => Self::UndergroundDecoration,
            8 => Self::FluidSprings,
            9 => Self::VegetalDecoration,
            _ => Self::TopLayerModification,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "raw_generation" => Self::RawGeneration,
            "lakes" => Self::Lakes,
            "local_modifications" => Self::LocalModifications,
            "underground_structures" => Self::UndergroundStructures,
            "surface_structures" => Self::SurfaceStructures,
            "strongholds" => Self::Strongholds,
            "underground_ores" => Self::UndergroundOres,
            "underground_decoration" => Self::UndergroundDecoration,
            "fluid_springs" => Self::FluidSprings,
            "vegetal_decoration" => Self::VegetalDecoration,
            "top_layer_modification" => Self::TopLayerModification,
            _ => return None,
        })
    }
}

/// `TerrainAdjustment` (`TerrainAdjustment`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerrainAdjustment {
    None,
    Bury,
    BeardThin,
    BeardBox,
    Encapsulate,
}

impl TerrainAdjustment {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "none" => Self::None,
            "bury" => Self::Bury,
            "beard_thin" => Self::BeardThin,
            "beard_box" => Self::BeardBox,
            "encapsulate" => Self::Encapsulate,
            _ => return None,
        })
    }

    /// `TerrainAdjustment.CODEC.optionalFieldOf("terrain_adaptation", NONE)`
    /// (`Structure`).
    pub fn from_json_optional(v: Option<&Value>) -> Self {
        v.and_then(Value::as_str)
            .and_then(Self::from_name)
            .unwrap_or(Self::None)
    }
}

/// `StructureSpawnOverride.BoundingBoxType` (`StructureSpawnOverride`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoundingType {
    Piece,
    Structure,
}

/// `StructureSpawnOverride` (`StructureSpawnOverride`): the bounding box
/// type plus the parsed weighted spawn list
/// (`WeightedList<MobSpawnSettings.SpawnerData>`, `StructureSpawnOverride`).
/// The weights live inside [`SpawnerData`], the same folding the biome lists
/// use (`mob_spawns::SpawnerData`), so `WeightedList.getRandom` needs no
/// second table.
#[derive(Clone, Debug)]
pub struct StructureSpawnOverride {
    pub bounding_box: BoundingType,
    /// `spawns` — the `WeightedList` entries in JSON order (the order its
    /// cumulative-weight scan depends on).
    pub spawns: Box<[SpawnerData]>,
}

/// `Structure.StructureSettings` (`Structure`).
#[derive(Clone, Debug)]
pub struct StructureSettings {
    /// The `biomes` holder set, resolved to synced biome ids
    /// (`RegistryCodecs.homogeneousList(Registries.BIOME)`).
    pub biomes: Vec<u16>,
    /// `spawn_overrides` (`Structure`).
    pub spawn_overrides: Vec<(String, StructureSpawnOverride)>,
    pub step: Decoration,
    pub terrain_adaptation: TerrainAdjustment,
}

impl StructureSettings {
    /// `structure.spawnOverrides().get(mobCategory)`
    /// (`ChunkGenerator`, `Structure.StructureSettings` map lookup).
    #[inline]
    pub fn spawn_override(&self, category: MobCategory) -> Option<&StructureSpawnOverride> {
        self.spawn_overrides
            .iter()
            .find(|(name, _)| name == category.name())
            .map(|(_, over)| over)
    }

    /// Parse the shared fields of a structure JSON. `biomes` may be a tag
    /// (`#minecraft:has_structure/village_plains`) or an id list.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let biomes = registry::resolve_biome_holder_set(
            v.get("biomes").ok_or("structure JSON without `biomes`")?,
        )?;
        let mut spawn_overrides = Vec::new();
        if let Some(map) = v.get("spawn_overrides").and_then(Value::as_object) {
            for (category, body) in map {
                let bounding_box = match body.get("bounding_box").and_then(Value::as_str) {
                    Some("piece") => BoundingType::Piece,
                    Some("full") => BoundingType::Structure,
                    other => return Err(format!("bad spawn_overrides bounding_box {other:?}")),
                };
                let mut spawns: Vec<SpawnerData> = Vec::new();
                if let Some(list) = body.get("spawns").and_then(Value::as_array) {
                    for entry in list {
                        let (_, data) = SpawnerData::from_weighted_entry(entry)?;
                        spawns.push(data);
                    }
                }
                spawn_overrides.push((
                    category.clone(),
                    StructureSpawnOverride {
                        bounding_box,
                        spawns: spawns.into_boxed_slice(),
                    },
                ));
            }
        }
        let step = v
            .get("step")
            .and_then(Value::as_str)
            .and_then(Decoration::from_name)
            .ok_or("structure JSON without a valid `step`")?;
        let terrain_adaptation = TerrainAdjustment::from_json_optional(v.get("terrain_adaptation"));
        Ok(Self {
            biomes,
            spawn_overrides,
            step,
            terrain_adaptation,
        })
    }
}

/// `Structure.GenerationContext` (`Structure`) minus the mutable
/// random: vanilla keeps a `WorldgenRandom` inside the context, but Rust
/// callers pass `&mut WorldgenRandom` and `&mut RandomState` explicitly so the
/// two borrows stay disjoint. The context is otherwise the same value.
pub struct GenerationContext<'a> {
    pub chunk_generator: &'a dyn ChunkGeneratorAccess,
    pub biome_source: &'a crate::biome_source::BiomeSource,
    /// `RandomState.sampler()` (`RandomState`) for the same state.
    pub sampler: &'a crate::climate::Sampler,
    pub templates: &'a StructureTemplateManager,
    /// The structure registry this generation runs against: the embedded
    /// one, or the datapack overlay's (`WorldgenData::Overlaid`). Vanilla
    /// resolves every pool/processor/`nbt` template through the world's
    /// `StructureTemplateManager` (`Structure.generate` →
    /// `JigsawPlacement.addPieces(structureTemplateManager, …)`,
    /// `JigsawPlacement`),
    /// which the datapack loader has already overlaid
    /// (`RegistryDataLoader`).
    pub structures: &'a crate::structure::registry::StructureRegistry,
    pub seed: i64,
    pub chunk_pos: ChunkPos,
    pub height_accessor: HeightAccessor,
    /// `Predicate<Holder<Biome>> validBiome` (`Structure`): the
    /// structure's own biome set.
    pub valid_biome: &'a dyn Fn(u16) -> bool,
}

impl GenerationContext<'_> {
    /// `GenerationContext.makeRandom` (`Structure`):
    /// `WorldgenRandom(LegacyRandomSource(0))` + `setLargeFeatureSeed(seed, x, z)`.
    pub fn make_random(seed: i64, chunk_pos: ChunkPos) -> WorldgenRandom {
        let mut random = WorldgenRandom::new(RandomSource::create(0));
        random.set_large_feature_seed(seed, chunk_pos.x, chunk_pos.z);
        random
    }

    /// `GenerationContext.chunkPos()` helpers (`ChunkPos.getMiddleBlockX/Z`).
    pub fn chunk_middle_x(&self) -> i32 {
        (self.chunk_pos.x << 4) + 8
    }

    pub fn chunk_middle_z(&self) -> i32 {
        (self.chunk_pos.z << 4) + 8
    }

    /// `Structure.getCornerHeights` / `getLowestY` (`Structure`).
    pub fn corner_heights(
        &self,
        min_x: i32,
        size_x: i32,
        min_z: i32,
        size_z: i32,
        rs: &mut crate::random_state::RandomState,
    ) -> [i32; 4] {
        [
            self.height(rs, min_x, min_z),
            self.height(rs, min_x, min_z + size_z),
            self.height(rs, min_x + size_x, min_z),
            self.height(rs, min_x + size_x, min_z + size_z),
        ]
    }

    /// `Structure.getLowestY` (`Structure`).
    pub fn lowest_y(
        &self,
        min_x: i32,
        min_z: i32,
        size_x: i32,
        size_z: i32,
        rs: &mut crate::random_state::RandomState,
    ) -> i32 {
        let h = self.corner_heights(min_x, size_x, min_z, size_z, rs);
        h[0].min(h[1]).min(h[2].min(h[3]))
    }

    /// `Structure.getMeanFirstOccupiedHeight` (`Structure`).
    pub fn mean_first_occupied_height(
        &self,
        min_x: i32,
        size_x: i32,
        min_z: i32,
        size_z: i32,
        rs: &mut crate::random_state::RandomState,
    ) -> i32 {
        let h = self.corner_heights(min_x, size_x, min_z, size_z, rs);
        (h[0] + h[1] + h[2] + h[3]) / 4
    }

    /// `Structure.getLowestYIn5by5BoxOffset7Blocks`
    /// (`Structure`): the chunk's block `(7, 7)` column with the
    /// corner offsets the rotation selects — a 5×5 (block) footprint test.
    pub fn get_lowest_y_in_5by5_box_offset_7_blocks(
        &self,
        rotation: Rotation,
        rs: &mut crate::random_state::RandomState,
    ) -> BlockPos {
        let (offset_x, offset_z) = match rotation {
            Rotation::Clockwise90 => (-5, 5),
            Rotation::Clockwise180 => (-5, -5),
            Rotation::CounterClockwise90 => (5, -5),
            _ => (5, 5),
        };
        let block_x = (self.chunk_pos.x << 4) + 7;
        let block_z = (self.chunk_pos.z << 4) + 7;
        let y = self.lowest_y(block_x, block_z, offset_x, offset_z, rs);
        BlockPos::new(block_x, y, block_z)
    }

    fn height(
        &self,
        rs: &mut crate::random_state::RandomState,
        x: i32,
        z: i32,
    ) -> i32 {
        self.chunk_generator
            .get_first_occupied_height(x, z, HeightmapType::WorldSurfaceWg, &self.height_accessor, rs)
    }

    /// `GenerationContext.isValidBiome`
    /// (`Structure`): sample the stub at quart resolution.
    pub fn is_valid_biome(&self, start_pos: BlockPos) -> bool {
        let qx = start_pos.x >> 2;
        let qy = start_pos.y >> 2;
        let qz = start_pos.z >> 2;
        (self.valid_biome)(self.biome_source.get_noise_biome(qx, qy, qz, &self.sampler))
    }

    /// The biome id at a quart position (`ChunkGenerator.getBiomeSource` +
    /// `RandomState.sampler`), used by structures that test biomes themselves.
    pub fn biome_at_quart(&self, quart_x: i32, quart_y: i32, quart_z: i32) -> u16 {
        self.biome_source
            .get_noise_biome(quart_x, quart_y, quart_z, &self.sampler)
    }
}

/// `Structure.GenerationStub` (`Structure`).
/// Deferred generators run only after `findValidGenerationPoint` accepts the biome.
pub struct GenerationStub<'a> {
    pub position: BlockPos,
    generator: PieceGenerator<'a>,
}

enum PieceGenerator<'a> {
    Ready(StructurePiecesBuilder),
    Deferred(Box<dyn FnOnce(&mut StructurePiecesBuilder) + 'a>),
}

impl<'a> GenerationStub<'a> {
    /// The prebuilt-builder branch of `GenerationStub`
    /// (`Structure`).
    pub fn ready(position: BlockPos, pieces: StructurePiecesBuilder) -> Self {
        Self { position, generator: PieceGenerator::Ready(pieces) }
    }

    /// The consumer branch of `GenerationStub`
    /// (`Structure`).
    pub fn deferred(position: BlockPos, generator: impl FnOnce(&mut StructurePiecesBuilder) + 'a) -> Self {
        Self { position, generator: PieceGenerator::Deferred(Box::new(generator)) }
    }

    /// `GenerationStub.getPiecesBuilder`
    /// (`Structure`).
    pub fn into_pieces(self) -> StructurePiecesBuilder {
        match self.generator {
            PieceGenerator::Ready(builder) => builder,
            PieceGenerator::Deferred(generate) => {
                let mut builder = StructurePiecesBuilder::new();
                generate(&mut builder);
                builder
            }
        }
    }
}

/// `StructurePiecesBuilder` (`StructurePiecesBuilder`).
#[derive(Default)]
pub struct StructurePiecesBuilder {
    pub pieces: Vec<Box<dyn StructurePiece>>,
}

impl StructurePiecesBuilder {
    pub fn new() -> Self {
        Self { pieces: Vec::new() }
    }

    /// `StructurePiecesBuilder.addPiece` (`StructurePiecesBuilder`).
    pub fn add_piece(&mut self, piece: Box<dyn StructurePiece>) {
        self.pieces.push(piece);
    }

    /// `StructurePiecesBuilder.build` (`StructurePiecesBuilder`).
    pub fn build(self) -> PiecesContainer {
        PiecesContainer { pieces: self.pieces }
    }

    /// `StructurePiecesBuilder.clear` (`StructurePiecesBuilder`).
    pub fn clear(&mut self) {
        self.pieces.clear();
    }

    /// `StructurePiecesBuilder.isEmpty` (`StructurePiecesBuilder`).
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// `StructurePiecesBuilder.getBoundingBox` (`StructurePiecesBuilder`).
    pub fn get_bounding_box(&self) -> BoundingBox {
        piece::create_bounding_box(self.pieces.iter().map(|p| p.get_bounding_box()))
    }

    /// `StructurePiecesBuilder.offsetPiecesVertically`
    /// (`StructurePiecesBuilder`): `piece.move(0, dy, 0)`.
    pub fn offset_pieces_vertically(&mut self, dy: i32) {
        for piece in self.pieces.iter_mut() {
            piece.move_piece(0, dy, 0);
        }
    }

    /// `StructurePiecesBuilder.moveBelowSeaLevel`
    /// (`StructurePiecesBuilder`): place the piece stack so its top
    /// sits at `seaLevel - offset`, then return the applied `dy`.
    pub fn move_below_sea_level(
        &mut self,
        sea_level: i32,
        min_y: i32,
        random: &mut WorldgenRandom,
        offset: i32,
    ) -> i32 {
        let max_y = sea_level - offset;
        let bounding_box = self.get_bounding_box();
        let mut y1_pos = bounding_box.y_span() + min_y + 1;
        if y1_pos < max_y {
            y1_pos += random.next_int_bound(max_y - y1_pos);
        }
        let dy = y1_pos - bounding_box.max_y;
        self.offset_pieces_vertically(dy);
        dy
    }

    /// `StructurePiecesBuilder.moveInsideHeights`
    /// (`StructurePiecesBuilder`): pick a random `y0` in
    /// `[lowestAllowed, highestAllowed]` fitting the stack, then shift to it.
    pub fn move_inside_heights(
        &mut self,
        random: &mut WorldgenRandom,
        lowest_allowed: i32,
        highest_allowed: i32,
    ) {
        let bounding_box = self.get_bounding_box();
        let height_span = highest_allowed - lowest_allowed + 1 - bounding_box.y_span();
        let y0_pos = if height_span > 1 {
            lowest_allowed + random.next_int_bound(height_span)
        } else {
            lowest_allowed
        };
        let dy = y0_pos - bounding_box.min_y;
        self.offset_pieces_vertically(dy);
    }
}

impl StructurePieceAccessor for StructurePiecesBuilder {
    fn add_piece(&mut self, piece: Box<dyn StructurePiece>) {
        self.pieces.push(piece);
    }

    fn find_collision_piece(&self, box_: &BoundingBox) -> Option<usize> {
        self.pieces
            .iter()
            .position(|p| p.get_bounding_box().intersects(box_))
    }
}

/// `PiecesContainer` (`PiecesContainer`).
#[derive(Default)]
pub struct PiecesContainer {
    pub pieces: Vec<Box<dyn StructurePiece>>,
}

impl PiecesContainer {
    pub fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    /// `PiecesContainer.calculateBoundingBox` (`PiecesContainer`).
    pub fn calculate_bounding_box(&self) -> BoundingBox {
        piece::create_bounding_box(self.pieces.iter().map(|p| p.get_bounding_box()))
    }

    /// `PiecesContainer.isInsidePiece` (`PiecesContainer`).
    pub fn is_inside_piece(&self, start_pos: BlockPos) -> bool {
        self.pieces
            .iter()
            .any(|piece| piece.get_bounding_box().is_inside_pos(start_pos))
    }

    /// `PiecesContainer.save`.
    pub fn pieces(&self) -> &[Box<dyn StructurePiece>] {
        &self.pieces
    }
}

/// `StructureStart` (`StructureStart`).
pub struct StructureStart {
    /// `structure` — `None` only for `INVALID_START` (`StructureStart`).
    pub structure: Option<StructureRef>,
    pub piece_container: PiecesContainer,
    pub chunk_pos: ChunkPos,
    pub references: i32,
}

/// The identity of the structure a start belongs to; `StructureStart` only
/// needs the id for logging/serialization plus the terrain adaptation for
/// `getBoundingBox`, so sharing the loaded registry entry is done by id.
#[derive(Clone, Debug)]
pub struct StructureRef {
    pub id: String,
    pub terrain_adaptation: TerrainAdjustment,
}

impl StructureStart {
    pub const INVALID_START_ID: &'static str = "INVALID";

    /// `StructureStart.isValid` (`StructureStart`).
    pub fn is_valid(&self) -> bool {
        self.structure.is_some() && !self.piece_container.is_empty()
    }

    /// `StructureStart.getBoundingBox` (`StructureStart`).
    pub fn get_bounding_box(&self) -> BoundingBox {
        let bb = self.piece_container.calculate_bounding_box();
        match &self.structure {
            // `Structure.adjustBoundingBox` (`Structure`).
            Some(s) if s.terrain_adaptation != TerrainAdjustment::None => bb.inflated_by(12),
            _ => bb,
        }
    }

    /// `StructureStart.canBeReferenced` (`StructureStart`).
    pub fn can_be_referenced(&self) -> bool {
        self.references < self.get_max_references()
    }

    /// `StructureStart.getMaxReferences` (`StructureStart`): the
    /// base class returns 1 and no vanilla structure overrides it.
    pub fn get_max_references(&self) -> i32 {
        1
    }

    /// `StructureStart.addReference` (`StructureStart`).
    pub fn add_reference(&mut self) {
        self.references += 1;
    }

    /// `StructureStart.placeInChunk` (`StructureStart`): place
    /// every piece whose bounding box intersects the decorated chunk, then
    /// run the structure's `afterPlace` hook.
    ///
    /// `random` is the decoration-pass `WorldgenRandom` (feature-seeded per
    /// structure); pieces read `level.random()` (the region random) through
    /// `StructureLevel` for anything else.
    pub fn place_in_chunk(
        &self,
        level: &mut dyn StructureLevel,
        generator: &dyn ChunkGeneratorAccess,
        random: &mut WorldgenRandom,
        chunk_bb: &BoundingBox,
        chunk_pos: ChunkPos,
    ) {
        let pieces = self.piece_container.pieces();
        let Some(first) = pieces.first() else {
            return;
        };
        let center_bb = first.live_bounding_box();
        let center = center_bb.get_center();
        // `new BlockPos(centerPos.getX(), centerBB.minY(), centerPos.getZ())`
        // (`StructureStart`).
        let reference_pos = BlockPos::new(center.x, center_bb.min_y, center.z);

        let start_id = self.structure.as_ref().map(|s| s.id.clone()).unwrap_or_default();
        crate::feature::trace::structure_piece(|| {
            format!("SP start={start_id} pieces={} chunk={},{}", pieces.len(), chunk_pos.x, chunk_pos.z)
        });
        for piece in pieces {
            let bb = piece.live_bounding_box();
            crate::feature::trace::structure_piece(|| {
                format!(
                    "SB {} {} {} {} {} {} hit={}",
                    bb.min_x, bb.min_y, bb.min_z, bb.max_x, bb.max_y, bb.max_z,
                    bb.intersects(chunk_bb) as u8
                )
            });
            if bb.intersects(chunk_bb) {
                piece.post_process(
                    level,
                    generator,
                    random,
                    chunk_bb,
                    chunk_pos,
                    reference_pos,
                );
            }
        }

        if let Some(id) = self.structure.as_ref().map(|s| s.id.as_str()) {
            let data = level.worldgen_data();
            let registry = match data.as_deref() {
                Some(d) => d.structure_registry(),
                None => crate::structure::registry::global(),
            };
            if let Some(entry) = registry.structure(id) {
                entry.behavior.after_place(
                    level,
                    random,
                    chunk_bb,
                    chunk_pos,
                    &self.piece_container,
                );
            }
        }
    }
}

/// One proto chunk's structure data (`ChunkAccess.structureStarts` +
/// `structuresRefences`, `ChunkAccess`) as the live generator's
/// cache stores it: starts recorded by the STRUCTURE_STARTS status, plus the
/// `structure id → referenced source chunk keys` map the STRUCTURE_REFERENCES
/// status built.
///
/// Each start sits behind its own mutex: pieces carry `Cell`/`RefCell` state
/// (the Java port's mutable fields) and a start that spans several chunks is
/// placed once per decorated center, so concurrent placements of the *same*
/// start are serialized (chunk locks are always taken before start locks, so
/// the two-level order is acyclic).
#[derive(Default, Clone)]
pub struct GenStructureChunk {
    /// `structureStarts`: valid starts only (vanilla `setStartForStructure`
    /// is called from `tryGenerateStructure` for valid starts;
    /// `ChunkGenerator`).
    pub starts: rustc_hash::FxHashMap<String, std::sync::Arc<parking_lot::Mutex<StructureStart>>>,
    /// `structuresRefences`: structure id → source chunk keys
    /// (`ChunkPos.pack`), kept sorted for deterministic placement order
    /// (vanilla's `LongOpenHashSet` order is unspecified).
    pub references: rustc_hash::FxHashMap<String, Vec<i64>>,
}

impl GenStructureChunk {
    /// `ChunkAccess.getStartForStructure`.
    pub fn get_start(
        &self,
        structure_id: &str,
    ) -> Option<&std::sync::Arc<parking_lot::Mutex<StructureStart>>> {
        self.starts.get(structure_id)
    }

    /// `ChunkAccess.setStartForStructure` (`ChunkGenerator.tryGenerateStructure`
    /// stores only valid starts).
    pub fn set_start(&mut self, structure_id: &str, start: StructureStart) {
        self.starts.insert(
            structure_id.to_string(),
            std::sync::Arc::new(parking_lot::Mutex::new(start)),
        );
    }

    /// `ChunkAccess.getAllStarts`, ids ascending for deterministic iteration.
    pub fn all_starts(
        &self,
    ) -> Vec<(&String, &std::sync::Arc<parking_lot::Mutex<StructureStart>>)> {
        let mut out: Vec<_> = self.starts.iter().collect();
        out.sort_by(|a, b| a.0.cmp(b.0));
        out
    }

    /// `ChunkAccess.getAllReferences`: every `(structure id, referenced chunk
    /// keys)` pair, ids ascending.
    pub fn all_references(&self) -> Vec<(&String, &Vec<i64>)> {
        let mut out: Vec<_> = self.references.iter().collect();
        out.sort_by(|a, b| a.0.cmp(b.0));
        out
    }

    /// `ChunkAccess.getReferencesForStructure`.
    pub fn references_for(&self, structure_id: &str) -> &[i64] {
        self.references
            .get(structure_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Record one reference (`ChunkAccess.addReferenceForStructure`).
    pub fn add_reference(&mut self, structure_id: &str, source_chunk_key: i64) {
        let list = self.references.entry(structure_id.to_string()).or_default();
        if let Err(i) = list.binary_search(&source_chunk_key) {
            list.insert(i, source_chunk_key);
        }
    }
}

/// `Structure.generate` (`Structure`).
pub fn generate_start(
    structure: &StructureRef,
    behavior: &dyn StructureBehavior,
    seed: i64,
    source_chunk_pos: ChunkPos,
    references: i32,
    ctx: &GenerationContext,
    rs: &mut crate::random_state::RandomState,
) -> StructureStart {
    let mut random = GenerationContext::make_random(seed, source_chunk_pos);
    let invalid = StructureStart {
        structure: None,
        piece_container: PiecesContainer::default(),
        chunk_pos: source_chunk_pos,
        references: 0,
    };
    let Some(stub) = behavior.find_generation_point(ctx, &mut random, rs) else {
        return invalid;
    };
    // `Structure.findValidGenerationPoint` (`Structure`).
    if !ctx.is_valid_biome(stub.position) {
        return invalid;
    }
    let test_start = StructureStart {
        structure: Some(structure.clone()),
        piece_container: stub.into_pieces().build(),
        chunk_pos: source_chunk_pos,
        references,
    };
    if !test_start.is_valid() {
        return invalid;
    }
    test_start
}

/// One structure type's behavior (`Structure` subclasses). Implementors keep
/// their parsed config and implement `find_generation_point`; the shared
/// `Structure` plumbing (settings, biome validity, `StructureStart` creation)
/// lives in `generate_start`.
pub trait StructureBehavior: Send + Sync {
    /// `Structure.type()` registry id, e.g. `minecraft:jigsaw`.
    fn type_id(&self) -> &'static str;
    /// `Structure.findGenerationPoint` (`Structure`).
    fn find_generation_point<'a>(
        &'a self,
        ctx: &'a GenerationContext<'a>,
        random: &'a mut WorldgenRandom,
        rs: &'a mut crate::random_state::RandomState,
    ) -> Option<GenerationStub<'a>>;
    /// `Structure.afterPlace` (`Structure`).
    fn after_place(
        &self,
        _level: &mut dyn StructureLevel,
        _random: &mut WorldgenRandom,
        _chunk_bb: &BoundingBox,
        _chunk_pos: ChunkPos,
        _pieces: &PiecesContainer,
    ) {
    }
}

/// `Structure.onTopOfChunkCenterWithoutBiomeCheck`
/// (`Structure`):
/// sample the stub position now and defer the piece consumer until biome acceptance.
/// The consumer receives the same random state after the anchor query, so its
/// own terrain queries can be deferred without borrowing it twice.
pub fn on_top_of_chunk_center<'a>(
    ctx: &GenerationContext,
    heightmap: HeightmapType,
    rs: &'a mut crate::random_state::RandomState,
    generator: impl FnOnce(&mut StructurePiecesBuilder, &mut crate::random_state::RandomState) + 'a,
) -> Option<GenerationStub<'a>> {
    let block_x = ctx.chunk_middle_x();
    let block_z = ctx.chunk_middle_z();
    let block_y = ctx.chunk_generator.get_first_occupied_height(
        block_x,
        block_z,
        heightmap,
        &ctx.height_accessor,
        rs,
    );
    Some(GenerationStub::deferred(BlockPos::new(block_x, block_y, block_z), move |builder| generator(builder, rs)))
}
