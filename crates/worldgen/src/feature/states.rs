//! `world/level/levelgen/feature/stateproviders/**` ports
//! (`BlockStateProvider`, `BlockStateProviderType`).

use mc_data::block::{Block, BlockState};
use mc_data::math::BlockPos;
use serde_json::Value;

use crate::feature::blocks::{set_prop, state_from_json};
use crate::feature::predicates::BlockPredicate;
use crate::feature::providers::{parse_weighted_list, IntProvider, WeightedList};
use crate::feature::{Axis, FeatureLevel, PosExt, Rng};
use crate::synth263::{NoiseParameters, NoiseStack, NormalNoise};

/// `BlockStateProvider` (`BlockStateProvider`).
#[derive(Clone, Debug)]
pub enum BlockStateProvider {
    /// `SimpleStateProvider` (`SimpleStateProvider`).
    Simple(BlockState),
    /// `WeightedStateProvider` (`WeightedStateProvider`).
    Weighted(WeightedList<BlockState>),
    /// `RandomizedIntStateProvider` (`RandomizedIntStateProvider`).
    RandomizedInt {
        source: Box<BlockStateProvider>,
        property: String,
        values: IntProvider,
    },
    /// 26.3 `RotatedBlockProvider` (`RotatedBlockProvider`): wraps
    /// another provider and sets `axis`, `facing` and (when horizontal)
    /// `horizontal_facing` on whatever it returns. 26.2's version took a bare
    /// block, so `block` is that legacy form.
    Rotated {
        state: Box<BlockStateProvider>,
        direction: Option<crate::feature::Direction>,
        /// The 26.2 `{"state":{"Name":...}}` form.
        legacy_block: Option<Block>,
    },
    /// `NoiseProvider` (`NoiseProvider`).
    Noise {
        base: NoiseBased,
        states: Vec<BlockState>,
    },
    /// `NoiseThresholdProvider` (`NoiseThresholdProvider`).
    NoiseThreshold {
        base: NoiseBased,
        threshold: f32,
        high_chance: f32,
        default_state: BlockState,
        low_states: Vec<BlockState>,
        high_states: Vec<BlockState>,
    },
    /// `DualNoiseProvider` (`DualNoiseProvider`).
    DualNoise {
        base: NoiseBased,
        states: Vec<BlockState>,
        variety_min: i32,
        variety_max: i32,
        slow_noise: NoiseStack,
        slow_scale: f32,
    },
    /// `RandomBlockProvider` (`RandomBlockProvider`): a uniform pick
    /// from a `HolderSet<Block>`; every entry is that block's default state.
    RandomBlock(crate::feature::blocks::BlockSet),
    /// `RuleBasedStateProvider` (`RuleBasedStateProvider`).
    RuleBased {
        fallback: Option<Box<BlockStateProvider>>,
        rules: Vec<(BlockPredicate, BlockStateProvider)>,
    },
}

/// `NoiseBasedStateProvider` fields (`NoiseBasedStateProvider`).
#[derive(Clone, Debug)]
pub struct NoiseBased {
    /// `scale` (`NoiseBasedStateProvider`).
    pub scale: f32,
    /// `NoiseBasedStateProvider.noise` (`NoiseBasedStateProvider`): the 26.3 `Noise`
    /// `parameters.create(new WorldgenRandom(new LegacyRandomSource(seed)))`.
    pub noise: NoiseStack,
}

impl NoiseBased {
    /// `NoiseBasedStateProvider.getNoiseValue` (`NoiseBasedStateProvider`).
    pub fn get_noise_value(&self, pos: BlockPos, scale: f64) -> f32 {
        self.noise.get(pos.x as f64 * scale, pos.y as f64 * scale, pos.z as f64 * scale)
    }
}

impl BlockStateProvider {
    /// `BlockStateProvider.getState` (`BlockStateProvider`).
    pub fn get_state(
        &self,
        level: &dyn FeatureLevel,
        random: &mut dyn Rng,
        pos: BlockPos,
    ) -> BlockState {
        match self.get_optional_state(level, random, pos) {
            Some(state) => state,
            None => level.get_block_state(pos),
        }
    }

    /// `BlockStateProvider.getOptionalState` (`BlockStateProvider`).
    pub fn get_optional_state(
        &self,
        level: &dyn FeatureLevel,
        random: &mut dyn Rng,
        pos: BlockPos,
    ) -> Option<BlockState> {
        match self {
            BlockStateProvider::Simple(state) => Some(*state),
            // `WeightedStateProvider.getState` (`WeightedStateProvider`).
            BlockStateProvider::Weighted(list) => Some(*list.get_random(random)),
            // `RandomizedIntStateProvider.getState` (`RandomizedIntStateProvider`):
            // `unmodifiedState.setValue(this.property, this.values.sample(random))`
            // — the sampled integer IS the property value; the possible-value
            // collection is only the constructor's range check
            // (`RandomizedIntStateProvider`), never an index.
            BlockStateProvider::RandomizedInt {
                source,
                property,
                values,
            } => {
                let unmodified = source.get_state(level, random, pos);
                let Some(possible) = int_property(unmodified, property) else {
                    return Some(unmodified);
                };
                let sampled = values.sample(random);
                if !possible.contains(&sampled) {
                    // `StateHolder.setValue` throws `IllegalArgumentException`
                    // for a value the property does not allow.
                    panic!("randomized_int_state_provider value {sampled} outside {property}");
                }
                Some(set_prop(unmodified, property, &sampled.to_string()))
            }
            // `RandomBlockProvider.getOptionalState` (`RandomBlockProvider`):
            // `HolderSet.getRandomElement(random)` → that block's default state,
            // or `None` when the set is empty.
            BlockStateProvider::RandomBlock(set) => {
                set.get_random_element(random).map(Block::default_state)
            }
            // `RotatedBlockProvider.getState` (`RotatedBlockProvider`).
            BlockStateProvider::Rotated {
                state,
                direction,
                legacy_block,
            } => {
                if let Some(block) = legacy_block {
                    let axis = Axis::get_random(random);
                    return Some(set_prop(block.default_state(), "axis", axis.name()));
                }
                let direction =
                    direction.unwrap_or_else(|| crate::feature::Direction::get_random_maybe_vertical(random));
                let mut new_state = state.get_state(level, random, pos);
                // `trySetValue` leaves the state alone when the property is absent.
                if let Some(s) = new_state.with_property("axis", direction.axis().name()) {
                    new_state = s;
                }
                if let Some(s) = new_state.with_property("facing", direction.name()) {
                    new_state = s;
                }
                if direction.is_horizontal() {
                    if let Some(s) = new_state.with_property("horizontal_facing", direction.name()) {
                        new_state = s;
                    }
                }
                Some(new_state)
            }
            // `NoiseProvider.getState` (`NoiseProvider`).
            BlockStateProvider::Noise { base, states } => {
                Some(get_random_state(base, states, pos))
            }
            // `NoiseThresholdProvider.getState` (`NoiseThresholdProvider`).
            BlockStateProvider::NoiseThreshold {
                base,
                threshold,
                high_chance,
                default_state,
                low_states,
                high_states,
            } => {
                let local_value = base.get_noise_value(pos, base.scale as f64) as f64;
                if local_value < *threshold as f64 {
                    // `Util.getRandom(lowStates, random)` (`Util`).
                    Some(low_states[random.next_int_bound(low_states.len() as i32) as usize])
                } else if random.next_float() < *high_chance {
                    Some(high_states[random.next_int_bound(high_states.len() as i32) as usize])
                } else {
                    Some(*default_state)
                }
            }
            // `DualNoiseProvider.getState` (`DualNoiseProvider`).
            BlockStateProvider::DualNoise {
                base,
                states,
                variety_min,
                variety_max,
                slow_noise,
                slow_scale,
            } => {
                let variety_noise = get_slow_noise_value(slow_noise, *slow_scale, pos);
                // `Mth.clampedMap(varietyNoise, -1.0, 1.0, minInclusive, maxInclusive + 1)`
                // (`DualNoiseProvider`, `Mth`).
                let local_variety = crate::mth::clamped_map(
                    variety_noise as f64,
                    -1.0,
                    1.0,
                    *variety_min as f64,
                    (*variety_max + 1) as f64,
                ) as i32;
                let mut possible = Vec::with_capacity(local_variety.max(0) as usize);
                for i in 0..local_variety {
                    let offset = pos.offset(i * 54545, 0, i * 34234);
                    possible.push(state_for_noise(states, get_slow_noise_value(slow_noise, *slow_scale, offset)));
                }
                Some(get_random_state(base, &possible, pos))
            }
            // `RuleBasedStateProvider.getOptionalState` (`RuleBasedStateProvider`).
            BlockStateProvider::RuleBased { fallback, rules } => {
                for (predicate, then) in rules {
                    if predicate.test(level, pos) {
                        return then.get_optional_state(level, random, pos);
                    }
                }
                match fallback {
                    Some(provider) => provider.get_optional_state(level, random, pos),
                    None => None,
                }
            }
        }
    }

    /// `BlockStateProvider.CODEC` dispatch (`BlockStateProvider`).
    pub fn parse(v: &Value) -> BlockStateProvider {
        // `BlockStateProvider.STATE_OR_PROVIDER_CODEC` (`BlockStateProvider`):
        // a bare block state is an alternative to a typed provider, which is
        // how 26.3's tree/feature documents usually spell `trunk_provider`,
        // `foliage_provider` and `below_trunk_provider`.
        // A bare string names a `worldgen/block_state_provider` document
        // (`BlockStateProvider.CODEC`'s holder form,
        // `BlockStateProvider`), e.g. `minecraft:soil_beneath_tree`.
        if let Some(id) = v.as_str() {
            let text = crate::feature::registry::block_state_provider_json(id)
                .unwrap_or_else(|| panic!("missing block_state_provider {id}"));
            let doc: serde_json::Value =
                serde_json::from_str(text).unwrap_or_else(|e| panic!("{id}: {e}"));
            return Self::parse(&doc);
        }
        let Some(ty) = v["type"].as_str() else {
            return BlockStateProvider::Simple(state_from_json(v));
        };
        // 26.3 registers the providers under shorter names (`BlockStateProvider
        // Types`): `weighted`, `noise`, `noise_threshold`, `dual_noise`,
        // `simple`, `randomized_int`, `rotated_block`. The 26.2 `*_provider`
        // spellings are kept because datapacks still use them.
        // `ResourceLocation` codec default: a bare type is `minecraft:<type>`.
        let normalized;
        let ty = if ty.contains(':') {
            ty
        } else {
            normalized = format!("minecraft:{ty}");
            normalized.as_str()
        };
        match ty {
            "minecraft:simple_state_provider" | "minecraft:simple" => {
                BlockStateProvider::Simple(state_from_json(&v["state"]))
            }
            "minecraft:weighted_state_provider" | "minecraft:weighted" => {
                BlockStateProvider::Weighted(parse_weighted_list(&v["entries"], state_from_json))
            }
            "minecraft:randomized_int_state_provider" | "minecraft:randomized_int" => BlockStateProvider::RandomizedInt {
                source: Box::new(BlockStateProvider::parse(&v["source"])),
                property: v["property"].as_str().unwrap().to_string(),
                values: IntProvider::parse(&v["values"]),
            },
            "minecraft:rotated_block_provider" | "minecraft:rotated_block" | "minecraft:rotated" => {
                // 26.3: `{"state": <provider>, "direction": <optional>}`. The
                // 26.2 form carried a block under `state.Name`.
                if let Some(name) = v["state"]["Name"].as_str() {
                    BlockStateProvider::Rotated {
                        state: Box::new(BlockStateProvider::Simple(crate::feature::blocks::default_state(name))),
                        direction: None,
                        legacy_block: Some(
                            Block::from_name(name).unwrap_or_else(|| panic!("unknown block {name}")),
                        ),
                    }
                } else {
                    BlockStateProvider::Rotated {
                        state: Box::new(BlockStateProvider::parse(&v["state"])),
                        direction: v["direction"]
                            .as_str()
                            .map(|d| crate::feature::Direction::parse(d)),
                        legacy_block: None,
                    }
                }
            }
            "minecraft:noise_provider" | "minecraft:noise" => BlockStateProvider::Noise {
                base: parse_noise_based(v),
                states: v["states"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(state_from_json)
                    .collect(),
            },
            "minecraft:noise_threshold_provider" | "minecraft:noise_threshold" => BlockStateProvider::NoiseThreshold {
                base: parse_noise_based(v),
                threshold: v["threshold"].as_f64().unwrap() as f32,
                high_chance: v["high_chance"].as_f64().unwrap() as f32,
                default_state: state_from_json(&v["default_state"]),
                low_states: v["low_states"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(state_from_json)
                    .collect(),
                high_states: v["high_states"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(state_from_json)
                    .collect(),
            },
            "minecraft:dual_noise_provider" | "minecraft:dual_noise" => {
                // `InclusiveRange.codec` encodes `variety` as a scalar, a
                // `[min, max]` list or a `{min_inclusive, max_inclusive}`
                // object (`InclusiveRange`).
                let (variety_min, variety_max) =
                    crate::feature::providers::inclusive_range_i32(&v["variety"])
                        .unwrap_or_else(|| panic!("dual_noise_provider variety: {v}"));
                BlockStateProvider::DualNoise {
                    base: parse_noise_based(v),
                    states: v["states"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(state_from_json)
                        .collect(),
                    variety_min,
                    variety_max,
                    slow_noise: NormalNoise::new(NoiseParameters::from_json(&v["slow_noise"]))
                        .create(&mut mc_random::RandomSource::create(v["seed"].as_i64().unwrap())),
                    slow_scale: v["slow_scale"].as_f64().unwrap() as f32,
                }
            }
            "minecraft:random_block" | "minecraft:random_block_provider" => {
                BlockStateProvider::RandomBlock(crate::feature::blocks::BlockSet::parse(&v["blocks"]))
            }
            "minecraft:rule_based_state_provider" | "minecraft:rule_based" => BlockStateProvider::RuleBased {
                fallback: v
                    .get("fallback")
                    .map(|f| Box::new(BlockStateProvider::parse(f))),
                rules: v["rules"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| {
                        (
                            BlockPredicate::parse(&r["if_true"]),
                            BlockStateProvider::parse(&r["then"]),
                        )
                    })
                    .collect(),
            },
            other => panic!("unimplemented state_provider {other}"),
        }
    }

    /// `BlockStateProvider.simple(state)` (`BlockStateProvider`).
    pub fn simple(state: BlockState) -> BlockStateProvider {
        BlockStateProvider::Simple(state)
    }
}

/// `NoiseBasedStateProvider.noiseCodec` (`NoiseBasedStateProvider`):
/// inline `NoiseParameters` + `scale`, with the `NormalNoise` built from a
/// `LegacyRandomSource(seed)` (`NoiseBasedStateProvider`) — for a
/// legacy source `WorldgenRandom.next(bits)` delegates unchanged, so the
/// plain `LegacyRandomSource` consumes the same values.
fn parse_noise_based(v: &Value) -> NoiseBased {
    NoiseBased {
        scale: v["scale"].as_f64().unwrap() as f32,
        noise: NormalNoise::new(NoiseParameters::from_json(&v["noise"]))
            .create(&mut mc_random::RandomSource::create(v["seed"].as_i64().unwrap())),
    }
}

/// `NoiseProvider.getRandomState(states, pos, scale)`
/// (`NoiseProvider`): `clamp((1 + noise) / 2, 0, 0.9999)` indexes
/// the state list.
fn get_random_state(base: &NoiseBased, states: &[BlockState], pos: BlockPos) -> BlockState {
    state_for_noise(states, base.get_noise_value(pos, base.scale as f64))
}

/// `NoiseProvider.getRandomState(states, noiseValue)` (`NoiseProvider`): the float
/// `Mth.clamp((1 + noise) / 2, 0, 0.9999)` scales to the state index.
fn state_for_noise(states: &[BlockState], noise: f32) -> BlockState {
    let placement_value = ((1.0f32 + noise) / 2.0f32).clamp(0.0, 0.9999);
    states[(placement_value * states.len() as f32) as usize]
}

/// `DualNoiseProvider.getSlowNoiseValue` (`DualNoiseProvider`): `pos.getX() * slowScale`
/// is an int times a float, so it is computed in float before the call widens it to double.
fn get_slow_noise_value(slow_noise: &NoiseStack, slow_scale: f32, pos: BlockPos) -> f32 {
    slow_noise.get(
        (pos.x as f32 * slow_scale) as f64,
        (pos.y as f32 * slow_scale) as f64,
        (pos.z as f32 * slow_scale) as f64,
    )
}

/// `RandomizedIntStateProvider.findProperty`
/// (`RandomizedIntStateProvider`): the state's `IntegerProperty`
/// values, when the property exists and is integral (`Block.getStateDefinition`
/// property list from `mc-data`).
fn int_property(state: BlockState, name: &str) -> Option<Vec<i32>> {
    let record = state.block().record();
    let index = record.property_keys.iter().position(|key| *key == name)?;
    let mut values = Vec::with_capacity(record.property_values[index].len());
    for raw in record.property_values[index] {
        values.push(raw.parse::<i32>().ok()?);
    }
    Some(values)
}

#[cfg(test)]
mod randomized_int_tests {
    use super::*;
    use crate::feature::blocks::block;
    use crate::feature::{FluidState, HeightmapType};

    /// A level that has no state to read: the provider under test only sees
    /// its own `source`.
    struct NoLevel;

    impl FeatureLevel for NoLevel {
        fn get_block_state(&self, _pos: BlockPos) -> BlockState {
            unreachable!("a simple source reads no level state")
        }
        fn get_fluid_state(&self, _pos: BlockPos) -> FluidState {
            unreachable!("state providers read no fluid state")
        }
        fn set_block(&mut self, _pos: BlockPos, _state: BlockState, _flags: i32) -> bool {
            unreachable!("state providers write nothing")
        }
        fn ensure_can_write(&self, _pos: BlockPos) -> bool {
            unreachable!("state providers write nothing")
        }
        fn get_height(&mut self, _map: HeightmapType, _x: i32, _z: i32) -> i32 {
            unreachable!("state providers read no heightmap")
        }
        fn min_y(&self) -> i32 {
            -64
        }
        fn height(&self) -> i32 {
            384
        }
        fn mark_pos_for_post_processing(&mut self, _pos: BlockPos) {}
        fn get_biome(&self, _pos: BlockPos) -> u16 {
            unreachable!("state providers read no biome")
        }
    }

    /// `RandomizedIntStateProvider.getState` (`RandomizedIntStateProvider`)
    /// sets `this.property` to the SAMPLED VALUE, not to
    /// `property.getPossibleValues()[sample]`. `oak_leaves`' `distance` is a
    /// 1..=7 property (`minecraft:oak_leaves` property table), so the two
    /// differ on every draw: indexing returned `sample + 1`-th value and
    /// shifted the whole leaf-distance family by one. The provider below
    /// samples a constant of 1, which must land on `distance=1`, and 7, which
    /// must land on `distance=7`.
    #[test]
    fn randomized_int_sets_the_sampled_value_not_the_indexed_one() {
        let oak_leaves = block("minecraft:oak_leaves");
        let level = NoLevel;
        for sample in [1, 3, 7] {
            let provider = BlockStateProvider::RandomizedInt {
                source: Box::new(BlockStateProvider::Simple(oak_leaves)),
                property: "distance".to_string(),
                values: IntProvider::Constant(sample),
            };
            let mut random = mc_random::RandomSource::create(0);
            let state = provider.get_state(&level, &mut random, BlockPos::new(0, 64, 0));
            assert_eq!(
                state.property("distance"),
                Some(sample.to_string().as_str()),
                "constant sample {sample} must become distance={sample}"
            );
        }
    }

    /// A value outside the property's possible set is `StateHolder.setValue`'s
    /// `IllegalArgumentException` (`RandomizedIntStateProvider`), and
    /// the constructor's own range check refuses to build one.
    #[test]
    #[should_panic(expected = "randomized_int_state_provider value 0 outside distance")]
    fn randomized_int_rejects_a_value_the_property_lacks() {
        let provider = BlockStateProvider::RandomizedInt {
            source: Box::new(BlockStateProvider::Simple(block("minecraft:oak_leaves"))),
            property: "distance".to_string(),
            values: IntProvider::Constant(0),
        };
        let mut random = mc_random::RandomSource::create(0);
        let _ = provider.get_state(&NoLevel, &mut random, BlockPos::new(0, 64, 0));
    }
}
