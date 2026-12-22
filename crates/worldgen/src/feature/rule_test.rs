//! RuleTest ports — the
//! `RuleTest` predicate used by `OreConfiguration.targets[].target`.
//!
//! 26.2 adds `RuleTest.testAgainstWorldState(LevelReader, BlockPos, RandomSource)`
//! the default delegates to
//! `test(level.getBlockState(pos), random)` and only `AlwaysTrueTest`
//! overrides it (constant `true`), so for every rule the port models the
//! world-state hook is behaviour-identical.

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use serde_json::Value;

/// Precompiled block-tag membership table (zero per-block allocation or string lookup).
#[derive(Clone, Debug)]
pub enum TagBlocks {
    Small { ids: [u16; 8], len: u8 },
    Bitset(Box<[u64]>),
}

impl TagBlocks {
    pub fn from_tag(tag: &str) -> Self {
        let mut small = [0u16; 8];
        let mut count = 0usize;
        let mut overflow = false;
        let mut bits: Vec<u64> = Vec::new();
        for id in 0..mc_data::block::block_count() as u16 {
            if Block(id).is_in_tag(tag) {
                if !overflow {
                    if count < 8 {
                        small[count] = id;
                        count += 1;
                    } else {
                        overflow = true;
                        bits.resize((mc_data::block::block_count() + 63) >> 6, 0);
                        for &prev in &small[..count] {
                            bits[(prev as usize) >> 6] |= 1u64 << (prev & 63);
                        }
                        bits[(id as usize) >> 6] |= 1u64 << (id & 63);
                    }
                } else {
                    bits[(id as usize) >> 6] |= 1u64 << (id & 63);
                }
            }
        }
        if overflow {
            TagBlocks::Bitset(bits.into_boxed_slice())
        } else {
            TagBlocks::Small { ids: small, len: count as u8 }
        }
    }

    #[inline(always)]
    pub fn contains(&self, block: Block) -> bool {
        let id = block.0;
        match self {
            TagBlocks::Small { ids, len } => ids[..*len as usize].contains(&id),
            TagBlocks::Bitset(bits) => {
                let w = (id as usize) >> 6;
                w < bits.len() && (bits[w] & (1u64 << (id & 63))) != 0
            }
        }
    }
}
use crate::feature::Rng;

/// `RuleTest`.
#[derive(Clone, Debug)]
pub enum RuleTest {
    /// `AlwaysTrueTest`.
    AlwaysTrue,
    /// `BlockMatchTest`.
    BlockMatch(Block),
    /// `BlockStateMatchTest`.
    BlockStateMatch(BlockState),
    /// `TagMatchTest`.
    TagMatch(TagBlocks),
    /// `RandomBlockMatchTest`.
    RandomBlockMatch { block: Block, probability: f32 },
    /// `RandomBlockStateMatchTest`.
    RandomBlockStateMatch { state: BlockState, probability: f32 },
    /// `AnyOfRuleTest`, new in 26.3.
    AnyOf(Vec<RuleTest>),
    /// `AllOfRuleTest`, new in 26.3.
    AllOf(Vec<RuleTest>),
    /// `HeightMatchTest`: a y-range test on the
    /// position, new in 26.3.
    HeightMatch {
        min_inclusive: i32,
        max_inclusive: i32,
    },
    /// `NotRuleTest`: the negation of `rule`.
    Not(Box<RuleTest>),
}

impl RuleTest {
    /// True iff `test_at` never consumes `random` (safe to memoize by `(BlockState, y)`).
    pub fn is_deterministic(&self) -> bool {
        match self {
            RuleTest::AlwaysTrue
            | RuleTest::BlockMatch(_)
            | RuleTest::BlockStateMatch(_)
            | RuleTest::TagMatch(_)
            | RuleTest::HeightMatch { .. } => true,
            RuleTest::RandomBlockMatch { .. } | RuleTest::RandomBlockStateMatch { .. } => false,
            RuleTest::AnyOf(rules) | RuleTest::AllOf(rules) => {
                rules.iter().all(RuleTest::is_deterministic)
            }
            RuleTest::Not(rule) => rule.is_deterministic(),
        }
    }

    /// True iff `test_at` does not inspect `pos.y` (no `HeightMatch` inside).
    pub fn is_y_independent(&self) -> bool {
        match self {
            RuleTest::AlwaysTrue
            | RuleTest::BlockMatch(_)
            | RuleTest::BlockStateMatch(_)
            | RuleTest::TagMatch(_)
            | RuleTest::RandomBlockMatch { .. }
            | RuleTest::RandomBlockStateMatch { .. } => true,
            RuleTest::HeightMatch { .. } => false,
            RuleTest::AnyOf(rules) | RuleTest::AllOf(rules) => {
                rules.iter().all(RuleTest::is_y_independent)
            }
            RuleTest::Not(rule) => rule.is_y_independent(),
        }
    }

    /// True iff `test_at(BlockState::AIR, pos, random)` is guaranteed to return `false`
    /// for every `pos` without consuming any RNG draws (`EG3` all-air section skip).
    pub fn is_deterministic_false_for_air(&self) -> bool {
        let air = BlockState::AIR;
        let air_block = air.block();
        match self {
            RuleTest::AlwaysTrue | RuleTest::HeightMatch { .. } => false,
            RuleTest::BlockMatch(block) => *block != air_block,
            RuleTest::BlockStateMatch(expected) => *expected != air,
            RuleTest::TagMatch(blocks) => !blocks.contains(air_block),
            RuleTest::RandomBlockMatch { block, .. } => *block != air_block,
            RuleTest::RandomBlockStateMatch { state, .. } => *state != air,
            RuleTest::AllOf(rules) => {
                // If any child before a non-deterministic child is guaranteed false on AIR,
                // short-circuit `all` returns false without drawing RNG.
                for r in rules {
                    if r.is_deterministic_false_for_air() {
                        return true;
                    }
                    if !r.is_deterministic() {
                        return false;
                    }
                }
                false
            }
            RuleTest::AnyOf(rules) => rules.iter().all(RuleTest::is_deterministic_false_for_air),
            RuleTest::Not(_) => false,
        }
    }

    /// `RuleTest.test(BlockState, BlockPos, RandomSource)`
    /// (26.3 signature).
    #[inline]
    pub fn test_at(&self, state: BlockState, pos: BlockPos, random: &mut dyn Rng) -> bool {
        match self {
            RuleTest::AlwaysTrue => true,
            RuleTest::BlockMatch(block) => state.block() == *block,
            // `AnyOfRuleTest.test`.
            RuleTest::AnyOf(rules) => rules.iter().any(|r| r.test_at(state, pos, random)),
            // `AllOfRuleTest.test`.
            RuleTest::AllOf(rules) => rules.iter().all(|r| r.test_at(state, pos, random)),
            // `NotRuleTest.test`.
            RuleTest::Not(rule) => !rule.test_at(state, pos, random),
            // `HeightMatchTest.test`.
            RuleTest::HeightMatch {
                min_inclusive,
                max_inclusive,
            } => *min_inclusive <= pos.y && pos.y <= *max_inclusive,
            RuleTest::BlockStateMatch(expected) => state == *expected,
            RuleTest::TagMatch(blocks) => blocks.contains(state.block()),
            RuleTest::RandomBlockMatch { block, probability } => {
                state.block() == *block && random.next_float() < *probability
            }
            RuleTest::RandomBlockStateMatch { state: expected, probability } => {
                state == *expected && random.next_float() < *probability
            }
        }
    }

    /// `RuleTest.CODEC` dispatch on `predicate_type`
    pub fn parse(v: &Value) -> RuleTest {
        match v["predicate_type"].as_str().unwrap() {
            "minecraft:always_true" => RuleTest::AlwaysTrue,
            "minecraft:block_match" => RuleTest::BlockMatch(
                Block::from_name(v["block"].as_str().unwrap())
                    .unwrap_or_else(|| panic!("unknown block {}", v["block"])),
            ),
            "minecraft:blockstate_match" => RuleTest::BlockStateMatch(
                crate::feature::blocks::state_from_json(&v["block_state"]),
            ),
            "minecraft:tag_match" => {
                RuleTest::TagMatch(TagBlocks::from_tag(v["tag"].as_str().unwrap()))
            }
            "minecraft:random_block_match" => RuleTest::RandomBlockMatch {
                block: Block::from_name(v["block"].as_str().unwrap())
                    .unwrap_or_else(|| panic!("unknown block {}", v["block"])),
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            // `NotRuleTest.CODEC`.
            "minecraft:not" => RuleTest::Not(Box::new(RuleTest::parse(&v["rule"]))),
            // `HeightMatchTest.CODEC`.
            "minecraft:height_match" => RuleTest::HeightMatch {
                min_inclusive: v["min_inclusive"].as_i64().unwrap_or(i32::MIN as i64) as i32,
                max_inclusive: v["max_inclusive"].as_i64().unwrap_or(i32::MAX as i64) as i32,
            },
            // `AllOfRuleTest.CODEC`.
            "minecraft:all_of" => RuleTest::AllOf(
                v["rules"]
                    .as_array()
                    .unwrap_or_else(|| panic!("all_of without rules: {v}"))
                    .iter()
                    .map(RuleTest::parse)
                    .collect(),
            ),
            // `AnyOfRuleTest.CODEC`.
            "minecraft:any_of" => RuleTest::AnyOf(
                v["rules"]
                    .as_array()
                    .unwrap_or_else(|| panic!("any_of without rules: {v}"))
                    .iter()
                    .map(RuleTest::parse)
                    .collect(),
            ),
            "minecraft:random_blockstate_match" => RuleTest::RandomBlockStateMatch {
                state: crate::feature::blocks::state_from_json(&v["block_state"]),
                probability: v["probability"].as_f64().unwrap() as f32,
            },
            other => panic!("unimplemented rule_test {other}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_random::RandomSource;

    /// `HeightMatchTest.test` reads `pos.getY()`. `ore_iron.json` and
    /// the other 26.3 ore targets gate on `height_match`, so an ore or replace-block target must be
    /// tested at its own position, never at y=0.
    #[test]
    fn height_match_reads_the_tested_position() {
        let rule = RuleTest::parse(&serde_json::json!({
            "predicate_type": "minecraft:height_match",
            "min_inclusive": -2032,
            "max_inclusive": 8,
        }));
        let mut random = RandomSource::create(0);
        let state = BlockState::AIR;
        assert!(rule.test_at(state, BlockPos::new(0, 8, 0), &mut random));
        assert!(rule.test_at(state, BlockPos::new(0, -2032, 0), &mut random));
        assert!(!rule.test_at(state, BlockPos::new(0, 9, 0), &mut random));
        assert!(!rule.test_at(state, BlockPos::new(0, -2033, 0), &mut random));
    }
}
