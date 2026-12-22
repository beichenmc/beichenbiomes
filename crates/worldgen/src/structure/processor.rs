//! `templatesystem**` (2661
//! lines): the processors that transform template/piece blocks, plus the
//! `worldgen/processor_list/*.json` codec.
//!
//! Rule tests (`RuleTest`) and the block-state codec are shared with the
//! feature module (`crate::feature::rule_test::RuleTest`,
//! `crate::feature::states::parse_block_state`); `PosRuleTest` lives here.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use serde_json::Value;

use crate::feature::blocks::{block, block_name, default_state, is_block, state_from_json, BlockSet};
use crate::feature::providers::IntProvider;
use crate::feature::rule_test::RuleTest;
use crate::feature::{Axis, Direction, Rng};
use crate::structure::template::{get_seed, StructureBlockInfo, StructurePlaceSettings};
use crate::structure::{HeightmapType, StructureLevel};

/// `StructureProcessor` (`StructureProcessor`): 26.2 turned the
/// class into an interface (`getType` -> `codec`) and added the
/// `evaluatesEntirePieceState` hook; `processBlock`/`finalizeProcessing`
/// mirrored — processed infos carry `(pos, state, nbt)` so a processor may
/// move/retag the block too.
pub trait StructureProcessor {
    /// `StructureProcessor.processBlock` (`StructureProcessor`):
    /// 26.2 passes the template-relative `BlockPos` where 26.1.2 passed the
    /// whole original `StructureBlockInfo`.
    /// `target_position` is the template's `position` anchor,
    /// `reference_pos` the piece reference.
    fn process_block(
        &self,
        level: &dyn StructureLevel,
        target_position: BlockPos,
        reference_pos: BlockPos,
        template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo>;

    /// `StructureProcessor.finalizeProcessing` default
    /// (`StructureProcessor`): pass through unchanged.
    fn finalize_processing(
        &self,
        _level: &dyn StructureLevel,
        _position: BlockPos,
        _reference_pos: BlockPos,
        _original_block_info_list: &[StructureBlockInfo],
        processed_block_info_list: Vec<StructureBlockInfo>,
        _settings: &mut StructurePlaceSettings,
    ) -> Vec<StructureBlockInfo> {
        processed_block_info_list
    }

    /// `StructureProcessor.evaluatesEntirePieceState`
    /// (`StructureProcessor`): `true` when the processor needs the
    /// whole piece state — `StructureTemplate.processBlockInfos` then skips
    /// the per-chunk outside-bounding-box early-out.
    fn evaluates_entire_piece_state(&self) -> bool {
        false
    }

    /// `StructureProcessorType` registry id — the 26.2 registry dispatches on
    /// `codec()` directly (`StructureProcessorType`).
    fn type_id(&self) -> &'static str;
}

/// `StructureProcessorList` (`StructureProcessorList`): one
/// `worldgen/processor_list/<id>` file.
#[derive(Clone, Debug)]
pub struct StructureProcessorList {
    pub processors: Vec<Processor>,
}

impl StructureProcessorList {
    /// `StructureProcessorList.CODEC` (`StructureProcessorType`):
    /// the JSON file's `processors` array.
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let processors = v
            .get("processors")
            .and_then(Value::as_array)
            .ok_or("processor_list without `processors`")?
            .iter()
            .map(Processor::from_json)
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self { processors })
    }
}

/// One `StructureProcessorType` dispatch (`StructureProcessorType`).
#[derive(Clone, Debug)]
pub enum Processor {
    Rule(RuleProcessor),
    BlockRot(BlockRotProcessor),
    BlockIgnore(BlockIgnoreProcessor),
    Gravity(GravityProcessor),
    ProtectedBlocks(ProtectedBlockProcessor),
    BlockAge(BlockAgeProcessor),
    Capped(Box<CappedProcessor>),
    LavaSubmergedBlock(LavaSubmergedBlockProcessor),
    JigsawReplacement(JigsawReplacementProcessor),
    BlackstoneReplace(BlackstoneReplaceProcessor),
    Nop(NopProcessor),
}

impl Processor {
    /// `StructureProcessorType.SINGLE_CODEC` dispatch on `processor_type`
    /// (`StructureProcessorType`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let ty = v
            .get("processor_type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("processor without `processor_type`: {v}"))?;
        match ty {
            "minecraft:block_ignore" => Ok(Processor::BlockIgnore(BlockIgnoreProcessor {
                // `BlockIgnoreProcessor.CODEC` — `BlockState.CODEC.listOf()`
                // mapped through `getBlock` (`BlockIgnoreProcessor`).
                blocks: v
                    .get("blocks")
                    .and_then(Value::as_array)
                    .ok_or("block_ignore without `blocks`")?
                    .iter()
                    .map(|b| block_name(state_from_json(b)).to_string())
                    .collect(),
            })),
            "minecraft:block_rot" => Ok(Processor::BlockRot(BlockRotProcessor {
                // `RegistryCodecs.homogeneousList(Registries.BLOCK)`
                // (`BlockRotProcessor`).
                rottable_blocks: v.get("rottable_blocks").map(BlockSet::parse),
                integrity: v["integrity"]
                    .as_f64()
                    .ok_or("block_rot without `integrity`")? as f32,
            })),
            "minecraft:gravity" => Ok(Processor::Gravity(GravityProcessor {
                heightmap: HeightmapType::from_name(
                    v.get("heightmap")
                        .and_then(Value::as_str)
                        .unwrap_or("WORLD_SURFACE_WG"),
                )
                .ok_or_else(|| format!("bad heightmap {}", v["heightmap"]))?,
                offset: v
                    .get("offset")
                    .and_then(Value::as_i64)
                    .unwrap_or(0) as i32,
            })),
            "minecraft:jigsaw_replacement" => {
                Ok(Processor::JigsawReplacement(JigsawReplacementProcessor))
            }
            "minecraft:rule" => Ok(Processor::Rule(RuleProcessor {
                rules: v
                    .get("rules")
                    .and_then(Value::as_array)
                    .ok_or("rule without `rules`")?
                    .iter()
                    .map(ProcessorRule::from_json)
                    .collect::<Result<Vec<_>, String>>()?,
            })),
            "minecraft:nop" => Ok(Processor::Nop(NopProcessor)),
            "minecraft:block_age" => Ok(Processor::BlockAge(BlockAgeProcessor {
                mossiness: v["mossiness"].as_f64().ok_or("block_age without `mossiness`")?
                    as f32,
            })),
            "minecraft:blackstone_replace" => {
                Ok(Processor::BlackstoneReplace(BlackstoneReplaceProcessor))
            }
            "minecraft:lava_submerged_block" => {
                Ok(Processor::LavaSubmergedBlock(LavaSubmergedBlockProcessor))
            }
            "minecraft:protected_blocks" => Ok(Processor::ProtectedBlocks(
                ProtectedBlockProcessor {
                    // `RegistryCodecs.homogeneousList(Registries.BLOCK)`
                    // (`ProtectedBlockProcessor`).
                    cannot_replace: BlockSet::parse(&v["value"]),
                },
            )),
            // `CappedProcessor.CODEC` — a single `StructureProcessor` delegate
            // plus a positive `IntProvider` (`CappedProcessor`).
            "minecraft:capped" => Ok(Processor::Capped(Box::new(CappedProcessor {
                delegate: Box::new(Processor::from_json(
                    v.get("delegate").ok_or("capped without `delegate`")?,
                )?),
                limit: IntProvider::parse(
                    v.get("limit").ok_or("capped without `limit`")?,
                ),
            }))),
            other => Err(format!("unknown processor_type {other}")),
        }
    }

    /// `StructureProcessor.getType` dispatch to the variant impl.
    pub fn as_processor(&self) -> &dyn StructureProcessor {
        match self {
            Processor::Rule(p) => p,
            Processor::BlockRot(p) => p,
            Processor::BlockIgnore(p) => p,
            Processor::Gravity(p) => p,
            Processor::ProtectedBlocks(p) => p,
            Processor::BlockAge(p) => p,
            Processor::Capped(p) => &**p,
            Processor::LavaSubmergedBlock(p) => p,
            Processor::JigsawReplacement(p) => p,
            Processor::BlackstoneReplace(p) => p,
            Processor::Nop(p) => p,
        }
    }
}

// ---------------------------------------------------------------------------
// RuleProcessor
// ---------------------------------------------------------------------------

/// `ProcessorRule` (`ProcessorRule`).
#[derive(Clone, Debug)]
pub struct ProcessorRule {
    pub input_predicate: RuleTest,
    pub location_predicate: RuleTest,
    /// `ProcessorRule.posPredicate` — defaults to `PosAlwaysTrueTest`
    /// (`ProcessorRule`).
    pub pos_predicate: PosRuleTest,
    pub output_state: BlockState,
    /// `ProcessorRule.blockEntityModifier` (`rule/blockentity/**`).
    pub block_entity_modifier: BlockEntityModifier,
}

impl ProcessorRule {
    /// `ProcessorRule.CODEC` (`ProcessorRule`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        Ok(Self {
            input_predicate: RuleTest::parse(
                v.get("input_predicate")
                    .ok_or("processor rule without `input_predicate`")?,
            ),
            location_predicate: RuleTest::parse(
                v.get("location_predicate")
                    .ok_or("processor rule without `location_predicate`")?,
            ),
            pos_predicate: match v.get("position_predicate") {
                Some(p) => PosRuleTest::from_json(p)?,
                None => PosRuleTest::AlwaysTrue,
            },
            output_state: state_from_json(
                v.get("output_state")
                    .ok_or("processor rule without `output_state`")?,
            ),
            block_entity_modifier: match v.get("block_entity_modifier") {
                Some(m) => BlockEntityModifier::from_json(m)?,
                None => BlockEntityModifier::Passthrough,
            },
        })
    }

    /// `ProcessorRule.test` (`ProcessorRule`) — the `&&` order is
    /// observable through the shared `random`.
    pub fn test(
        &self,
        input_state: BlockState,
        loc_state: BlockState,
        in_template_pos: BlockPos,
        world_pos: BlockPos,
        reference: BlockPos,
        random: &mut dyn Rng,
    ) -> bool {
        self.input_predicate.test_at(input_state, in_template_pos, random)
            && self.location_predicate.test_at(loc_state, world_pos, random)
            && self
                .pos_predicate
                .test(in_template_pos, world_pos, reference, random)
    }

    /// `ProcessorRule.getOutputTag` (`ProcessorRule`).
    pub fn get_output_tag(
        &self,
        random: &mut dyn Rng,
        existing_tag: Option<&Compound>,
    ) -> Option<Compound> {
        self.block_entity_modifier.apply(random, existing_tag)
    }
}

/// `RuleProcessor` (`RuleProcessor`).
#[derive(Clone, Debug)]
pub struct RuleProcessor {
    pub rules: Vec<ProcessorRule>,
}

impl StructureProcessor for RuleProcessor {
    /// `RuleProcessor.processBlock` (`RuleProcessor`):
    /// `RandomSource.create(Mth.getSeed(pos))`, first matching rule wins.
    fn process_block(
        &self,
        level: &dyn StructureLevel,
        _target_position: BlockPos,
        reference_pos: BlockPos,
        template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let mut random = mc_random::RandomSource::create(get_seed(processed_block_info.pos));
        // 26.2's `rule.test(level, ...)` tests `locPredicate` through
        // `testAgainstWorldState` (`ProcessorRule`), whose default
        // reads `level.getBlockState(worldPos)` — the same state the port
        // reads here.
        let loc_state = level.block_state(processed_block_info.pos);
        for rule in &self.rules {
            if rule.test(
                processed_block_info.state,
                loc_state,
                template_relative_pos,
                processed_block_info.pos,
                reference_pos,
                &mut random,
            ) {
                return Some(StructureBlockInfo {
                    pos: processed_block_info.pos,
                    state: rule.output_state,
                    nbt: rule
                        .get_output_tag(&mut random, processed_block_info.nbt.as_deref())
                        .map(Box::new),
                });
            }
        }
        Some(processed_block_info.clone())
    }

    fn type_id(&self) -> &'static str {
        "minecraft:rule"
    }
}

// ---------------------------------------------------------------------------
// BlockRotProcessor
// ---------------------------------------------------------------------------

/// `BlockRotProcessor` (`BlockRotProcessor`): `block_rot`.
#[derive(Clone, Debug)]
pub struct BlockRotProcessor {
    /// `rottable_blocks` holder set (`BlockRotProcessor`).
    pub rottable_blocks: Option<BlockSet>,
    pub integrity: f32,
}

impl StructureProcessor for BlockRotProcessor {
    /// `BlockRotProcessor.processBlock` (`BlockRotProcessor`):
    /// 26.2 tests the *processed* state against `rottable_blocks` (26.1.2
    /// tested the original).
    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let mut random = settings.get_random(Some(processed_block_info.pos));
        if (self.rottable_blocks.is_none()
            || self
                .rottable_blocks
                .as_ref()
                .is_some_and(|set| set.matches_state(processed_block_info.state)))
            && !(random.next_float() <= self.integrity)
        {
            None
        } else {
            Some(processed_block_info.clone())
        }
    }

    fn type_id(&self) -> &'static str {
        "minecraft:block_rot"
    }
}

// ---------------------------------------------------------------------------
// BlockIgnoreProcessor
// ---------------------------------------------------------------------------

/// `BlockIgnoreProcessor` (`BlockIgnoreProcessor`): `block_ignore`.
/// `toIgnore` is a `List<Block>` in vanilla; kept as registry names so the
/// JSON `BlockState.CODEC.listOf()` mapping is lossless and cheap to clone.
#[derive(Clone, Debug)]
pub struct BlockIgnoreProcessor {
    pub blocks: Vec<String>,
}

impl BlockIgnoreProcessor {
    /// `new BlockIgnoreProcessor(List<Block>)` (`BlockIgnoreProcessor`).
    pub fn new(blocks: Vec<String>) -> BlockIgnoreProcessor {
        BlockIgnoreProcessor { blocks }
    }

    /// Convenience for the vanilla `Block` list literals.
    pub fn from_names(names: &[&str]) -> BlockIgnoreProcessor {
        BlockIgnoreProcessor {
            blocks: names.iter().map(|n| (*n).to_string()).collect(),
        }
    }

    /// `BlockIgnoreProcessor.STRUCTURE_BLOCK` (`BlockIgnoreProcessor`).
    pub fn structure_block() -> BlockIgnoreProcessor {
        Self::from_names(&["minecraft:structure_block"])
    }

    /// `BlockIgnoreProcessor.AIR` (`BlockIgnoreProcessor`).
    pub fn air() -> BlockIgnoreProcessor {
        Self::from_names(&["minecraft:air"])
    }

    /// `BlockIgnoreProcessor.STRUCTURE_AND_AIR` (`BlockIgnoreProcessor`).
    pub fn structure_and_air() -> BlockIgnoreProcessor {
        Self::from_names(&["minecraft:air", "minecraft:structure_block"])
    }
}

impl StructureProcessor for BlockIgnoreProcessor {
    /// `BlockIgnoreProcessor.processBlock` (`BlockIgnoreProcessor`).
    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        if self
            .blocks
            .iter()
            .any(|name| name == block_name(processed_block_info.state))
        {
            None
        } else {
            Some(processed_block_info.clone())
        }
    }

    fn type_id(&self) -> &'static str {
        "minecraft:block_ignore"
    }
}

// ---------------------------------------------------------------------------
// GravityProcessor
// ---------------------------------------------------------------------------

/// `GravityProcessor` (`GravityProcessor`): `gravity`.
#[derive(Clone, Debug)]
pub struct GravityProcessor {
    pub heightmap: HeightmapType,
    pub offset: i32,
}

impl StructureProcessor for GravityProcessor {
    /// `GravityProcessor.processBlock` (`GravityProcessor`). The
    /// `level instanceof ServerLevel` `*_WG →` non-WG remap is skipped —
    /// `StructureLevel` is always the worldgen region.
    fn process_block(
        &self,
        level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let pos = processed_block_info.pos;
        let height = level.height(self.heightmap, pos.x, pos.z) + self.offset;
        let delta = template_relative_pos.y;
        Some(StructureBlockInfo {
            pos: BlockPos::new(pos.x, height + delta, pos.z),
            state: processed_block_info.state,
            nbt: processed_block_info.nbt.clone(),
        })
    }

    fn type_id(&self) -> &'static str {
        "minecraft:gravity"
    }
}

// ---------------------------------------------------------------------------
// ProtectedBlockProcessor
// ---------------------------------------------------------------------------

/// `ProtectedBlockProcessor` (`ProtectedBlockProcessor`; 26.2 made
/// it a record): `protected_blocks`.
#[derive(Clone, Debug)]
pub struct ProtectedBlockProcessor {
    /// `cannotReplace` — the `HolderSet<Block>` (`RegistryCodecs.homogeneousList`,
    /// `ProtectedBlockProcessor`).
    pub cannot_replace: BlockSet,
}

impl StructureProcessor for ProtectedBlockProcessor {
    /// `ProtectedBlockProcessor.processBlock` (`ProtectedBlockProcessor`):
    /// keep the info when the block being overwritten is not in the set —
    /// 26.2 inverts `state.is(cannotReplace)` directly (equivalent to the
    /// 26.1.2 `Feature.isReplaceable` predicate, `Feature`).
    fn process_block(
        &self,
        level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        if !self
            .cannot_replace
            .matches_state(level.block_state(processed_block_info.pos))
        {
            Some(processed_block_info.clone())
        } else {
            None
        }
    }

    fn type_id(&self) -> &'static str {
        "minecraft:protected_blocks"
    }
}

// ---------------------------------------------------------------------------
// BlockAgeProcessor
// ---------------------------------------------------------------------------

/// `BlockAgeProcessor` (`BlockAgeProcessor`): `block_age`.
#[derive(Clone, Debug)]
pub struct BlockAgeProcessor {
    pub mossiness: f32,
}

impl BlockAgeProcessor {
    /// `NON_MOSSY_REPLACEMENTS` (`BlockAgeProcessor`).
    const NON_MOSSY_REPLACEMENTS: [&'static str; 2] =
        ["minecraft:stone_slab", "minecraft:stone_brick_slab"];

    /// `maybeReplaceFullStoneBlock` (`BlockAgeProcessor`).
    fn maybe_replace_full_stone_block(&self, random: &mut dyn Rng) -> Option<BlockState> {
        if random.next_float() >= 0.5 {
            return None;
        }
        let non_mossy = [
            block("minecraft:cracked_stone_bricks"),
            Self::get_random_facing_stairs(random, "minecraft:stone_brick_stairs"),
        ];
        let mossy = [
            block("minecraft:mossy_stone_bricks"),
            Self::get_random_facing_stairs(random, "minecraft:mossy_stone_brick_stairs"),
        ];
        Some(self.get_random_block(random, &non_mossy, &mossy))
    }

    /// `maybeReplaceStairs` (`BlockAgeProcessor`).
    fn maybe_replace_stairs(
        &self,
        block_state: BlockState,
        random: &mut dyn Rng,
    ) -> Option<BlockState> {
        if random.next_float() >= 0.5 {
            return None;
        }
        let mossy = [
            with_properties_of(block("minecraft:mossy_stone_brick_stairs"), block_state),
            block("minecraft:mossy_stone_brick_slab"),
        ];
        let non_mossy = Self::NON_MOSSY_REPLACEMENTS.map(block);
        Some(self.get_random_block(random, &non_mossy, &mossy))
    }

    /// `maybeReplaceSlab` (`BlockAgeProcessor`).
    fn maybe_replace_slab(
        &self,
        block_state: BlockState,
        random: &mut dyn Rng,
    ) -> Option<BlockState> {
        if random.next_float() < self.mossiness {
            Some(with_properties_of(
                block("minecraft:mossy_stone_brick_slab"),
                block_state,
            ))
        } else {
            None
        }
    }

    /// `maybeReplaceWall` (`BlockAgeProcessor`).
    fn maybe_replace_wall(
        &self,
        block_state: BlockState,
        random: &mut dyn Rng,
    ) -> Option<BlockState> {
        if random.next_float() < self.mossiness {
            Some(with_properties_of(
                block("minecraft:mossy_stone_brick_wall"),
                block_state,
            ))
        } else {
            None
        }
    }

    /// `maybeReplaceObsidian` (`BlockAgeProcessor`).
    fn maybe_replace_obsidian(&self, random: &mut dyn Rng) -> Option<BlockState> {
        if random.next_float() < 0.15 {
            Some(block("minecraft:crying_obsidian"))
        } else {
            None
        }
    }

    /// `getRandomFacingStairs` (`BlockAgeProcessor`):
    /// `Direction.Plane.HORIZONTAL.getRandomDirection` +
    /// `Util.getRandom(Half.values(), random)` — `Half` serializes bottom/top.
    fn get_random_facing_stairs(random: &mut dyn Rng, stair_block: &str) -> BlockState {
        let facing = Direction::get_random_horizontal(random);
        // `Util.getRandom(Half.values(), random)`: `Half` declares TOP first
        // (`Half`).
        let half = ["top", "bottom"][random.next_int_bound(2) as usize];
        let state = default_state(stair_block);
        let state = state.with_property("facing", facing.name()).unwrap_or(state);
        state.with_property("half", half).unwrap_or(state)
    }

    /// `getRandomBlock(random, nonMossyBlocks, mossyBlocks)`
    /// (`BlockAgeProcessor`).
    fn get_random_block(
        &self,
        random: &mut dyn Rng,
        non_mossy_blocks: &[BlockState],
        mossy_blocks: &[BlockState],
    ) -> BlockState {
        if random.next_float() < self.mossiness {
            Self::pick(random, mossy_blocks)
        } else {
            Self::pick(random, non_mossy_blocks)
        }
    }

    /// `getRandomBlock(random, blocks)` = `Util.getRandom`
    /// (`BlockAgeProcessor`).
    fn pick(random: &mut dyn Rng, blocks: &[BlockState]) -> BlockState {
        blocks[random.next_int_bound(blocks.len() as i32) as usize]
    }
}

impl StructureProcessor for BlockAgeProcessor {
    /// `BlockAgeProcessor.processBlock` (`BlockAgeProcessor`).
    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let mut random = settings.get_random(Some(processed_block_info.pos));
        let state = processed_block_info.state;
        let pos = processed_block_info.pos;
        let new_state = if is_block(state, "minecraft:stone_bricks")
            || is_block(state, "minecraft:stone")
            || is_block(state, "minecraft:chiseled_stone_bricks")
        {
            self.maybe_replace_full_stone_block(&mut random)
        } else if state.is_in_tag("minecraft:stairs") {
            self.maybe_replace_stairs(state, &mut random)
        } else if state.is_in_tag("minecraft:slabs") {
            self.maybe_replace_slab(state, &mut random)
        } else if state.is_in_tag("minecraft:walls") {
            self.maybe_replace_wall(state, &mut random)
        } else if is_block(state, "minecraft:obsidian") {
            self.maybe_replace_obsidian(&mut random)
        } else {
            None
        };
        match new_state {
            Some(new_state) => Some(StructureBlockInfo {
                pos,
                state: new_state,
                nbt: processed_block_info.nbt.clone(),
            }),
            None => Some(processed_block_info.clone()),
        }
    }

    fn type_id(&self) -> &'static str {
        "minecraft:block_age"
    }
}

/// `BlockState.withPropertiesOf` (`BlockStateBase`): copy every property
/// the source state defines that the destination block also has.
fn with_properties_of(new: BlockState, old: BlockState) -> BlockState {
    let mut out = new;
    for (name, value) in old.properties() {
        if let Some(s) = out.with_property(name, value) {
            out = s;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// CappedProcessor
// ---------------------------------------------------------------------------

/// `CappedProcessor` (`CappedProcessor`): `capped` — runs a single
/// delegate on at most `limit` sampled blocks at `finalizeProcessing` time.
/// 26.2 adds `evaluatesEntirePieceState() = true` (`CappedProcessor`)
/// so a capped piece is never per-chunk-skipped.
#[derive(Clone, Debug)]
pub struct CappedProcessor {
    /// `CappedProcessor.delegate` — ONE `StructureProcessor`
    /// (`CappedProcessor`).
    pub delegate: Box<Processor>,
    /// `CappedProcessor.limit` — `IntProviders.POSITIVE_CODEC`
    /// (`CappedProcessor`).
    pub limit: IntProvider,
}

impl CappedProcessor {
    /// `new CappedProcessor(StructureProcessor, IntProvider)`
    /// (`CappedProcessor`) for the constant-limit case
    /// (`IntProviders.POSITIVE_CODEC` reads a bare int as `ConstantInt`).
    pub fn new(delegate: Processor, limit: i32) -> CappedProcessor {
        CappedProcessor {
            delegate: Box::new(delegate),
            limit: IntProvider::Constant(limit),
        }
    }
}

impl StructureProcessor for CappedProcessor {
    /// `CappedProcessor.processBlock` is the interface default pass-through
    /// (`StructureProcessor`); all work is in
    /// `finalizeProcessing`.
    ///
    /// `CappedProcessor.evaluatesEntirePieceState` (`CappedProcessor`).
    fn evaluates_entire_piece_state(&self) -> bool {
        true
    }

    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        Some(processed_block_info.clone())
    }

    /// `CappedProcessor.finalizeProcessing` (`CappedProcessor`).
    fn finalize_processing(
        &self,
        level: &dyn StructureLevel,
        position: BlockPos,
        reference_pos: BlockPos,
        original_block_info_list: &[StructureBlockInfo],
        mut processed_block_info_list: Vec<StructureBlockInfo>,
        settings: &mut StructurePlaceSettings,
    ) -> Vec<StructureBlockInfo> {
        if self.limit.max_inclusive() == 0 || processed_block_info_list.is_empty() {
            return processed_block_info_list;
        }
        if original_block_info_list.len() != processed_block_info_list.len() {
            // `Util.logAndPauseIfInIde` (`CappedProcessor`).
            return processed_block_info_list;
        }
        // `RandomSource.createThreadLocalInstance(seed).forkPositional().at(position)`
        // (`CappedProcessor`) — a `SingleThreadedRandomSource` fork
        // (legacy positional factory).
        let mut random =
            mc_random::RandomSource::SingleThreaded(mc_random::SingleThreadedRandomSource::new(
                level.seed(),
            ))
            .fork_positional()
            .at(position.x, position.y, position.z);
        let max_to_replace = self
            .limit
            .sample(&mut random)
            .min(processed_block_info_list.len() as i32);
        if max_to_replace < 1 {
            return processed_block_info_list;
        }
        // `Util.toShuffledList(IntStream.range(0, size), random)`
        // (`Util`): `for i in size..2: swap(i-1, nextInt(i))`.
        let mut indices: Vec<i32> = (0..processed_block_info_list.len() as i32).collect();
        for i in (2..=indices.len()).rev() {
            let swap_to = random.next_int_bound(i as i32) as usize;
            indices.swap(i - 1, swap_to);
        }
        let mut replaced = 0;
        for index in indices {
            if replaced >= max_to_replace {
                break;
            }
            let index = index as usize;
            let original = &original_block_info_list[index];
            let processed = processed_block_info_list[index].clone();
            // `delegate.processBlock(..., originalBlockInfo.pos(), ...)` (`CappedProcessor`).
            let maybe_altered = self.delegate.as_processor().process_block(
                level,
                position,
                reference_pos,
                original.pos,
                &processed,
                settings,
            );
            if let Some(altered) = maybe_altered {
                if altered != processed {
                    replaced += 1;
                    processed_block_info_list[index] = altered;
                }
            }
        }
        processed_block_info_list
    }

    fn type_id(&self) -> &'static str {
        "minecraft:capped"
    }
}

// ---------------------------------------------------------------------------
// LavaSubmergedBlockProcessor
// ---------------------------------------------------------------------------

/// `LavaSubmergedBlockProcessor` (`LavaSubmergedBlockProcessor`).
#[derive(Clone, Debug)]
pub struct LavaSubmergedBlockProcessor;

impl StructureProcessor for LavaSubmergedBlockProcessor {
    /// `LavaSubmergedBlockProcessor.processBlock`
    /// (`LavaSubmergedBlockProcessor`): when the world position is
    /// lava and the incoming state's shape is not a full block, place lava.
    /// `Block.isShapeFullBlock(state.getShape(...))` is approximated by the
    /// extracted `solid_render` flag (`isSolidRender`).
    fn process_block(
        &self,
        level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let pos = processed_block_info.pos;
        let was_lava_before = is_block(level.block_state(pos), "minecraft:lava");
        if was_lava_before && !processed_block_info.state.physics().solid_render {
            Some(StructureBlockInfo {
                pos,
                state: block("minecraft:lava"),
                nbt: processed_block_info.nbt.clone(),
            })
        } else {
            Some(processed_block_info.clone())
        }
    }

    fn type_id(&self) -> &'static str {
        "minecraft:lava_submerged_block"
    }
}

// ---------------------------------------------------------------------------
// JigsawReplacementProcessor
// ---------------------------------------------------------------------------

/// `JigsawReplacementProcessor` (`JigsawReplacementProcessor`).
#[derive(Clone, Debug)]
pub struct JigsawReplacementProcessor;

impl StructureProcessor for JigsawReplacementProcessor {
    /// `JigsawReplacementProcessor.processBlock`
    /// (`JigsawReplacementProcessor`): replace jigsaw blocks by
    /// their `final_state` NBT string (`BlockStateParser`); `structure_void`
    /// drops the block.
    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let state = processed_block_info.state;
        if !is_block(state, "minecraft:jigsaw") {
            return Some(processed_block_info.clone());
        }
        let Some(nbt) = processed_block_info.nbt.as_deref() else {
            return Some(processed_block_info.clone());
        };
        // `nbt.getStringOr("final_state", "minecraft:air")`
        // (`JigsawBlockEntity.DEFAULT_FINAL_STATE`).
        let state_string = nbt.get_str("final_state").unwrap_or("minecraft:air");
        let block_state = parse_block_state_str(state_string)?;
        if is_block(block_state, "minecraft:structure_void") {
            None
        } else {
            Some(StructureBlockInfo {
                pos: processed_block_info.pos,
                state: block_state,
                nbt: None,
            })
        }
    }

    fn type_id(&self) -> &'static str {
        "minecraft:jigsaw_replacement"
    }
}

/// `BlockStateParser.parseForBlock` (`BlockStateParser`): a state string
/// like `minecraft:stone_brick_stairs[facing=north,half=bottom]`; bare
/// `minecraft:name` takes defaults. `None` on any parse failure (vanilla
/// catches `CommandSyntaxException` and returns null).
pub fn parse_block_state_str(s: &str) -> Option<BlockState> {
    // `BlockStateParser` accepts an optional `{nbt}` suffix which
    // `JigsawReplacementProcessor` discards (`new StructureBlockInfo(..., null)`).
    let s = s.split('{').next().unwrap_or(s).trim();
    let (name, props) = match s.split_once('[') {
        Some((n, rest)) => (n, rest.strip_suffix(']')?),
        None => (s, ""),
    };
    let name = if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    };
    let mut state = default_state(&name);
    if !props.is_empty() {
        for pair in props.split(',') {
            let (k, v) = pair.split_once('=')?;
            state = state.with_property(k.trim(), v.trim())?;
        }
    }
    Some(state)
}

// ---------------------------------------------------------------------------
// BlackstoneReplaceProcessor
// ---------------------------------------------------------------------------

/// `BlackstoneReplaceProcessor` (`BlackstoneReplaceProcessor`).
#[derive(Clone, Debug)]
pub struct BlackstoneReplaceProcessor;

impl BlackstoneReplaceProcessor {
    /// The static `replacements` map (`BlackstoneReplaceProcessor`).
    fn replacement(source_block: Block) -> Option<BlockState> {
        Some(match block_name(source_block.default_state()) {
            "minecraft:cobblestone" => block("minecraft:blackstone"),
            "minecraft:mossy_cobblestone" => block("minecraft:blackstone"),
            "minecraft:stone" => block("minecraft:polished_blackstone"),
            "minecraft:stone_bricks" => block("minecraft:polished_blackstone_bricks"),
            "minecraft:mossy_stone_bricks" => block("minecraft:polished_blackstone_bricks"),
            "minecraft:cobblestone_stairs" => block("minecraft:blackstone_stairs"),
            "minecraft:mossy_cobblestone_stairs" => block("minecraft:blackstone_stairs"),
            "minecraft:stone_stairs" => block("minecraft:polished_blackstone_stairs"),
            "minecraft:stone_brick_stairs" => block("minecraft:polished_blackstone_brick_stairs"),
            "minecraft:mossy_stone_brick_stairs" => {
                block("minecraft:polished_blackstone_brick_stairs")
            }
            "minecraft:cobblestone_slab" => block("minecraft:blackstone_slab"),
            "minecraft:mossy_cobblestone_slab" => block("minecraft:blackstone_slab"),
            "minecraft:smooth_stone_slab" => block("minecraft:polished_blackstone_slab"),
            "minecraft:stone_slab" => block("minecraft:polished_blackstone_slab"),
            "minecraft:stone_brick_slab" => block("minecraft:polished_blackstone_brick_slab"),
            "minecraft:mossy_stone_brick_slab" => {
                block("minecraft:polished_blackstone_brick_slab")
            }
            "minecraft:stone_brick_wall" => block("minecraft:polished_blackstone_brick_wall"),
            "minecraft:mossy_stone_brick_wall" => {
                block("minecraft:polished_blackstone_brick_wall")
            }
            "minecraft:cobblestone_wall" => block("minecraft:blackstone_wall"),
            "minecraft:mossy_cobblestone_wall" => block("minecraft:blackstone_wall"),
            "minecraft:chiseled_stone_bricks" => block("minecraft:chiseled_polished_blackstone"),
            "minecraft:cracked_stone_bricks" => {
                block("minecraft:cracked_polished_blackstone_bricks")
            }
            "minecraft:iron_bars" => block("minecraft:iron_chain"),
            _ => return None,
        })
    }
}

impl StructureProcessor for BlackstoneReplaceProcessor {
    /// `BlackstoneReplaceProcessor.processBlock`
    /// (`BlackstoneReplaceProcessor`): swap the block and copy
    /// `StairBlock.FACING`/`HALF` and `SlabBlock.TYPE` when the old state had
    /// them.
    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        let old_state = processed_block_info.state;
        let Some(mut new_state) = Self::replacement(old_state.block()) else {
            return Some(processed_block_info.clone());
        };
        for name in ["facing", "half", "type"] {
            // `oldState.hasProperty` + `getValue` (`BlackstoneReplaceProcessor`).
            if let Some(v) = old_state.property(name) {
                if let Some(s) = new_state.with_property(name, v) {
                    new_state = s;
                }
            }
        }
        Some(StructureBlockInfo {
            pos: processed_block_info.pos,
            state: new_state,
            nbt: processed_block_info.nbt.clone(),
        })
    }

    fn type_id(&self) -> &'static str {
        "minecraft:blackstone_replace"
    }
}

// ---------------------------------------------------------------------------
// NopProcessor
// ---------------------------------------------------------------------------

/// `NopProcessor` (`NopProcessor`): `nop`.
#[derive(Clone, Debug)]
pub struct NopProcessor;

impl StructureProcessor for NopProcessor {
    fn process_block(
        &self,
        _level: &dyn StructureLevel,
        _target_position: BlockPos,
        _reference_pos: BlockPos,
        _template_relative_pos: BlockPos,
        processed_block_info: &StructureBlockInfo,
        _settings: &mut StructurePlaceSettings,
    ) -> Option<StructureBlockInfo> {
        Some(processed_block_info.clone())
    }

    fn type_id(&self) -> &'static str {
        "minecraft:nop"
    }
}

// ---------------------------------------------------------------------------
// PosRuleTest
// ---------------------------------------------------------------------------

/// `PosRuleTest` (`PosRuleTest`) dispatch on `predicate_type`
/// (`PosRuleTestType`): `always_true`, `linear_pos`,
/// `axis_aligned_linear_pos`.
#[derive(Clone, Debug)]
pub enum PosRuleTest {
    /// `PosAlwaysTrueTest` (`PosAlwaysTrueTest`).
    AlwaysTrue,
    /// `LinearPosTest` (`LinearPosTest`).
    LinearPos {
        min_chance: f32,
        max_chance: f32,
        min_dist: i32,
        max_dist: i32,
    },
    /// `AxisAlignedLinearPosTest` (`AxisAlignedLinearPosTest`).
    AxisAlignedLinearPos {
        min_chance: f32,
        max_chance: f32,
        min_dist: i32,
        max_dist: i32,
        axis: Axis,
    },
}

/// `Mth.inverseLerp` in `f32` (`Mth`): `(value - min) / (max - min)`
/// clamped-free; vanilla's float overload does not clamp either.
fn inverse_lerp_f32(value: f32, min: f32, max: f32) -> f32 {
    (value - min) / (max - min)
}

/// `Mth.clampedLerp` in `f32` (`Mth`):
/// `Mth.lerp(Mth.clamp(factor, 0, 1), min, max)` = `min + f * (max - min)` —
/// plain multiply/add, NOT a fused multiply-add.
fn clamped_lerp_f32(factor: f32, min: f32, max: f32) -> f32 {
    let alpha = crate::mth::clamp_f32(factor, 0.0, 1.0);
    min + alpha * (max - min)
}

impl PosRuleTest {
    /// `PosRuleTest.CODEC` dispatch on `predicate_type`
    /// (`PosRuleTest`, `PosRuleTestType`). Missing fields
    /// take the codec defaults (`orElse` in each `RecordCodecBuilder`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let ty = v
            .get("predicate_type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("pos rule test without `predicate_type`: {v}"))?;
        let f32_field = |v: &Value, name: &str| -> f32 {
            v.get(name).and_then(Value::as_f64).unwrap_or(0.0) as f32
        };
        let i32_field = |v: &Value, name: &str| -> i32 {
            v.get(name).and_then(Value::as_i64).unwrap_or(0) as i32
        };
        match ty {
            "minecraft:always_true" => Ok(PosRuleTest::AlwaysTrue),
            "minecraft:linear_pos" => {
                let (min_dist, max_dist) = (i32_field(v, "min_dist"), i32_field(v, "max_dist"));
                if min_dist >= max_dist {
                    // `LinearPosTest` constructor check (`LinearPosTest`).
                    return Err(format!("Invalid range: [{min_dist},{max_dist}]"));
                }
                Ok(PosRuleTest::LinearPos {
                    min_chance: f32_field(v, "min_chance"),
                    max_chance: f32_field(v, "max_chance"),
                    min_dist,
                    max_dist,
                })
            }
            "minecraft:axis_aligned_linear_pos" => {
                let (min_dist, max_dist) = (i32_field(v, "min_dist"), i32_field(v, "max_dist"));
                if min_dist >= max_dist {
                    return Err(format!("Invalid range: [{min_dist},{max_dist}]"));
                }
                let axis = match v
                    .get("axis")
                    .and_then(Value::as_str)
                    .unwrap_or("y")
                {
                    "x" => Axis::X,
                    "y" => Axis::Y,
                    "z" => Axis::Z,
                    other => return Err(format!("bad axis {other}")),
                };
                Ok(PosRuleTest::AxisAlignedLinearPos {
                    min_chance: f32_field(v, "min_chance"),
                    max_chance: f32_field(v, "max_chance"),
                    min_dist,
                    max_dist,
                    axis,
                })
            }
            other => Err(format!("unknown pos predicate_type {other}")),
        }
    }

    /// `PosRuleTest.test` (`PosRuleTest`). Vanilla's
    /// `LinearPosTest`/`AxisAlignedLinearPosTest` only read the world
    /// position and the world reference (`in_template_pos` is consumed by
    /// other pos tests in vanilla, none of which live here).
    pub fn test(
        &self,
        _in_template_pos: BlockPos,
        world_pos: BlockPos,
        world_reference: BlockPos,
        random: &mut dyn Rng,
    ) -> bool {
        match *self {
            // `PosAlwaysTrueTest.test` (`PosAlwaysTrueTest`).
            PosRuleTest::AlwaysTrue => true,
            // `LinearPosTest.test` (`LinearPosTest`):
            // `nextFloat() <= clampedLerp(inverseLerp(dist, min, max), minC, maxC)`.
            PosRuleTest::LinearPos {
                min_chance,
                max_chance,
                min_dist,
                max_dist,
            } => {
                let dist = dist_manhattan(world_pos, world_reference);
                let rnd = random.next_float();
                rnd <= clamped_lerp_f32(
                    inverse_lerp_f32(dist as f32, min_dist as f32, max_dist as f32),
                    min_chance,
                    max_chance,
                )
            }
            // `AxisAlignedLinearPosTest.test` (`AxisAlignedLinearPosTest`):
            // `Direction.get(POSITIVE, axis)` step-masked manhattan distance.
            PosRuleTest::AxisAlignedLinearPos {
                min_chance,
                max_chance,
                min_dist,
                max_dist,
                axis,
            } => {
                let direction = Direction::get(axis, true);
                let (sx, sy, sz) = direction.step();
                let xd = ((world_pos.x - world_reference.x) * sx).abs() as f32;
                let yd = ((world_pos.y - world_reference.y) * sy).abs() as f32;
                let zd = ((world_pos.z - world_reference.z) * sz).abs() as f32;
                let dist = (xd + yd + zd) as i32;
                let rnd = random.next_float();
                rnd <= clamped_lerp_f32(
                    inverse_lerp_f32(dist as f32, min_dist as f32, max_dist as f32),
                    min_chance,
                    max_chance,
                )
            }
        }
    }
}

/// `Vec3i.distManhattan` (`Vec3i`).
fn dist_manhattan(a: BlockPos, b: BlockPos) -> i32 {
    (a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs()
}

// ---------------------------------------------------------------------------
// RuleBlockEntityModifier (`templatesystem/rule/blockentity/**`)
// ---------------------------------------------------------------------------

/// `RuleBlockEntityModifier` (`RuleBlockEntityModifier`) dispatch on
/// `type` (`RuleBlockEntityModifierType`).
#[derive(Clone, Debug)]
pub enum BlockEntityModifier {
    /// `Passthrough` (`Passthrough`).
    Passthrough,
    /// `Clear` (`Clear`): always a fresh empty tag.
    Clear,
    /// `AppendStatic` (`AppendStatic`): merge `data` into the tag.
    AppendStatic(Compound),
    /// `AppendLoot` (`AppendLoot`): write `LootTable` + `LootTableSeed`.
    AppendLoot { loot_table: String },
}

impl BlockEntityModifier {
    /// `RuleBlockEntityModifier.CODEC` (`RuleBlockEntityModifier`).
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let ty = v
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("block_entity_modifier without `type`: {v}"))?;
        match ty {
            "minecraft:passthrough" => Ok(BlockEntityModifier::Passthrough),
            "minecraft:clear" => Ok(BlockEntityModifier::Clear),
            "minecraft:append_static" => Ok(BlockEntityModifier::AppendStatic(
                json_compound(
                    v.get("data")
                        .ok_or("append_static without `data`")?,
                )
                .ok_or("append_static `data` is not an object")?,
            )),
            "minecraft:append_loot" => Ok(BlockEntityModifier::AppendLoot {
                loot_table: v["loot_table"]
                    .as_str()
                    .ok_or("append_loot without `loot_table`")?
                    .to_string(),
            }),
            other => Err(format!("unknown block_entity_modifier {other}")),
        }
    }

    /// `RuleBlockEntityModifier.apply` (`RuleBlockEntityModifier`).
    pub fn apply(&self, random: &mut dyn Rng, existing_tag: Option<&Compound>) -> Option<Compound> {
        match self {
            // `Passthrough.apply` (`Passthrough`).
            BlockEntityModifier::Passthrough => existing_tag.cloned(),
            // `Clear.apply` (`Clear`).
            BlockEntityModifier::Clear => Some(Compound::new()),
            // `AppendStatic.apply` (`AppendStatic`):
            // `existingTag.merge(this.tag)` — a recursive compound merge.
            BlockEntityModifier::AppendStatic(tag) => Some(match existing_tag {
                None => tag.clone(),
                Some(existing) => {
                    let mut merged = existing.clone();
                    merge_compound(&mut merged, tag);
                    merged
                }
            }),
            // `AppendLoot.apply` (`AppendLoot`):
            // `result.store("LootTable", key)` writes the location string;
            // `putLong("LootTableSeed", random.nextLong())`.
            BlockEntityModifier::AppendLoot { loot_table } => {
                let mut result = existing_tag.cloned().unwrap_or_default();
                result.put_str("LootTable", loot_table.clone());
                result.put_long("LootTableSeed", random.next_long());
                Some(result)
            }
        }
    }
}

/// `CompoundTag.merge` (`CompoundTag`): compound values merge
/// recursively, everything else overwrites.
fn merge_compound(dst: &mut Compound, src: &Compound) {
    for (key, value) in src.iter() {
        match value {
            Tag::Compound(src_inner) => {
                if let Some(Tag::Compound(dst_inner)) = dst.get_mut(key) {
                    merge_compound(dst_inner, src_inner);
                } else {
                    dst.insert(key, value.clone());
                }
            }
            _ => {
                dst.insert(key, value.clone());
            }
        }
    }
}

/// JSON → `Tag` for `CompoundTag.CODEC`-shaped data (`Dynamic`/`NbtOps`
/// semantics): numbers become the narrowest-lossless int (byte → long), `1.5`
/// doubles, strings `TAG_String`, arrays `TAG_List`, objects `TAG_Compound`.
fn json_tag(v: &Value) -> Tag {
    match v {
        Value::Null => Tag::End,
        Value::Bool(b) => Tag::Byte(i8::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if let Ok(b) = i8::try_from(i) {
                    Tag::Byte(b)
                } else if let Ok(s) = i16::try_from(i) {
                    Tag::Short(s)
                } else if let Ok(x) = i32::try_from(i) {
                    Tag::Int(x)
                } else {
                    Tag::Long(i)
                }
            } else {
                Tag::Double(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => Tag::String(s.clone()),
        Value::Array(a) => Tag::List(mc_nbt::List::from_vec(
            a.iter().map(json_tag).collect(),
        )),
        Value::Object(o) => Tag::Compound(
            o.iter()
                .map(|(k, v)| (k.clone(), json_tag(v)))
                .collect::<Compound>(),
        ),
    }
}

fn json_compound(v: &Value) -> Option<Compound> {
    match json_tag(v) {
        Tag::Compound(c) => Some(c),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every embedded `worldgen/processor_list/*.json` must round-trip through
    /// `StructureProcessorList::from_json` — exercises the `processor_type`
    /// dispatch, the `RuleProcessor` rule codec (incl. `position_predicate`
    /// and `block_entity_modifier`) and `IntProvider` limits against real data.
    #[test]
    fn parses_every_embedded_processor_list() {
        let mut count = 0;
        for id in crate::structure::assets::ids(crate::structure::assets::PROCESSOR_LIST) {
            let json = crate::structure::assets::processor_list_json(id)
                .expect("id from the embedded table");
            let v: Value = serde_json::from_str(json).expect("asset is valid JSON");
            StructureProcessorList::from_json(&v)
                .unwrap_or_else(|e| panic!("{id}: {e}"));
            count += 1;
        }
        assert!(count > 10, "expected the embedded processor lists, got {count}");
    }

    /// `PosRuleTest.CODEC` dispatch (`PosRuleTestType`) for the three
    /// registered tests.
    #[test]
    fn pos_rule_test_codec() {
        assert!(matches!(
            PosRuleTest::from_json(&serde_json::json!({"predicate_type": "minecraft:always_true"})).unwrap(),
            PosRuleTest::AlwaysTrue
        ));
        let linear = PosRuleTest::from_json(&serde_json::json!({
            "predicate_type": "minecraft:linear_pos",
            "min_chance": 0.0, "max_chance": 0.05, "min_dist": 0, "max_dist": 100
        }))
        .unwrap();
        let mut random = mc_random::RandomSource::create(1);
        // Distance 0 → `inverseLerp(0, 0, 100) = 0` → `clampedLerp(0, 0, 0.05) = 0`,
        // and `nextFloat() <= 0` is false (`LinearPosTest.test`).
        assert!(!linear.test(BlockPos::ZERO, BlockPos::ZERO, BlockPos::ZERO, &mut random));
        let aligned = PosRuleTest::from_json(&serde_json::json!({
            "predicate_type": "minecraft:axis_aligned_linear_pos",
            "min_chance": 0.0, "max_chance": 1.0, "min_dist": 0, "max_dist": 100,
            "axis": "x"
        }))
        .unwrap();
        assert!(matches!(aligned, PosRuleTest::AxisAlignedLinearPos { axis: Axis::X, .. }));
        // A degenerate range is rejected by the constructor
        // (`LinearPosTest`).
        assert!(PosRuleTest::from_json(&serde_json::json!({
            "predicate_type": "minecraft:linear_pos", "min_dist": 5, "max_dist": 5
        }))
        .is_err());
    }

    /// `RuleProcessor`/`ProcessorRule` JSON shape from the shipped assets:
    /// `trail_ruins_houses_archaeology` nests `AppendLoot` rules inside
    /// `capped` processors (`CappedProcessor` + `AppendLoot`).
    #[test]
    fn parses_a_real_rule_processor() {
        let v: Value = serde_json::from_str(
            crate::structure::assets::processor_list_json("minecraft:trail_ruins_houses_archaeology")
                .expect("embedded processor list"),
        )
        .unwrap();
        let list = StructureProcessorList::from_json(&v).unwrap();
        fn has_append_loot(p: &Processor) -> bool {
            match p {
                Processor::Rule(rule) => rule
                    .rules
                    .iter()
                    .any(|r| matches!(r.block_entity_modifier, BlockEntityModifier::AppendLoot { .. })),
                Processor::Capped(capped) => has_append_loot(&capped.delegate),
                _ => false,
            }
        }
        assert!(list.processors.iter().any(has_append_loot));
        assert!(list
            .processors
            .iter()
            .any(|p| matches!(p, Processor::Capped(_))));
    }
}
