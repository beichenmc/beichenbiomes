//! A recording [`StructureLevel`] for the unit tests of structure pieces: a sparse block map, the block-entity
//! store, and a log of everything a piece spawns or writes.

use std::collections::HashMap;

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::Compound;
use mc_random::RandomSource;

use super::world::{DifficultyInstance, StructureLevel};
use super::HeightmapType;

/// One `addFreshEntity` call: type, position, NBT.
pub(crate) type Spawn = (String, f64, f64, f64, Option<Compound>);

/// A level with air everywhere except where a test writes, a fixed biome and a seeded region random.
pub(crate) struct TestLevel {
    pub blocks: HashMap<(i32, i32, i32), BlockState>,
    pub block_entities: HashMap<(i32, i32, i32), Compound>,
    pub loot: Vec<(BlockPos, String, i64)>,
    pub entities: Vec<Spawn>,
    pub random: RandomSource,
    pub seed: i64,
    pub biome: u16,
    pub biome_tags: Vec<&'static str>,
    pub difficulty: DifficultyInstance,
    /// What `structure_is_in_tag` answers for every query.
    pub in_structure_tag: bool,
}

impl TestLevel {
    pub fn new(seed: i64) -> Self {
        TestLevel {
            blocks: HashMap::new(),
            block_entities: HashMap::new(),
            loot: Vec::new(),
            entities: Vec::new(),
            random: RandomSource::create(seed),
            seed,
            biome: mc_data::synced::biome_id("minecraft:plains").unwrap_or(0),
            biome_tags: Vec::new(),
            difficulty: DifficultyInstance::new(2, 0, 0, 1.0),
            in_structure_tag: false,
        }
    }

    pub fn put(&mut self, pos: BlockPos, state: BlockState) {
        self.blocks.insert((pos.x, pos.y, pos.z), state);
    }
}

impl StructureLevel for TestLevel {
    fn block_state(&self, pos: BlockPos) -> BlockState {
        self.blocks.get(&(pos.x, pos.y, pos.z)).copied().unwrap_or(BlockState::AIR)
    }
    fn biome_at(&self, _pos: BlockPos) -> u16 {
        self.biome
    }
    fn biome_is_in_tag(&self, _pos: BlockPos, tag: &str) -> bool {
        self.biome_tags.iter().any(|t| *t == tag)
    }
    fn set_block_state(&mut self, pos: BlockPos, state: BlockState) {
        self.put(pos, state);
    }
    fn fluid_state_is_empty(&self, pos: BlockPos) -> bool {
        crate::feature::blocks::fluid_state_of(self.block_state(pos)).is_empty()
    }
    fn schedule_fluid_tick(&mut self, _pos: BlockPos) {}
    fn mark_pos_for_postprocessing(&mut self, _pos: BlockPos) {}
    fn height(&self, _ty: HeightmapType, _x: i32, _z: i32) -> i32 {
        63
    }
    fn min_y(&self) -> i32 {
        -64
    }
    fn height_span(&self) -> i32 {
        384
    }
    fn block_entity(&self, pos: BlockPos) -> Option<Compound> {
        self.block_entities.get(&(pos.x, pos.y, pos.z)).cloned()
    }
    fn block_entity_nbt_mut(&mut self, pos: BlockPos) -> Option<&mut Compound> {
        self.block_entities.get_mut(&(pos.x, pos.y, pos.z))
    }
    fn set_loot_block_entity(&mut self, pos: BlockPos, loot_table: &str, seed: i64) {
        self.loot.push((pos, loot_table.to_string(), seed));
    }
    fn add_fresh_entity(&mut self, ty: &str, x: f64, y: f64, z: f64, nbt: Option<&Compound>) {
        self.entities.push((ty.to_string(), x, y, z, nbt.cloned()));
    }
    fn seed(&self) -> i64 {
        self.seed
    }
    fn random(&mut self) -> &mut RandomSource {
        &mut self.random
    }
    fn difficulty_at(&self, _pos: BlockPos) -> DifficultyInstance {
        self.difficulty
    }
    fn structure_is_in_tag(&self, _pos: BlockPos, _tag: &str) -> bool {
        self.in_structure_tag
    }
}
