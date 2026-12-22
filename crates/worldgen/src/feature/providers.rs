//! `util/valueproviders/**`, **` and
//! `VerticalAnchor` ports.
//!
//! `carver.rs` carries a reduced `FloatProvider`/`HeightProvider`/
//! `VerticalAnchor` pair whose parsing is private and whose variant set only
//! covers `configured_carver` JSON; the placement and `configured_feature`
//! data uses the full set (`trapezoid`, `biased_to_bottom`,
//! `very_biased_to_bottom`, `weighted_list`, `clamped`, `clamped_normal`), so
//! this module owns the complete port and the carver copy stays untouched.

use serde_json::Value;

use crate::feature::{random_between_inclusive, Rng};

/// `DimensionType.MIN_Y` / `MAX_Y`, the `Codec.intRange` bounds every
/// `VerticalAnchor` field carries (62-64,83-85,104-106`).
pub const ANCHOR_MIN_Y: i64 = -2032;
pub const ANCHOR_MAX_Y: i64 = 2031;

// ---------------------------------------------------------------------------
// VerticalAnchor
// ---------------------------------------------------------------------------

/// `VerticalAnchor`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerticalAnchor {
    /// `VerticalAnchor.Absolute`.
    Absolute(i32),
    /// `VerticalAnchor.AboveBottom`.
    AboveBottom(i32),
    /// `VerticalAnchor.BelowTop`.
    BelowTop(i32),
    /// `VerticalAnchor.RelativeToSeaLevel`.
    RelativeToSeaLevel(i32),
}

impl VerticalAnchor {
    /// `VerticalAnchor.resolveY(WorldGenerationContext)`
    /// (89-91,118-126`): the sea level is
    /// `WorldGenerationContext.seaLevel()`.
    #[inline]
    pub fn resolve_y(self, min_gen_y: i32, gen_depth: i32, sea_level: i32) -> i32 {
        match self {
            VerticalAnchor::Absolute(y) => y,
            VerticalAnchor::AboveBottom(offset) => min_gen_y + offset,
            VerticalAnchor::BelowTop(offset) => gen_depth - 1 + min_gen_y - offset,
            VerticalAnchor::RelativeToSeaLevel(offset) => sea_level + offset,
        }
    }

    /// `VerticalAnchor.CODEC`: an object with
    /// exactly one of `absolute` / `above_bottom` / `below_top`
    /// `relative_to_sea_level`, each a `Codec.intRange(MIN_Y, MAX_Y)` value
    /// (62-64,83-85,104-106`).
    ///
    /// A datapack document is user data: an unknown anchor shape is reported,
    /// never panicked (`RegistryDataLoader` rejects the element).
    pub fn parse(v: &Value) -> Result<VerticalAnchor, String> {
        for (key, wrap) in [
            ("absolute", Self::Absolute as fn(i32) -> VerticalAnchor),
            ("above_bottom", Self::AboveBottom),
            ("below_top", Self::BelowTop),
            ("relative_to_sea_level", Self::RelativeToSeaLevel),
        ] {
            if let Some(value) = v.get(key) {
                let Some(offset) = value.as_i64() else {
                    return Err(format!("vertical anchor `{key}`: expected an integer, got {value}"));
                };
                if !(ANCHOR_MIN_Y..=ANCHOR_MAX_Y).contains(&offset) {
                    return Err(format!(
                        "vertical anchor `{key}`: {offset} is outside {ANCHOR_MIN_Y}..={ANCHOR_MAX_Y} \
                         (`Codec.intRange(DimensionType.MIN_Y, DimensionType.MAX_Y)`)"
                    ));
                }
                return Ok(wrap(offset as i32));
            }
        }
        Err(format!(
            "bad vertical anchor {v}: expected one of `absolute` / `above_bottom` / `below_top` \
             / `relative_to_sea_level` (`VerticalAnchor.CODEC`)"
        ))
    }
}

// ---------------------------------------------------------------------------
// IntProvider
// ---------------------------------------------------------------------------

/// `IntProvider`.
#[derive(Clone, Debug)]
pub enum IntProvider {
    /// `ConstantInt`.
    Constant(i32),
    /// `UniformInt`.
    Uniform { min: i32, max: i32 },
    /// `BiasedToBottomInt`.
    BiasedToBottom { min: i32, max: i32 },
    /// `ClampedInt`.
    Clamped {
        source: Box<IntProvider>,
        min: i32,
        max: i32,
    },
    /// `WeightedListInt`.
    WeightedList(WeightedList<IntProvider>),
    /// `ClampedNormalInt`.
    ClampedNormal {
        mean: f32,
        deviation: f32,
        min: i32,
        max: i32,
    },
    /// `TrapezoidInt`.
    Trapezoid { min: i32, max: i32, plateau: i32 },
}

impl IntProvider {
    /// `IntProvider.sample`.
    pub fn sample(&self, random: &mut dyn Rng) -> i32 {
        match self {
            IntProvider::Constant(v) => *v,
            // `Mth.randomBetweenInclusive`.
            IntProvider::Uniform { min, max } => random_between_inclusive(random, *min, *max),
            // `BiasedToBottomInt.sample`.
            IntProvider::BiasedToBottom { min, max } => {
                let bound = random.next_int_bound(max - min + 1);
                min + random.next_int_bound(bound + 1)
            }
            // `ClampedInt.sample`.
            IntProvider::Clamped { source, min, max } => {
                let v = source.sample(random);
                // `Mth.clamp(int,int,int)` = `Math.max(min, Math.min(max, value))`
                // no panic when min > max.
                (*min).max((*max).min(v))
            }
            // `WeightedListInt.sample`.
            IntProvider::WeightedList(list) => list.get_random(random).sample(random),
            // `ClampedNormalInt.sample`:
            // `(int)Mth.clamp(Mth.normal(random, mean, deviation), min, max)`
            // all in float space, `Mth.clamp(float,float,float)` is
            // `Math.max(min, Math.min(max, value))`.
            IntProvider::ClampedNormal {
                mean,
                deviation,
                min,
                max,
            } => {
                let value = crate::feature::normal(random, *mean, *deviation);
                (*min as f32).max((*max as f32).min(value)) as i32
            }
            // `TrapezoidInt.sample`.
            IntProvider::Trapezoid { min, max, plateau } => {
                if *plateau == 0 && *max == -*min {
                    let a = random.next_int_bound(max + 1);
                    let b = random.next_int_bound(max + 1);
                    return a - b;
                }
                let range = max - min;
                if *plateau == range {
                    return random_between_inclusive(random, *min, *max);
                }
                let plateau_start = (range - plateau) / 2;
                let plateau_end = range - plateau_start;
                min + random_between_inclusive(random, 0, plateau_end)
                    + random_between_inclusive(random, 0, plateau_start)
            }
        }
    }

    /// `IntProvider.minInclusive`.
    pub fn min_inclusive(&self) -> i32 {
        match self {
            IntProvider::Constant(v) => *v,
            IntProvider::Uniform { min, .. }
            | IntProvider::BiasedToBottom { min, .. }
            | IntProvider::Trapezoid { min, .. } => *min,
            IntProvider::Clamped { source, min, .. } => (*min).max(source.min_inclusive()),
            IntProvider::WeightedList(list) => {
                list.entries.iter().map(|(p, _)| p.min_inclusive()).min().unwrap()
            }
            IntProvider::ClampedNormal { min, .. } => *min,
        }
    }

    /// `IntProvider.maxInclusive`.
    pub fn max_inclusive(&self) -> i32 {
        match self {
            IntProvider::Constant(v) => *v,
            IntProvider::Uniform { max, .. }
            | IntProvider::BiasedToBottom { max, .. }
            | IntProvider::Trapezoid { max, .. } => *max,
            IntProvider::Clamped { source, max, .. } => (*max).min(source.max_inclusive()),
            IntProvider::WeightedList(list) => {
                list.entries.iter().map(|(p, _)| p.max_inclusive()).max().unwrap()
            }
            IntProvider::ClampedNormal { max, .. } => *max,
        }
    }

    /// `IntProviders.CODEC`: a bare int is a
    /// `ConstantInt`, otherwise dispatch on `type`.
    pub fn parse(v: &Value) -> IntProvider {
        if let Some(i) = v.as_i64() {
            return IntProvider::Constant(i as i32);
        }
        let ty = provider_type(v, "minecraft:constant");
        match ty.as_str() {
            "minecraft:constant" => IntProvider::Constant(v["value"].as_i64().unwrap() as i32),
            "minecraft:uniform" => IntProvider::Uniform {
                min: v["min_inclusive"].as_i64().unwrap() as i32,
                max: v["max_inclusive"].as_i64().unwrap() as i32,
            },
            "minecraft:biased_to_bottom" => IntProvider::BiasedToBottom {
                min: v["min_inclusive"].as_i64().unwrap() as i32,
                max: v["max_inclusive"].as_i64().unwrap() as i32,
            },
            "minecraft:clamped" => IntProvider::Clamped {
                source: Box::new(IntProvider::parse(&v["source"])),
                min: v["min_inclusive"].as_i64().unwrap() as i32,
                max: v["max_inclusive"].as_i64().unwrap() as i32,
            },
            "minecraft:weighted_list" => {
                IntProvider::WeightedList(parse_weighted_list(&v["distribution"], IntProvider::parse))
            }
            "minecraft:clamped_normal" => IntProvider::ClampedNormal {
                mean: v["mean"].as_f64().unwrap() as f32,
                deviation: v["deviation"].as_f64().unwrap() as f32,
                min: v["min_inclusive"].as_i64().unwrap() as i32,
                max: v["max_inclusive"].as_i64().unwrap() as i32,
            },
            "minecraft:trapezoid" => IntProvider::Trapezoid {
                min: v["min"].as_i64().unwrap() as i32,
                max: v["max"].as_i64().unwrap() as i32,
                plateau: v["plateau"].as_i64().unwrap() as i32,
            },
            other => panic!("unimplemented int_provider {other}"),
        }
    }

    /// `ConstantInt.of(value)`.
    pub fn constant(value: i32) -> IntProvider {
        IntProvider::Constant(value)
    }
}

// ---------------------------------------------------------------------------
// FloatProvider
// ---------------------------------------------------------------------------

/// `FloatProviders`: a bare number is a
/// `ConstantFloat`.
#[derive(Clone, Copy, Debug)]
pub enum FloatProvider {
    /// `ConstantFloat`.
    Constant(f32),
    /// `UniformFloat`.
    Uniform { min: f32, max: f32 },
    /// `ClampedNormalFloat`.
    ClampedNormal {
        mean: f32,
        deviation: f32,
        min: f32,
        max: f32,
    },
    /// `TrapezoidFloat`.
    Trapezoid { min: f32, max: f32, plateau: f32 },
}

impl FloatProvider {
    /// `FloatProvider.sample`.
    pub fn sample(&self, random: &mut dyn Rng) -> f32 {
        match *self {
            FloatProvider::Constant(v) => v,
            // `Mth.randomBetween`.
            FloatProvider::Uniform { min, max } => random.next_float() * (max - min) + min,
            // `ClampedNormalFloat.sample`:
            // `Mth.clamp(Mth.normal(random, mean, deviation), min, max)`.
            FloatProvider::ClampedNormal {
                mean,
                deviation,
                min,
                max,
            } => {
                let value = crate::feature::normal(random, mean, deviation);
                min.max(max.min(value))
            }
            // `TrapezoidFloat.sample`.
            FloatProvider::Trapezoid { min, max, plateau } => {
                let range = max - min;
                let plateau_start = (range - plateau) / 2.0;
                let plateau_end = range - plateau_start;
                min + random.next_float() * plateau_end + random.next_float() * plateau_start
            }
        }
    }

    /// `FloatProviders.CODEC`.
    pub fn parse(v: &Value) -> FloatProvider {
        if let Some(f) = v.as_f64() {
            return FloatProvider::Constant(f as f32);
        }
        match provider_type(v, "minecraft:constant").as_str() {
            "minecraft:constant" => FloatProvider::Constant(v["value"].as_f64().unwrap() as f32),
            "minecraft:uniform" => FloatProvider::Uniform {
                min: v["min_inclusive"].as_f64().unwrap() as f32,
                max: v["max_exclusive"].as_f64().unwrap() as f32,
            },
            "minecraft:clamped_normal" => FloatProvider::ClampedNormal {
                mean: v["mean"].as_f64().unwrap() as f32,
                deviation: v["deviation"].as_f64().unwrap() as f32,
                min: v["min"].as_f64().unwrap() as f32,
                max: v["max"].as_f64().unwrap() as f32,
            },
            "minecraft:trapezoid" => FloatProvider::Trapezoid {
                min: v["min"].as_f64().unwrap() as f32,
                max: v["max"].as_f64().unwrap() as f32,
                plateau: v["plateau"].as_f64().unwrap() as f32,
            },
            other => panic!("unimplemented float_provider {other}"),
        }
    }
}

// ---------------------------------------------------------------------------
// HeightProvider
// ---------------------------------------------------------------------------

/// `HeightProvider`: a bare `VerticalAnchor`
/// decodes to `ConstantHeight`.
#[derive(Clone, Debug)]
pub enum HeightProvider {
    /// `ConstantHeight`.
    Constant(VerticalAnchor),
    /// `UniformHeight`.
    Uniform {
        min: VerticalAnchor,
        max: VerticalAnchor,
    },
    /// `BiasedToBottomHeight`.
    BiasedToBottom {
        min: VerticalAnchor,
        max: VerticalAnchor,
        inner: i32,
    },
    /// `VeryBiasedToBottomHeight`.
    VeryBiasedToBottom {
        min: VerticalAnchor,
        max: VerticalAnchor,
        inner: i32,
    },
    /// `TrapezoidHeight`.
    Trapezoid {
        min: VerticalAnchor,
        max: VerticalAnchor,
        plateau: i32,
    },
    /// `WeightedListHeight`.
    WeightedList(WeightedList<HeightProvider>),
}

impl HeightProvider {
    /// `HeightProvider.sample(WorldGenerationContext)`
    pub fn sample(&self, random: &mut dyn Rng, min_gen_y: i32, gen_depth: i32, sea_level: i32) -> i32 {
        let ctx = (min_gen_y, gen_depth, sea_level);
        match self {
            HeightProvider::Constant(a) => a.resolve_y(ctx.0, ctx.1, ctx.2),
            // `UniformHeight.sample`.
            HeightProvider::Uniform { min, max } => {
                let lo = min.resolve_y(ctx.0, ctx.1, ctx.2);
                let hi = max.resolve_y(ctx.0, ctx.1, ctx.2);
                if lo > hi {
                    lo
                } else {
                    random_between_inclusive(random, lo, hi)
                }
            }
            // `BiasedToBottomHeight.sample`.
            HeightProvider::BiasedToBottom { min, max, inner } => {
                let lo = min.resolve_y(ctx.0, ctx.1, ctx.2);
                let hi = max.resolve_y(ctx.0, ctx.1, ctx.2);
                if hi - lo - inner + 1 <= 0 {
                    lo
                } else {
                    let limit = random.next_int_bound(hi - lo - inner + 1);
                    random.next_int_bound(limit + inner) + lo
                }
            }
            // `VeryBiasedToBottomHeight.sample`.
            HeightProvider::VeryBiasedToBottom { min, max, inner } => {
                let lo = min.resolve_y(ctx.0, ctx.1, ctx.2);
                let hi = max.resolve_y(ctx.0, ctx.1, ctx.2);
                if hi - lo - inner + 1 <= 0 {
                    lo
                } else {
                    let upper = crate::feature::next_int_between(random, lo + inner, hi);
                    let biased = crate::feature::next_int_between(random, lo, upper - 1);
                    crate::feature::next_int_between(random, lo, biased - 1 + inner)
                }
            }
            // `TrapezoidHeight.sample`.
            HeightProvider::Trapezoid { min, max, plateau } => {
                let lo = min.resolve_y(ctx.0, ctx.1, ctx.2);
                let hi = max.resolve_y(ctx.0, ctx.1, ctx.2);
                if lo > hi {
                    return lo;
                }
                let range = hi - lo;
                if *plateau >= range {
                    return random_between_inclusive(random, lo, hi);
                }
                let plateau_start = (range - plateau) / 2;
                let plateau_end = range - plateau_start;
                lo + random_between_inclusive(random, 0, plateau_end)
                    + random_between_inclusive(random, 0, plateau_start)
            }
            // `WeightedListHeight.sample`.
            HeightProvider::WeightedList(list) => list
                .get_random(random)
                .sample(random, min_gen_y, gen_depth, sea_level),
        }
    }

    /// `HeightProvider.CODEC`. A malformed
    /// provider is reported, never panicked: the document is user data
    pub fn parse(v: &Value) -> Result<HeightProvider, String> {
        if let Some(ty) = v["type"].as_str() {
            let ty = if ty.contains(':') { ty.to_string() } else { format!("minecraft:{ty}") };
            Ok(match ty.as_str() {
                "minecraft:constant" => HeightProvider::Constant(VerticalAnchor::parse(&v["value"])?),
                "minecraft:uniform" => HeightProvider::Uniform {
                    min: VerticalAnchor::parse(&v["min_inclusive"])?,
                    max: VerticalAnchor::parse(&v["max_inclusive"])?,
                },
                "minecraft:biased_to_bottom" => HeightProvider::BiasedToBottom {
                    min: VerticalAnchor::parse(&v["min_inclusive"])?,
                    max: VerticalAnchor::parse(&v["max_inclusive"])?,
                    inner: v["inner"].as_i64().unwrap_or(1) as i32,
                },
                "minecraft:very_biased_to_bottom" => HeightProvider::VeryBiasedToBottom {
                    min: VerticalAnchor::parse(&v["min_inclusive"])?,
                    max: VerticalAnchor::parse(&v["max_inclusive"])?,
                    inner: v["inner"].as_i64().unwrap_or(1) as i32,
                },
                "minecraft:trapezoid" => HeightProvider::Trapezoid {
                    min: VerticalAnchor::parse(&v["min_inclusive"])?,
                    max: VerticalAnchor::parse(&v["max_inclusive"])?,
                    plateau: v["plateau"].as_i64().unwrap_or(0) as i32,
                },
                // `WeightedListHeight.CODEC`:
                // a non-empty `WeightedList<HeightProvider>`.
                "minecraft:weighted_list" => {
                    let entries = v["distribution"].as_array().ok_or_else(|| {
                        format!("height_provider `distribution`: expected a weighted list, got {}", v["distribution"])
                    })?;
                    let mut list = Vec::with_capacity(entries.len());
                    let mut total_weight = 0i32;
                    for entry in entries {
                        let weight = entry["weight"].as_i64().unwrap_or(1) as i32;
                        let data = if entry.get("data").is_some() { &entry["data"] } else { entry };
                        list.push((HeightProvider::parse(data)?, weight));
                        total_weight += weight;
                    }
                    HeightProvider::WeightedList(WeightedList::new(list, total_weight))
                }
                other => return Err(format!("unimplemented height_provider {other}")),
            })
        } else {
            Ok(HeightProvider::Constant(VerticalAnchor::parse(v)?))
        }
    }
}

// ---------------------------------------------------------------------------
// WeightedList
// ---------------------------------------------------------------------------

/// `WeightedList` with the total weight cached like
/// the vanilla constructor does.
#[derive(Clone, Debug)]
pub struct WeightedList<T> {
    pub entries: Vec<(T, i32)>,
    pub total_weight: i32,
    all_unit_weights: bool,
}

impl<T> WeightedList<T> {
    pub fn new(entries: Vec<(T, i32)>, total_weight: i32) -> Self {
        let all_unit_weights =
            total_weight == entries.len() as i32 && entries.iter().all(|(_, w)| *w == 1);
        Self {
            entries,
            total_weight,
            all_unit_weights,
        }
    }

    /// `WeightedList.getRandomOrThrow`.
    #[inline]
    pub fn get_random(&self, random: &mut dyn Rng) -> &T {
        let mut choice = random.next_int_bound(self.total_weight);
        if self.all_unit_weights {
            return &self.entries[choice as usize].0;
        }
        for (value, weight) in &self.entries {
            choice -= weight;
            if choice < 0 {
                return value;
            }
        }
        unreachable!("weighted list total weight mismatch")
    }
}

/// `WeightedList.nonEmptyCodec` entry shape: `{"data": <value>, "weight": n}`
/// (`weight` defaults to 1).
/// `ResourceLocation` codec default: a bare `type` path means
/// `minecraft:<path>` (vanilla's dispatch codecs read the type through the
/// same `ResourceLocation` codec, so packs legitimately write `"uniform"`).
fn provider_type(v: &Value, default: &str) -> String {
    match v["type"].as_str() {
        Some(s) if s.contains(':') => s.to_string(),
        Some(s) => format!("minecraft:{s}"),
        None => default.to_string(),
    }
}

/// `ExtraCodecs.intervalCodec`: an
/// `InclusiveRange` encodes as a scalar (`[v, v]`), a `[min, max]` list, or a
/// `{min_inclusive, max_inclusive}` object — packs use all three forms.
pub fn inclusive_range_i32(v: &Value) -> Option<(i32, i32)> {
    if let Some(i) = v.as_i64() {
        return Some((i as i32, i as i32));
    }
    if let Some(arr) = v.as_array() {
        if arr.len() == 2 {
            return Some((arr[0].as_i64()? as i32, arr[1].as_i64()? as i32));
        }
        return None;
    }
    if v.is_object() {
        return Some((
            v["min_inclusive"].as_i64()? as i32,
            v["max_inclusive"].as_i64()? as i32,
        ));
    }
    None
}

pub fn parse_weighted_list<T>(v: &Value, parse: fn(&Value) -> T) -> WeightedList<T> {
    let arr = v.as_array().unwrap_or_else(|| panic!("weighted list needs an array: {v}"));
    let mut entries = Vec::with_capacity(arr.len());
    let mut total_weight = 0i32;
    for entry in arr {
        let weight = entry["weight"].as_i64().unwrap_or(1) as i32;
        let data = if entry.get("data").is_some() {
            parse(&entry["data"])
        } else {
            parse(entry)
        };
        total_weight += weight;
        entries.push((data, weight));
    }
    WeightedList::new(entries, total_weight)
}

#[cfg(test)]
mod anchor_sea_level_tests {
    use super::*;

    /// `relative_to_sea_level` parses; before the
    /// fix `parse` panicked on it ("bad vertical_anchor").
    #[test]
    fn relative_to_sea_level_parses_and_resolves() {
        let anchor =
            VerticalAnchor::parse(&serde_json::json!({"relative_to_sea_level": 4})).expect("anchor");
        assert_eq!(anchor.resolve_y(-64, 384, 63), 67);
    }

    /// An unknown anchor shape is a reported error, not a panic
    /// (`RegistryDataLoader` rejects the element).
    #[test]
    fn unknown_anchor_shape_is_reported() {
        let err = VerticalAnchor::parse(&serde_json::json!({"absolute_typo": 4}))
            .expect_err("an unknown anchor shape is an error");
        assert!(err.contains("vertical anchor"), "reason: {err}");
        let err = VerticalAnchor::parse(&serde_json::json!("absolute: 4"))
            .expect_err("a string is not an anchor");
        assert!(err.contains("vertical anchor"), "reason: {err}");
    }

    /// Every anchor field is `Codec.intRange(DimensionType.MIN_Y, MAX_Y)`
    #[test]
    fn out_of_range_anchor_is_reported() {
        let err = VerticalAnchor::parse(&serde_json::json!({"absolute": ANCHOR_MAX_Y + 1}))
            .expect_err("an out-of-range anchor is an error");
        assert!(err.contains("outside"), "reason: {err}");
        let err = VerticalAnchor::parse(&serde_json::json!({"above_bottom": 1.5}))
            .expect_err("a fractional anchor is an error");
        assert!(err.contains("integer"), "reason: {err}");
    }
}
