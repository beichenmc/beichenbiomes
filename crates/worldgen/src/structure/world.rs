//! The world/generator surface that structure generation needs: the
//! `WorldGenLevel` subset pieces write into (`StructureLevel`) and the
//! `ChunkGenerator` subset structures query (`ChunkGeneratorAccess`).

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::Compound;

use crate::biome_source::BiomeSource;
use crate::random_state::RandomState;

// The vanilla `Heightmap.Types` port is shared with the feature module: the
// variant set, `parse` and the `isOpaque(BlockState)` predicate all live there.
pub use crate::feature::HeightmapType;

impl HeightmapType {
    /// `Heightmap.Types.CODEC` as a non-panicking lookup (feature's `parse`
    /// panics on unknown names; processor JSON uses the same strings).
    pub fn from_name(name: &str) -> Option<HeightmapType> {
        Some(match name {
            "WORLD_SURFACE_WG" => HeightmapType::WorldSurfaceWg,
            "WORLD_SURFACE" => HeightmapType::WorldSurface,
            "OCEAN_FLOOR_WG" => HeightmapType::OceanFloorWg,
            "OCEAN_FLOOR" => HeightmapType::OceanFloor,
            "MOTION_BLOCKING" => HeightmapType::MotionBlocking,
            "MOTION_BLOCKING_NO_LEAVES" => HeightmapType::MotionBlockingNoLeaves,
            _ => return None,
        })
    }
}

/// One entity a structure piece adds to the proto chunk during generation
/// (`StructureLevel.add_fresh_entity` → `WorldGenRegion.addFreshEntity` →
/// `ProtoChunk.addEntity`). Kept as `(registry type id, position, optional
/// NBT)` until the chunk becomes resident, where the tick thread turns it
/// into a stored entity compound (`PersistentEntitySectionManager`'s
/// `addWorldGenChunkEntities`).
#[derive(Clone, Debug)]
pub struct GeneratedEntity {
    pub type_id: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub nbt: Option<Compound>,
}

/// `LevelHeightAccessor` (`LevelHeightAccessor`): the two numbers the
/// noise settings clamp against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeightAccessor {
    pub min_y: i32,
    pub height: i32,
}

impl HeightAccessor {
    pub fn new(min_y: i32, height: i32) -> Self {
        Self { min_y, height }
    }

    pub fn min_y(&self) -> i32 {
        self.min_y
    }

    /// `LevelHeightAccessor.getHeight`.
    pub fn height(&self) -> i32 {
        self.height
    }

    /// `LevelHeightAccessor.getMaxY()` = `getMinY() + getHeight() - 1`.
    pub fn max_y(&self) -> i32 {
        self.min_y + self.height - 1
    }

    /// `LevelHeightAccessor.isInsideBuildHeight` (`LevelHeightAccessor`).
    pub fn is_inside_build_height(&self, y: i32) -> bool {
        y >= self.min_y && y < self.min_y + self.height
    }

    /// `NoiseSettings.clampToHeightAccessor` (`NoiseSettings`).
    pub fn clamp_to_accessor(&self, min_y: i32, height: i32) -> (i32, i32) {
        let new_min_y = min_y.max(self.min_y);
        let new_height = (min_y + height).min(self.max_y() + 1) - new_min_y;
        (new_min_y, new_height)
    }
}

/// The `WorldGenLevel` surface pieces write into (`StructurePiece.placeBlock`,
/// `generateBox`, chests, spawners, `addFreshEntity`).
pub trait StructureLevel {
    /// `LevelReader.getBlockState` (`StructurePiece.getBlock`).
    fn block_state(&self, pos: BlockPos) -> BlockState;

    /// The runtime worldgen data (W11) when this level runs with datapack
    /// terrain packs; `None` (the default) keeps the embedded registries,
    /// features and climates. Owned (`Arc`) so callers can hold it across a
    /// mutable borrow of the level.
    fn worldgen_data(&self) -> Option<std::sync::Arc<crate::worldgen_data::WorldgenData>> {
        None
    }
    /// `LevelReader.getBiome(pos)` → the synced `worldgen/biome` id at `pos`
    /// (`WorldGenRegion.getBiome`, `WorldGenRegion`).
    fn biome_at(&self, pos: BlockPos) -> u16;
    /// `level.getBiome(pos).is(tag)` for a `minecraft:worldgen/biome` tag key
    /// (`BiomeTags.MINESHAFT_BLOCKING` is read this way by
    /// `MineShaftPiece.isInInvalidLocation`, `MineshaftPieces`).
    fn biome_is_in_tag(&self, pos: BlockPos, tag: &str) -> bool {
        crate::worldgen_data::biome_in_tag(self.worldgen_data().as_deref(), self.biome_at(pos), tag)
    }
    /// `LevelWriter.setBlock(pos, state, 2)`; the fluid state of the written
    /// block is what `StructurePiece.placeBlock` schedules a tick for.
    fn set_block_state(&mut self, pos: BlockPos, state: BlockState);
    /// `level.setBlock(pos, state, updateMode)` with the caller's flags.
    ///
    /// Vanilla's `WorldGenRegion.setBlock` marks the position for
    /// post-processing unless flag `16` is set (`WorldGenRegion`),
    /// and `StructureTemplate.placeInWorld` forwards its own `updateMode`
    /// . `SinglePoolElement.place` passes `18` (`SinglePoolElement`),
    /// so a structure piece's template writes never mark — e.g. a `soul_sand`
    /// with its `postProcessAbove` hook (`Blocks`).
    ///
    /// The default keeps the two-way split for levels without a flags-aware
    /// write path: bit 16 means "no mark", everything else is a plain write.
    fn set_block_state_flags(&mut self, pos: BlockPos, state: BlockState, flags: i32) {
        if flags & 16 != 0 {
            self.set_block_state_no_postprocess(pos, state);
        } else {
            self.set_block_state(pos, state);
        }
    }
    /// `level.setBlock(pos, state, updateMode & -2 | 16)`
    /// (`StructureTemplate`): the same write with the
    /// no-postprocessing bit, which `WorldGenRegion.setBlock` checks
    /// (`WorldGenRegion`). Defaults to the plain write for
    /// levels that carry no postprocessing marks.
    fn set_block_state_no_postprocess(&mut self, pos: BlockPos, state: BlockState) {
        self.set_block_state(pos, state);
    }
    fn fluid_state_is_empty(&self, pos: BlockPos) -> bool;
    fn schedule_fluid_tick(&mut self, pos: BlockPos);
    /// `ticks.scheduleTick(pos, LeavesBlock, 1)` from a leaf's `updateShape`
    /// during a template's shape pass (`LeavesBlock`,
    /// `StructureTemplate`): `WorldGenRegion`'s tick access stores
    /// it with the proto chunk (`WorldGenRegion` →
    /// `ProtoChunkTicks.schedule`) and it runs after promotion. Recorded by
    /// the worldgen region for the diff harness; other levels drop it.
    fn schedule_leaf_tick(&mut self, _pos: BlockPos) {}
    /// `LevelChunk.markPosForPostprocessing` (`StructurePiece.placeBlock` for
    /// `SHAPE_CHECK_BLOCKS`).
    fn mark_pos_for_postprocessing(&mut self, pos: BlockPos);
    /// `LevelReader.getHeight(type, x, z)`.
    fn height(&self, ty: HeightmapType, x: i32, z: i32) -> i32;
    fn min_y(&self) -> i32;
    fn height_span(&self) -> i32;
    /// `LevelReader.getBlockEntity`.
    fn block_entity(&self, pos: BlockPos) -> Option<Compound>;
    /// `LevelWriter.getBlockEntity(pos, mutable)` (`LevelWriter:...`):
    /// the block entity's NBT for in-place edits (spawner `SpawnData`,
    /// `StructureTemplate` block-entity restore).
    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut Compound>;
    /// `LevelWriter.setBlockEntity` — the chest/dispenser loot table and seed
    /// are stored as block-entity data (`ChestBlockEntity.setLootTable`);
    /// resolution happens on first open, server-side.
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64);
    /// `ServerLevelAccessor.addFreshEntity` / `addFreshEntityWithPassengers`
    /// (`EndCityPieces`, `OceanMonumentPieces`, `OceanRuinPieces`,
    /// `SwampHutPiece`, `MineshaftPieces`).
    fn add_fresh_entity(
        &mut self,
        entity_type: &str,
        x: f64,
        y: f64,
        z: f64,
        nbt: Option<&Compound>,
    );
    /// `WorldGenLevel.getSeed` (`MineshaftPieces` spider spawner jitter,
    /// `EndCityPieces`).
    fn seed(&self) -> i64;
    /// `WorldGenRegion.getRandom()` (`WorldGenRegion`): the region's
    /// shared random, advanced by placement (`DesertPyramidPiece` cellar,
    /// `WoodlandMansionPieces`, `OceanMonumentPieces`).
    fn random(&mut self) -> &mut mc_random::RandomSource;

    /// The `FeatureLevel` write surface. Vanilla's `WorldGenLevel` implements
    /// both surfaces, which is how `FeaturePoolElement.place`
    /// (`FeaturePoolElement`) reaches `PlacedFeature.place`; Rust
    /// cannot upcast a trait object, so the level hands its own reference out
    /// here. `None` means the level has no feature surface, in which case a
    /// `minecraft:feature` pool element cannot place anything (the element is
    /// still parsed and counted).
    fn as_feature_level(&mut self) -> Option<&mut dyn crate::feature::FeatureLevel> {
        None
    }

    /// `WorldGenRegion.getCurrentDifficultyAt(pos)`
    /// (`WorldGenRegion`): `new DifficultyInstance(level's
    /// difficulty, overworld clock time, 0, moonBrightness)`.
    ///
    /// Worldgen levels keep the defaults of a freshly created world (normal
    /// difficulty, clock 0, full moon), which is what generation produces
    /// deterministically; the live server overrides them from its level
    /// state. Only `Mob.finalizeSpawn`'s equipment/effect gates read this.
    fn difficulty_at(&self, _pos: BlockPos) -> DifficultyInstance {
        DifficultyInstance::new(2, 0, 0, 1.0)
    }

    /// `StructureManager.getStructureWithPieceAt(pos, tag).isValid()`
    /// (`StructureCheck.test`, `StructureCheck`): whether the
    /// structure piece containing `pos` belongs to the tag. Used by the cat
    /// variant selectors (`CatVariants`).
    fn structure_is_in_tag(&self, _pos: BlockPos, _tag: &str) -> bool {
        false
    }

    /// The host's `Block.updateFromNeighbourShapes` implementation
    /// (`Block`), used by `StructureTemplate.placeInWorld`'s
    /// per-piece shape pass (`StructureTemplate`) and its edge
    /// pass (`StructureTemplate.updateShapeAtEdge`). `None`
    /// keeps the deferred approximation: the affected cells are marked for
    /// postprocessing and re-checked when the chunk is promoted. The
    /// generation driver installs the host implementation; unit-test levels
    /// leave it `None`.
    fn shape_updater(&self) -> Option<std::sync::Arc<dyn ShapeUpdater>> {
        None
    }
}

/// `BlockState.updateShape` for one face and
/// `Block.updateFromNeighbourShapes` over all six
/// (`BlockBehaviour.UPDATE_SHAPE_ORDER`, `BlockBehaviour`;
/// `Block`), hosted by the block-shape dispatch of the crate
/// that owns block behaviour (`beichen-world`'s `ShapeRoute` table).
///
/// Vanilla runs this pass inside `StructureTemplate.placeInWorld`
/// (`StructureTemplate`) and `updateShapeAtEdge`,
/// so worldgen needs the block shape rules while pieces are being placed —
/// before the chunk holds a light engine or a tick queue.
pub trait ShapeUpdater: Send + Sync {
    /// Returns `true` when `update_shape` is guaranteed to return `state` unchanged
    /// with no side effects for every face direction (e.g. stone, dirt, logs, planks).
    fn is_shape_noop(&self, _state: BlockState) -> bool {
        false
    }

    /// Direction-aware fast-path check: returns `true` when `update_shape` is guaranteed
    /// to return `state` unchanged with no side effects for `direction`.
    #[inline]
    fn is_shape_noop_dir(&self, state: BlockState, _direction: crate::feature::Direction) -> bool {
        self.is_shape_noop(state)
    }

    /// `BlockState.updateShape(level, ticks, pos, direction, neighbourPos,
    /// neighbourState, random)` — one face, `state` is the cell's state
    /// *before* this face (vanilla threads the accumulated state through the
    /// six `updateFromNeighbourShapes` steps, `Block`).
    fn update_shape(
        &self,
        level: &mut dyn StructureLevel,
        pos: BlockPos,
        state: BlockState,
        direction: crate::feature::Direction,
        neighbour_pos: BlockPos,
        neighbour_state: BlockState,
    ) -> BlockState;

    /// `Block.updateFromNeighbourShapes` (`Block`): the six
    /// `UPDATE_SHAPE_ORDER` faces, each reading its neighbour from the level
    /// at that moment and feeding the accumulated state to the next one.
    fn update_from_neighbour_shapes(
        &self,
        level: &mut dyn StructureLevel,
        pos: BlockPos,
        state: BlockState,
    ) -> BlockState {
        if self.is_shape_noop(state) {
            return state;
        }
        let mut next = state;
        for direction in crate::feature::Direction::UPDATE_SHAPE_ORDER {
            let (dx, dy, dz) = direction.step();
            let neighbour_pos = BlockPos::new(pos.x + dx, pos.y + dy, pos.z + dz);
            let neighbour_state = level.block_state(neighbour_pos);
            next = self.update_shape(level, pos, next, direction, neighbour_pos, neighbour_state);
        }
        next
    }
}

/// `NoiseBasedChunkGenerator.NoiseColumn` (`NoiseBasedChunkGenerator`):
/// the per-column block states from a clamped min Y upwards;
/// `getBlock(y)` returns air outside the stored range.
#[derive(Clone, Debug)]
pub struct NoiseColumn {
    pub min_y: i32,
    pub column: Vec<BlockState>,
}

impl NoiseColumn {
    /// `NoiseColumn.getBlock` (`NoiseBasedChunkGenerator:...`).
    pub fn get_block(&self, y: i32) -> BlockState {
        if y >= self.min_y && y < self.min_y + self.column.len() as i32 {
            self.column[(y - self.min_y) as usize]
        } else {
            BlockState::AIR
        }
    }
}

/// The `ChunkGenerator` surface structures query: biome source, base heights
/// and the generator's own vertical extent.
pub trait ChunkGeneratorAccess {
    /// `ChunkGenerator.getSeaLevel()` (`NoiseBasedChunkGenerator`):
    /// `generatorSettings.seaLevel()` (63 in the overworld).
    fn sea_level(&self) -> i32;
    /// `ChunkGenerator.getMinY()` (`NoiseBasedChunkGenerator`):
    /// `noiseSettings.minY()`.
    fn min_y(&self) -> i32;
    /// `ChunkGenerator.getGenDepth()` (`NoiseBasedChunkGenerator`):
    /// `noiseSettings.height()`.
    fn gen_depth(&self) -> i32;
    /// `ChunkGenerator.getBiomeSource`.
    fn biome_source(&self) -> &BiomeSource;
    /// `ChunkGenerator.getBaseHeight` (`NoiseBasedChunkGenerator`):
    /// `iterateNoiseColumn(...).orElse(heightAccessor.getMinY())`.
    fn get_base_height(
        &self,
        x: i32,
        z: i32,
        ty: HeightmapType,
        height_accessor: &HeightAccessor,
        rs: &mut RandomState,
    ) -> i32;
    /// `ChunkGenerator.getBaseColumn` (`NoiseBasedChunkGenerator`):
    /// a `NoiseColumn` whose index 0 is the height accessor's clamped min Y.
    fn get_base_column(
        &self,
        x: i32,
        z: i32,
        height_accessor: &HeightAccessor,
        rs: &mut RandomState,
    ) -> NoiseColumn;
    /// `ChunkGenerator.getFirstOccupiedHeight` (`ChunkGenerator`).
    fn get_first_occupied_height(
        &self,
        x: i32,
        z: i32,
        ty: HeightmapType,
        height_accessor: &HeightAccessor,
        rs: &mut RandomState,
    ) -> i32 {
        self.get_base_height(x, z, ty, height_accessor, rs) - 1
    }
}

/// `ServerLevelAccessor.getCurrentDifficultyAt(pos)` as the worldgen region
/// sees it (`WorldGenRegion`): the level difficulty plus the
/// overworld clock, local time `0` and a moon brightness of `0`.
pub fn worldgen_difficulty(difficulty: i32, total_game_time: i64) -> DifficultyInstance {
    DifficultyInstance::new(difficulty, total_game_time, 0, 0.0)
}

/// `Difficulty` by id (`Difficulty`, `getId` = ordinal).
pub const DIFFICULTY_NORMAL: i32 = 2;

/// `DifficultyInstance` (`DifficultyInstance`): the base difficulty
/// and the effective difficulty the spawn rolls scale by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DifficultyInstance {
    pub base: i32,
    effective: f32,
    moon_brightness: f32,
}

impl DifficultyInstance {
    /// `new DifficultyInstance(base, totalGameTime, localGameTime, moonBrightness)`
    /// (`DifficultyInstance`).
    pub fn new(base: i32, total_game_time: i64, local_game_time: i64, moon_brightness: f32) -> Self {
        let effective = Self::calculate(base, total_game_time, local_game_time, moon_brightness);
        Self { base, effective, moon_brightness }
    }

    /// The moon brightness the instance was built with; the cat variant's `MoonBrightnessCheck` range reads the
    /// moon phase's brightness (`MoonBrightnessCheck`).
    pub fn moon_brightness(&self) -> f32 {
        self.moon_brightness
    }

    /// `DifficultyInstance.calculateDifficulty` (`DifficultyInstance`).
    fn calculate(base: i32, total_game_time: i64, local_game_time: i64, moon_brightness: f32) -> f32 {
        // `if (base == Difficulty.PEACEFUL) return 0.0F`.
        if base == 0 {
            return 0.0;
        }
        let is_hard = base == 3;
        let mut scale = 0.75_f32;
        // `Mth.clamp(((float)totalGameTime + -72000.0F) / 1440000.0F, 0, 1) * 0.25F`
        let global_scale = (((total_game_time as f32) - 72_000.0) / 1_440_000.0).clamp(0.0, 1.0) * 0.25;
        scale += global_scale;
        let mut local_scale = 0.0_f32;
        local_scale += ((local_game_time as f32) / 3_600_000.0).clamp(0.0, 1.0)
            * if is_hard { 1.0 } else { 0.75 };
        local_scale += (moon_brightness * 0.25).clamp(0.0, global_scale);
        if base == 1 {
            local_scale *= 0.5;
        }
        scale += local_scale;
        base as f32 * scale
    }

    /// `DifficultyInstance.getSpecialMultiplier` (`DifficultyInstance`).
    pub fn special_multiplier(&self) -> f32 {
        if self.effective < 2.0 {
            0.0
        } else if self.effective > 4.0 {
            1.0
        } else {
            (self.effective - 2.0) / 2.0
        }
    }
}
