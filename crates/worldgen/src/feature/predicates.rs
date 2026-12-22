//! `world/level/levelgen/blockpredicates/**` ports
//! (`BlockPredicate`, `BlockPredicateType`).
//!
//! `matching_biomes` (`BlockPredicateType`, 26.2) is
//! [`BlockPredicate::MatchingBiomes`]; no 26.2 worldgen data uses it yet.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{can_survive, fluid_state_of, is_face_sturdy, is_replaceable, is_solid};
use crate::feature::blocks::{BlockSet, FluidSet};
use crate::feature::{Direction, FeatureLevel, PosExt};

/// `BlockPredicate` (`BlockPredicate`).
#[derive(Clone, Debug)]
pub enum BlockPredicate {
    /// `TrueBlockPredicate` (`TrueBlockPredicate`).
    AlwaysTrue,
    /// `AllOfPredicate` (`AllOfPredicate`).
    AllOf(Vec<BlockPredicate>),
    /// `AnyOfPredicate` (`AnyOfPredicate`).
    AnyOf(Vec<BlockPredicate>),
    /// `NotPredicate` (`NotPredicate`).
    Not(Box<BlockPredicate>),
    /// `MatchingBlocksPredicate` (`MatchingBlocksPredicate`).
    MatchingBlocks { offset: BlockPos, blocks: BlockSet },
    /// `MatchingBlockTagPredicate` (`MatchingBlockTagPredicate`).
    MatchingBlockTag { offset: BlockPos, tag: String },
    /// Precompiled bitset variant of [`Self::MatchingBlockTag`].
    MatchingBlockTagBits { offset: BlockPos, bits: &'static [u64] },
    /// `MatchingFluidsPredicate` (`MatchingFluidsPredicate`); 26.4 added an
    /// optional `state` fluid-property filter (e.g. `{"source": "true"}`).
    MatchingFluids {
        offset: BlockPos,
        fluids: FluidSet,
        state: Option<FluidStateMatcher>,
    },
    /// `MatchingBiomesPredicate` (`MatchingBiomesPredicate`): the biome
    /// at the origin is in `biomes`. Tags are expanded when the predicate is parsed.
    MatchingBiomes { biomes: Vec<u16> },
    /// `HasSturdyFacePredicate` (`HasSturdyFacePredicate`).
    HasSturdyFace {
        offset: BlockPos,
        direction: Direction,
    },
    /// `SolidPredicate` (`SolidPredicate`).
    Solid { offset: BlockPos },
    /// `ReplaceablePredicate` (`ReplaceablePredicate`).
    Replaceable { offset: BlockPos },
    /// `WouldSurvivePredicate` (`WouldSurvivePredicate`).
    WouldSurvive { offset: BlockPos, state: BlockState },
    /// `InsideWorldBoundsPredicate` (`InsideWorldBoundsPredicate`).
    InsideWorldBounds { offset: BlockPos },
    /// `UnobstructedPredicate` (`UnobstructedPredicate`).
    Unobstructed { offset: BlockPos },
    /// `HeightRangePredicate` (`HeightRangePredicate`), new in 26.3.
    HeightRange {
        min_inclusive: crate::surface_rules::VerticalAnchor,
        max_inclusive: crate::surface_rules::VerticalAnchor,
    },
    /// `VolumeMatchPredicate` (`VolumeMatchPredicate`), new in 26.3:
    /// `predicate` must hold at every offset of the `min..=max` box.
    VolumeMatch {
        min: BlockPos,
        max: BlockPos,
        predicate: Box<BlockPredicate>,
    },
    /// `BelowHeightmapPredicate`, new in 26.4: `origin.y < level.getHeight(heightmap, x, z)`.
    BelowHeightmap {
        heightmap: crate::feature::HeightmapType,
    },
}

impl BlockPredicate {
    /// Evaluates a predicate directly on `state` at `origin` when the predicate
    /// depends ONLY on the single block state at zero offset `(0, 0, 0)` (no neighbor
    /// reads, no heightmap/biome reads). Returns `None` if a full `test(level, origin)`
    /// is required. Lets `EnvironmentScan` read `get_block_state(pos)` once per step
    /// instead of 2–3× across `AnyOf`/`AllOf` + `target_condition`.
    #[inline]
    pub fn test_at_state(&self, state: BlockState) -> Option<bool> {
        match self {
            BlockPredicate::AlwaysTrue => Some(true),
            BlockPredicate::Not(inner) => inner.test_at_state(state).map(|v| !v),
            BlockPredicate::AllOf(list) => {
                for p in list {
                    match p.test_at_state(state) {
                        Some(false) => return Some(false),
                        Some(true) => {}
                        None => return None,
                    }
                }
                Some(true)
            }
            BlockPredicate::AnyOf(list) => {
                for p in list {
                    match p.test_at_state(state) {
                        Some(true) => return Some(true),
                        Some(false) => {}
                        None => return None,
                    }
                }
                Some(false)
            }
            BlockPredicate::MatchingBlocks { offset, blocks } if *offset == BlockPos::ZERO => {
                Some(blocks.matches_state(state))
            }
            BlockPredicate::MatchingBlockTag { offset, tag } if *offset == BlockPos::ZERO => {
                Some(state.is_in_tag(tag))
            }
            BlockPredicate::MatchingBlockTagBits { offset, bits } if *offset == BlockPos::ZERO => {
                Some(mc_data::tags::bitset_contains(bits, state.block().0))
            }
            BlockPredicate::MatchingFluids {
                offset,
                fluids,
                state: fluid_props,
            } if *offset == BlockPos::ZERO => {
                let fs = fluid_state_of(state);
                Some(fluids.matches(fs) && fluid_props.as_ref().is_none_or(|m| m.matches(state)))
            }
            BlockPredicate::Solid { offset } if *offset == BlockPos::ZERO => Some(is_solid(state)),
            BlockPredicate::Replaceable { offset } if *offset == BlockPos::ZERO => {
                Some(is_replaceable(state))
            }
            BlockPredicate::HasSturdyFace { offset, direction } if *offset == BlockPos::ZERO => {
                Some(is_face_sturdy(state, *direction))
            }
            BlockPredicate::Unobstructed { .. } => Some(true),
            _ => None,
        }
    }

    /// `BlockPredicate.test(WorldGenLevel, BlockPos)` (`BlockPredicate`).
    pub fn test(&self, level: &dyn FeatureLevel, origin: BlockPos) -> bool {
        match self {
            BlockPredicate::AlwaysTrue => true,
            BlockPredicate::AllOf(list) => list.iter().all(|p| p.test(level, origin)),
            BlockPredicate::AnyOf(list) => list.iter().any(|p| p.test(level, origin)),
            BlockPredicate::Not(inner) => !inner.test(level, origin),
            // `StateTestingPredicate.test` (`StateTestingPredicate`).
            BlockPredicate::MatchingBlocks { offset, blocks } => {
                blocks.matches_state(level.get_block_state(origin.offset(offset.x, offset.y, offset.z)))
            }
            BlockPredicate::MatchingBlockTag { offset, tag } => {
                let state = level.get_block_state(origin.offset(offset.x, offset.y, offset.z));
                state.is_in_tag(tag)
            }
            BlockPredicate::MatchingBlockTagBits { offset, bits } => {
                let state = level.get_block_state(origin.offset(offset.x, offset.y, offset.z));
                mc_data::tags::bitset_contains(bits, state.block().0)
            }
            BlockPredicate::MatchingFluids {
                offset,
                fluids,
                state: fluid_props,
            } => {
                let state = level.get_block_state(origin.offset(offset.x, offset.y, offset.z));
                let fs = fluid_state_of(state);
                fluids.matches(fs)
                    && fluid_props
                        .as_ref()
                        .is_none_or(|m| m.matches(state))
            }
            // `MatchingBiomesPredicate.test` (`MatchingBiomesPredicate`).
            BlockPredicate::MatchingBiomes { biomes } => biomes.contains(&level.get_biome(origin)),
            BlockPredicate::Solid { offset } => {
                is_solid(level.get_block_state(origin.offset(offset.x, offset.y, offset.z)))
            }
            BlockPredicate::Replaceable { offset } => {
                is_replaceable(level.get_block_state(origin.offset(offset.x, offset.y, offset.z)))
            }
            // `HasSturdyFacePredicate.test` (`HasSturdyFacePredicate`).
            BlockPredicate::HasSturdyFace { offset, direction } => {
                let pos = origin.offset(offset.x, offset.y, offset.z);
                is_face_sturdy(level.get_block_state(pos), *direction)
            }
            // `WouldSurvivePredicate.test` (`WouldSurvivePredicate`).
            BlockPredicate::WouldSurvive { offset, state } => {
                can_survive(*state, level, origin.offset(offset.x, offset.y, offset.z))
            }
            // `InsideWorldBoundsPredicate.test` (`InsideWorldBoundsPredicate`).
            // `HeightRangePredicate.test` (`HeightRangePredicate`):
            // `WorldGenerationContext.of(level)` resolves the anchors against
            // the level's own bounds.
            BlockPredicate::HeightRange {
                min_inclusive,
                max_inclusive,
            } => {
                let (min_y, height) = (level.min_y(), level.height());
                let sea_level = level.sea_level();
                let min = min_inclusive.resolve_y(min_y, height, sea_level);
                let max = max_inclusive.resolve_y(min_y, height, sea_level);
                origin.y >= min && origin.y <= max
            }
            // `VolumeMatchPredicate.test` (`VolumeMatchPredicate`): `ox` outer,
            // `oz` middle, `oy` inner; the first failing offset returns false.
            BlockPredicate::VolumeMatch { min, max, predicate } => {
                for ox in min.x..=max.x {
                    for oz in min.z..=max.z {
                        for oy in min.y..=max.y {
                            if !predicate.test(level, origin.offset(ox, oy, oz)) {
                                return false;
                            }
                        }
                    }
                }
                true
            }
            BlockPredicate::BelowHeightmap { heightmap } => {
                origin.y < level.get_height_readonly(*heightmap, origin.x, origin.z)
            }
            BlockPredicate::InsideWorldBounds { offset } => {
                let pos = origin.offset(offset.x, offset.y, offset.z);
                !level.is_outside_build_height(pos.y)
            }
            // `UnobstructedPredicate.test` (`UnobstructedPredicate`):
            // a `WorldGenRegion` has no entities (`WorldGenRegion`),
            // so `Level.isUnobstructed` is always true during worldgen.
            BlockPredicate::Unobstructed { .. } => true,
        }
    }

    /// `BlockPredicate.CODEC` dispatch (`BlockPredicate`).
    pub fn parse(v: &Value) -> BlockPredicate {
        let ty = v["type"]
            .as_str()
            .unwrap_or_else(|| panic!("block predicate needs a type: {v}"));
        // `ResourceLocation` codec default: a bare type is `minecraft:<type>`.
        let normalized;
        let ty = if ty.contains(':') {
            ty
        } else {
            normalized = format!("minecraft:{ty}");
            normalized.as_str()
        };
        match ty {
            "minecraft:true" => BlockPredicate::AlwaysTrue,
            "minecraft:all_of" => {
                BlockPredicate::AllOf(parse_list(&v["predicates"]))
            }
            "minecraft:any_of" => {
                BlockPredicate::AnyOf(parse_list(&v["predicates"]))
            }
            "minecraft:not" => BlockPredicate::Not(Box::new(BlockPredicate::parse(&v["predicate"]))),
            "minecraft:matching_blocks" => BlockPredicate::MatchingBlocks {
                offset: parse_offset(v),
                blocks: BlockSet::parse(&v["blocks"]),
            },
            "minecraft:matching_block_tag" => {
                let offset = parse_offset(v);
                let tag = v["tag"].as_str().unwrap();
                if let Some(bits) = mc_data::tags::block_bitset(tag) {
                    BlockPredicate::MatchingBlockTagBits { offset, bits }
                } else {
                    BlockPredicate::MatchingBlockTag {
                        offset,
                        tag: tag.to_string(),
                    }
                }
            }
            "minecraft:matching_fluids" => BlockPredicate::MatchingFluids {
                offset: parse_offset(v),
                fluids: FluidSet::parse(&v["fluids"]),
                state: v.get("state").and_then(FluidStateMatcher::parse),
            },
            // `HeightRangePredicate.CODEC` (`HeightRangePredicate`).
            // Pack documents are checked by `validate_placement_list` /
            // `validate_height_range_predicates` first (same parser), so a
            // failure here is a port error.
            "minecraft:height_range" => BlockPredicate::HeightRange {
                min_inclusive: crate::surface_rules::VerticalAnchor::from_json(&v["min_inclusive"])
                    .unwrap_or_else(|why| panic!("height_range predicate: {why}")),
                max_inclusive: crate::surface_rules::VerticalAnchor::from_json(&v["max_inclusive"])
                    .unwrap_or_else(|why| panic!("height_range predicate: {why}")),
            },
            // `VolumeMatchPredicate.CODEC` (`VolumeMatchPredicate`).
            "minecraft:volume_match" => BlockPredicate::VolumeMatch {
                min: parse_vec3i(&v["min"]),
                max: parse_vec3i(&v["max"]),
                predicate: Box::new(BlockPredicate::parse(&v["match"])),
            },
            "minecraft:matching_biomes" => BlockPredicate::MatchingBiomes {
                biomes: parse_biome_set(&v["biomes"]),
            },
            "minecraft:has_sturdy_face" => BlockPredicate::HasSturdyFace {
                offset: parse_offset(v),
                direction: Direction::parse(v["direction"].as_str().unwrap()),
            },
            "minecraft:solid" => BlockPredicate::Solid {
                offset: parse_offset(v),
            },
            "minecraft:replaceable" => BlockPredicate::Replaceable {
                offset: parse_offset(v),
            },
            "minecraft:would_survive" => BlockPredicate::WouldSurvive {
                offset: parse_offset(v),
                state: crate::feature::blocks::state_from_json(&v["state"]),
            },
            "minecraft:inside_world_bounds" => BlockPredicate::InsideWorldBounds {
                offset: parse_offset(v),
            },
            "minecraft:unobstructed" => BlockPredicate::Unobstructed {
                offset: parse_offset(v),
            },
            "minecraft:below_heightmap" => BlockPredicate::BelowHeightmap {
                heightmap: crate::feature::HeightmapType::parse(
                    v["heightmap"]
                        .as_str()
                        .unwrap_or_else(|| panic!("below_heightmap predicate needs heightmap: {v}")),
                ),
            },
            other => panic!("unimplemented block_predicate {other}"),
        }
    }
}

/// Optional 26.4 `state` property matcher on `minecraft:matching_fluids`
/// (e.g. `{"source": "true"}`, `{"level": "8"}`, `{"falling": "false"}`).
#[derive(Clone, Debug, Default)]
pub struct FluidStateMatcher {
    pub source: Option<bool>,
    pub falling: Option<bool>,
    pub level_min: Option<u8>,
    pub level_max: Option<u8>,
}

impl FluidStateMatcher {
    fn parse(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        if obj.is_empty() {
            return None;
        }
        let mut m = Self::default();
        if let Some(s) = obj.get("source") {
            m.source = s.as_bool().or_else(|| s.as_str().map(|t| t == "true"));
        }
        if let Some(f) = obj.get("falling") {
            m.falling = f.as_bool().or_else(|| f.as_str().map(|t| t == "true"));
        }
        if let Some(l) = obj.get("level") {
            if let Some(exact) = l.as_u64().or_else(|| l.as_str().and_then(|t| t.parse().ok())) {
                m.level_min = Some(exact as u8);
                m.level_max = Some(exact as u8);
            } else if let Some(range) = l.as_object() {
                m.level_min = range
                    .get("min")
                    .and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|t| t.parse().ok())))
                    .map(|x| x as u8);
                m.level_max = range
                    .get("max")
                    .and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|t| t.parse().ok())))
                    .map(|x| x as u8);
            }
        }
        Some(m)
    }

    #[inline]
    fn matches(&self, block_state: BlockState) -> bool {
        // Packed per-BlockState byte: bit 0 = has_fluid, bit 1 = is_source,
        // bit 2 = is_falling, bits 4..8 = fluid_amount (0..=8).
        static FLUID_MATCH_LUT: std::sync::LazyLock<Box<[u8]>> = std::sync::LazyLock::new(|| {
            let count = BlockState::count();
            let mut lut = vec![0u8; count];
            for id in 0..count {
                let st = BlockState(id as u16);
                let phys = st.physics();
                if !phys.has_fluid {
                    continue;
                }
                let amount = phys.fluid_amount.min(15);
                let blk_level = st.property("level").and_then(|s| s.parse::<u8>().ok());
                let is_source = match blk_level {
                    None => amount >= 8,
                    Some(0) => true,
                    Some(_) => false,
                };
                let is_falling = blk_level.is_some_and(|l| l >= 8);
                lut[id] = 1
                    | (u8::from(is_source) << 1)
                    | (u8::from(is_falling) << 2)
                    | (amount << 4);
            }
            lut.into_boxed_slice()
        });
        let bits = FLUID_MATCH_LUT[block_state.0 as usize];
        if (bits & 1) == 0 {
            return false;
        }
        let is_source = (bits & 2) != 0;
        let is_falling = (bits & 4) != 0;
        let amount = bits >> 4;
        if let Some(want_src) = self.source
            && is_source != want_src
        {
            return false;
        }
        if let Some(want_fall) = self.falling
            && is_falling != want_fall
        {
            return false;
        }
        if let Some(min_l) = self.level_min
            && amount < min_l
        {
            return false;
        }
        if let Some(max_l) = self.level_max
            && amount > max_l
        {
            return false;
        }
        true
    }
}

fn parse_list(v: &Value) -> Vec<BlockPredicate> {
    v.as_array()
        .unwrap_or_else(|| panic!("predicate list expected: {v}"))
        .iter()
        .map(BlockPredicate::parse)
        .collect()
}

/// `HolderSet<Biome>` (`RegistryCodecs.homogeneousList`, `MatchingBiomesPredicate`):
/// one id, a list of ids, or `#namespace:tag`. Tags resolve against the embedded
/// `worldgen/biome` tag table at parse time, like `BlockSet`'s block tags; this
/// parser has no datapack overlay.
fn parse_biome_set(v: &Value) -> Vec<u16> {
    let entries: Vec<&str> = match v {
        Value::String(s) => vec![s.as_str()],
        Value::Array(list) => list.iter().map(|e| e.as_str().unwrap()).collect(),
        other => panic!("biome set needs a string or array: {other}"),
    };
    let mut biomes = Vec::new();
    for entry in entries {
        if let Some(tag) = entry.strip_prefix('#') {
            let ids = mc_data::tags::get("minecraft:worldgen/biome", tag)
                .unwrap_or_else(|| panic!("unknown biome tag {entry}"));
            biomes.extend(ids.iter().map(|id| *id as u16));
        } else {
            biomes.push(crate::biome_source::biome_id_for(entry));
        }
    }
    biomes
}

/// `Vec3i.offsetCodec` (`Vec3i`): `[x, y, z]`, default `[0,0,0]`.
fn parse_offset(v: &Value) -> BlockPos {
    match v.get("offset").and_then(|o| o.as_array()) {
        Some(arr) => BlockPos::new(
            arr[0].as_i64().unwrap() as i32,
            arr[1].as_i64().unwrap() as i32,
            arr[2].as_i64().unwrap() as i32,
        ),
        None => BlockPos::ZERO,
    }
}

/// `Vec3i.offsetCodec` for `min`/`max` (`VolumeMatchPredicate`): a bare `[x, y, z]`.
fn parse_vec3i(v: &Value) -> BlockPos {
    let arr = v.as_array().unwrap_or_else(|| panic!("vec3i needs [x, y, z]: {v}"));
    BlockPos::new(
        arr[0].as_i64().unwrap() as i32,
        arr[1].as_i64().unwrap() as i32,
        arr[2].as_i64().unwrap() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature::{FluidState, HeightmapType};

    /// A level whose only readable property is the biome; `MatchingBiomes`
    /// reads nothing else.
    struct BiomeLevel(u16);

    impl FeatureLevel for BiomeLevel {
        fn get_block_state(&self, _pos: BlockPos) -> BlockState {
            unreachable!("matching_biomes reads no block state")
        }
        fn get_fluid_state(&self, _pos: BlockPos) -> FluidState {
            unreachable!("matching_biomes reads no fluid state")
        }
        fn set_block(&mut self, _pos: BlockPos, _state: BlockState, _flags: i32) -> bool {
            unreachable!("matching_biomes writes nothing")
        }
        fn ensure_can_write(&self, _pos: BlockPos) -> bool {
            unreachable!("matching_biomes writes nothing")
        }
        fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 {
            unreachable!("matching_biomes reads no heightmap")
        }
        fn min_y(&self) -> i32 {
            unreachable!("matching_biomes reads no height")
        }
        fn height(&self) -> i32 {
            unreachable!("matching_biomes reads no height")
        }
        fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {
            unreachable!("matching_biomes writes nothing")
        }
        fn get_biome(&self, _pos: BlockPos) -> u16 {
            self.0
        }
    }

    #[test]
    fn matching_biomes_tests_the_origin_biome() {
        let origin = BlockPos::new(0, 64, 0);
        let sulfur = crate::biome_source::biome_id_for("minecraft:sulfur_caves");
        let end = crate::biome_source::biome_id_for("minecraft:the_end");
        let by_id = BlockPredicate::parse(&serde_json::json!({
            "type": "minecraft:matching_biomes",
            "biomes": "minecraft:sulfur_caves"
        }));
        assert!(by_id.test(&BiomeLevel(sulfur), origin));
        assert!(!by_id.test(&BiomeLevel(end), origin));
        let by_tag = BlockPredicate::parse(&serde_json::json!({
            "type": "minecraft:matching_biomes",
            "biomes": ["#minecraft:is_overworld"]
        }));
        assert!(by_tag.test(&BiomeLevel(sulfur), origin));
        assert!(!by_tag.test(&BiomeLevel(end), origin));
    }
}
