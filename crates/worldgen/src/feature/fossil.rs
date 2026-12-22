//! `FossilFeature` (73 lines):
//! the bone-block fossils buried under deserts and swamps, placed as a
//! structure-template pair — a base template and an overlay template with the
//! fossil's own processor lists (`minecraft:fossil_rot`,
//! `minecraft:fossil_coal`/`minecraft:fossil_diamonds`).
//!
//! This is the one feature that goes through the structure-template
//! subsystem: `StructureTemplate.placeInWorld` is typed on `StructureLevel`,
//! while features write through `FeatureLevel`. [`StructureFeatureLevel`] bridges the two
//! surfaces for the duration of a placement.
//!
//! Divergences (all on the feature write surface, which the fossil templates
//! never exercise):
//! * the proto-chunk feature region has no block-entity store, so
//!   `block_entity`/`block_entity_nbt_mut` return `None` and
//!   `set_loot_block_entity` is a no-op — the fossil templates carry no block
//!   entities at all (no `LootTable` in any `structure/fossil/*.nbt`);
//! * `add_fresh_entity` is a no-op for the same reason (no entities in the
//!   templates);
//! * `StructureLevel.random()` (vanilla `WorldGenRegion.getRandom()`) is not
//!   part of the `FeatureLevel` surface and is never consulted by
//!   `placeInWorld`; the adapter keeps a local source so the trait contract
//!   holds without inventing a region random.

use std::cell::RefCell;

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::Compound;
use mc_random::RandomSource;

use crate::feature::blocks::{FluidState, HeightmapType};
use crate::feature::config::FossilConfiguration;
use crate::feature::{FeatureLevel, FeaturePlaceContext};
use crate::structure::piece::block;
use crate::structure::template::StructurePlaceSettings;
use crate::structure::world::StructureLevel;
use crate::structure::{BoundingBox, Mirror, Rotation};

/// `FossilFeature.place` (`FossilFeature`).
pub fn place_fossil(ctx: &mut FeaturePlaceContext, config: &FossilConfiguration) -> bool {
    // `Rotation.getRandom(random)` (`Rotation`).
    let rotation = Rotation::ALL[ctx.random.next_int_bound(4) as usize];
    // `random.nextInt(config.fossilStructures.size())`.
    let fossil_index = ctx.random.next_int_bound(config.fossil_structures.len() as i32);
    let base_id = &config.fossil_structures[fossil_index as usize];
    let overlay_id = &config.overlay_structures[fossil_index as usize];
    // `level.getLevel().getServer().getStructureManager()`: the level's
    // template manager, the datapack overlay's when the world carries packs.
    // `getOrCreate` answers an unknown id with an empty template (
    // `StructureTemplateManager`), it never fails.
    let data = ctx.level.worldgen_data();
    let registry: &crate::structure::registry::StructureRegistry = match data.as_deref() {
        Some(d) => d.structure_registry(),
        None => crate::structure::registry::global(),
    };
    let fossil_base = registry
        .templates
        .get_or_create(base_id)
        .expect("template manager: pack templates are validated at load, embedded assets are trusted");
    let fossil_overlay = registry
        .templates
        .get_or_create(overlay_id)
        .expect("template manager: pack templates are validated at load, embedded assets are trusted");

    // `ChunkPos.containing(origin)` (`ChunkPos`).
    let origin = ctx.origin;
    let chunk_pos = ChunkPos::new(origin.x >> 4, origin.z >> 4);
    // `new BoundingBox(chunkPos.getMinBlockX() - 16, level.getMinY(), ...,
    // chunkPos.getMaxBlockZ() + 16, level.getMaxY(),...)`.
    let min_y = ctx.level.min_y();
    let max_y = ctx.level.min_y() + ctx.level.height() - 1;
    let bounding_box = BoundingBox::new(
        (chunk_pos.x << 4) - 16,
        min_y,
        (chunk_pos.z << 4) - 16,
        (chunk_pos.x << 4) + 15 + 16,
        max_y,
        (chunk_pos.z << 4) + 15 + 16,
    );
    let mut settings = StructurePlaceSettings::default();
    settings
        .set_rotation(rotation)
        .set_bounding_box(bounding_box);

    // `Vec3i size = fossilBase.getSize(rotation)`.
    let size = fossil_base.get_size_rotated(rotation);
    // `origin.offset(-size.getX() / 2, 0, -size.getZ() / 2)`.
    let low_corner = BlockPos::new(
        origin.x - size.0 / 2,
        origin.y,
        origin.z - size.2 / 2,
    );

    // `int lowestSurfaceY = origin.getY()`: the lowest
    // `OCEAN_FLOOR_WG` height over the template's footprint.
    let mut lowest_surface_y = origin.y;
    for xscan in 0..size.0 {
        for zscan in 0..size.2 {
            lowest_surface_y = lowest_surface_y.min(ctx.level.get_height(
                HeightmapType::OceanFloorWg,
                low_corner.x + xscan,
                low_corner.z + zscan,
            ));
        }
    }

    // `int targetY = Math.max(lowestSurfaceY - 15 - random.nextInt(10),
    // level.getMinY() + 10)`.
    let target_y = (lowest_surface_y - 15 - ctx.random.next_int_bound(10))
        .max(ctx.level.min_y() + 10);
    // `fossilBase.getZeroPositionWithTransform(lowCorner.atY(targetY),
    // Mirror.NONE, rotation)`.
    let target_pos = fossil_base.get_zero_position_with_transform(
        BlockPos::new(low_corner.x, target_y, low_corner.z),
        Mirror::None,
        rotation,
    );

    // `countEmptyCorners(level, fossilBase.getBoundingBox(settings, targetPos))
    // > config.maxEmptyCornersAllowed`.
    let template_bb = fossil_base.get_bounding_box(target_pos, &settings);
    if count_empty_corners(ctx.level, &template_bb) > config.max_empty_corners_allowed {
        return false;
    }

    // `settings.setRandom(random)`: vanilla stores the feature's
    // `RandomSource` reference. The feature random is a `dyn Rng`, so the
    // settings take a copy of the live state and the advanced state is copied
    // back after placement — the palette/processor draws advance exactly the
    // feature's stream.
    let Some(live) = ctx.random.as_random_source() else {
        // A feature random that is not backed by a `RandomSource` cannot drive
        // template placement; the decoration path always is
        // (`FeatureRng` wraps a `WorldgenRandom`).
        return false;
    };
    settings.set_random(*live);
    let mut level = StructureFeatureLevel::new(&mut *ctx.level, ctx.worldgen.seed);

    // `settings.clearProcessors(); config.fossilProcessors...forEach(
    // settings::addProcessor); fossilBase.placeInWorld(level, targetPos,
    // targetPos, settings, random, 260)`.
    settings.clear_processors();
    add_processor_lists(registry, &mut settings, &config.fossil_processors);
    // The explicit `random` argument is only drawn for template block entities
    // carrying a `LootTable` (`StructureTemplate`); the fossil
    // templates have none, so this copy of the live state is never advanced.
    let mut template_random = *live;
    fossil_base.place_in_world(
        &mut level,
        target_pos,
        target_pos,
        &mut settings,
        &mut template_random,
        260,
    );
    // Copy the palette/processor stream back into the feature random.
    *live = *settings.get_random(None);

    // `settings.clearProcessors(); config.overlayProcessors...;
    // fossilOverlay.placeInWorld(level, targetPos, targetPos, settings,
    // random, 260)`.
    settings.clear_processors();
    add_processor_lists(registry, &mut settings, &config.overlay_processors);
    let mut template_random = *live;
    fossil_overlay.place_in_world(
        &mut level,
        target_pos,
        target_pos,
        &mut settings,
        &mut template_random,
        260,
    );
    *live = *settings.get_random(None);
    true
}

/// `StructureProcessorList`s of the configuration's `HolderSet`:
/// `config.fossilProcessors.value().list().forEach(settings::addProcessor)`
/// (`FossilFeature`).
fn add_processor_lists(
    registry: &crate::structure::registry::StructureRegistry,
    settings: &mut StructurePlaceSettings,
    lists: &[String],
) {
    for id in lists {
        // Unknown ids are rejected when the overlay loads
        // (`Overlay::from_set` → `validate_fossil_processors`), so a placed
        // fossil always resolves its holders.
        let list = registry
            .processor_list(id)
            .expect("fossil processor list validated at overlay load");
        for processor in &list.processors {
            settings.add_processor(processor.clone());
        }
    }
}

/// `FossilFeature.countEmptyCorners` (`FossilFeature`).
fn count_empty_corners(level: &dyn FeatureLevel, structure_bounds: &BoundingBox) -> i32 {
    let mut count = 0;
    structure_bounds.for_all_corners(|pos| {
        let state = level.get_block_state(pos);
        if state.is_air()
            || state.block() == block("minecraft:lava")
            || state.block() == block("minecraft:water")
        {
            count += 1;
        }
    });
    count
}

/// The `WorldGenLevel` surface `StructureTemplate.placeInWorld` writes through,
/// backed by the feature region. Vanilla's `WorldGenLevel` implements the
/// reader/writer and the structure surface at once; the port's feature region
/// only implements `FeatureLevel`, so this adapter forwards to it.
pub(crate) struct StructureFeatureLevel<'a> {
    level: RefCell<&'a mut dyn FeatureLevel>,
    /// `WorldGenRegion.getRandom()` is not part of the `FeatureLevel` surface;
    /// `placeInWorld` never reads it (only `StructurePiece.postProcess`
    /// callers do), so the adapter keeps a local source for the contract.
    random: RandomSource,
    seed: i64,
}

impl<'a> StructureFeatureLevel<'a> {
    pub(crate) fn new(level: &'a mut dyn FeatureLevel, seed: i64) -> Self {
        Self {
            level: RefCell::new(level),
            random: RandomSource::create(seed),
            seed,
        }
    }
}

impl StructureLevel for StructureFeatureLevel<'_> {
    fn worldgen_data(&self) -> Option<std::sync::Arc<crate::worldgen_data::WorldgenData>> {
        self.level.borrow().worldgen_data()
    }

    fn shape_updater(&self) -> Option<std::sync::Arc<dyn crate::structure::world::ShapeUpdater>> {
        self.level.borrow().shape_updater()
    }

    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.level.borrow().get_block_state(pos)
    }

    fn biome_at(&self, pos: BlockPos) -> u16 {
        self.level.borrow().get_biome(pos)
    }

    fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
        self.level.borrow_mut().set_block(pos, state, 3);
    }

    /// `StructureTemplate`:
    /// forward the barrier's 820 and the caller's placement flags unchanged.
    fn set_block_state_flags(&mut self, pos: BlockPos, state: BlockState, flags: i32) {
        self.level.borrow_mut().set_block(pos, state, flags);
    }

    fn fluid_state_is_empty(&self, pos: BlockPos) -> bool {
        self.level.borrow().get_fluid_state(pos) == FluidState::EMPTY
    }

    fn schedule_fluid_tick(&mut self, _pos: BlockPos) {
        // Vanilla queues worldgen tick scheduling into the chunk's tick lists
        // (`WorldGenTickAccess` behind `WorldGenRegion.getFluidTicks`,
        // `WorldGenRegion`); the port keeps this a no-op —
        // scheduled worldgen ticks are a documented omission (the old
        // `scheduleTick` no-op cite pointed at `getBlockEntity`).
    }

    fn mark_pos_for_postprocessing(&mut self, pos: BlockPos) {
        self.level.borrow_mut().mark_pos_for_post_processing(pos);
    }

    fn height(&self, ty: HeightmapType, x: i32, z: i32) -> i32 {
        self.level.borrow_mut().get_height(ty, x, z)
    }

    fn min_y(&self) -> i32 {
        self.level.borrow().min_y()
    }

    fn height_span(&self) -> i32 {
        self.level.borrow().height()
    }

    /// `WorldGenRegion.getBlockEntity(pos)` — non-`None` at a cell the level
    /// reports as a block entity, which is the gate
    /// `StructureTemplate.placeInWorld` uses before merging the template's BE
    /// data (`if (level.getBlockEntity(blockPos) != null)`).
    fn block_entity(&self, pos: BlockPos) -> Option<Compound> {
        self.level
            .borrow()
            .block_entity_nbt(pos)
            .or_else(|| self.level.borrow().new_block_entity_nbt(pos))
    }

    /// `WorldGenRegion.getBlockEntity(pos)` for an in-place edit: forwarded to
    /// the wrapped feature level's BE store, so `placeInWorld`'s
    /// `loadWithComponents` merge lands the template's full BE data (not only
    /// the loot pair). `&mut self` makes the `RefCell` borrow static.
    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut Compound> {
        self.level.get_mut().block_entity_nbt_mut(pos)
    }

    /// `RandomizableContainer.setLootTable(ResourceKey, seed)`
    /// (`StructurePiece`): the template's own NBT is behind it,
    /// so merge the pair into the BE compound the level holds.
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64) {
        self.level.borrow_mut().set_loot_block_entity(pos, loot_table, seed);
    }



    fn add_fresh_entity(
        &mut self,
        _entity_type: &str,
        _x: f64,
        _y: f64,
        _z: f64,
        _nbt: Option<&Compound>,
    ) {
        // `WorldGenRegion.addFreshEntity` collects entities into the chunk;
        // the fossil templates contain no entities.
    }

    fn seed(&self) -> i64 {
        self.seed
    }

    fn random(&mut self) -> &mut RandomSource {
        &mut self.random
    }
}

/// `StructureTemplate.placeInWorld` against a feature level, for the live
/// `/place template` path. The `StructureFeatureLevel` adapter forwards the
/// writes; `placeInWorld` never reads the adapter's seed, so it is 0 here.
pub fn place_template_in_level(
    template: &crate::structure::template::StructureTemplate,
    level: &mut dyn FeatureLevel,
    pos: mc_data::math::BlockPos,
    settings: &mut crate::structure::template::StructurePlaceSettings,
    random: &mut dyn crate::feature::Rng,
    flags: i32,
) -> bool {
    let mut adapter = StructureFeatureLevel::new(level, 0);
    template.place_in_world(&mut adapter, pos, pos, settings, random, flags)
}
