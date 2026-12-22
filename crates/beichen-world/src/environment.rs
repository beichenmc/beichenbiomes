//! Environment attributes: the layered lookup behind `EnvironmentAttributes`.
//!
//! Vanilla resolves an attribute per position (`EnvironmentAttributeSystem`) from three layers,
//! and all three are read here from generated assets:
//! - the dimension layer: `assets/dimension_types.json`, a dimension type's `attributes` block
//!   (gameplay keys, generated from the vanilla corpus `dimension_type/*.json`). A key the
//!   dimension does not set takes the attribute's registered default, passed in by the caller
//!   with its `EnvironmentAttributes` line;
//! - the biome layer: `assets/biome_attributes.json`, the gameplay overrides of the corpus
//!   biomes; `positional_bool` lets a biome replace the dimension's value;
//! - the timelines: `assets/timelines.json` holds the tracks read from `minecraft:day` (the
//!   overworld day), `minecraft:moon` (the 8-phase moon), `minecraft:early_game` (the track with
//!   no period) and `minecraft:villager_schedule` (the activities, as strings). A track is
//!   keyframes on the clock, sampled with its ease (`crate::easing`) and combined with the
//!   attribute's value by its modifier, as `KeyframeTrackSampler` and `EnvironmentAttributeLayer`
//!   do. Day tracks defined in `Timelines` rather than JSON are copied from it.
//!
//! `validate` loads every asset and checks the tracks the server reads. The server runs it at
//! startup, so a bad asset stops the start with a message instead of panicking inside a tick.

use rustc_hash::FxHashMap;
use std::sync::LazyLock;

use serde_json::Value;

use crate::easing::Easing;

fn read_world_asset(file: &str) -> Result<String, String> {
    let runtime_rel = format!("world/{file}");
    let dev_rel = format!("crates/beichen-world/assets/{file}");
    let path = mc_data::resolve_asset_path(&runtime_rel, Some(&dev_rel))
        .map_err(|e| e.to_string())?;
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

static DIMENSION_TYPES: LazyLock<Result<FxHashMap<String, Value>, String>> = LazyLock::new(|| {
    let json = read_world_asset("dimension_types.json")?;
    parse_object(&json, "dimension_types.json")
});

/// Parses one of the generated `{id: definition}` assets. Its error names the file.
fn parse_object(json: &str, file: &str) -> Result<FxHashMap<String, Value>, String> {
    serde_json::from_str(json).map_err(|e| format!("{file}: {e}"))
}

/// The `dimension_type` JSON of `id` (`minecraft:the_nether`), when the corpus has it.
pub fn dimension_type(id: &str) -> Option<&'static Value> {
    DIMENSION_TYPES.as_ref().ok()?.get(id)
}

/// The dimension layer's value of `gameplay/<name>` for `id`; `None` when the dimension
/// type does not set it.
fn dimension_attribute(id: &str, name: &str) -> Option<&'static Value> {
    // Keyed by the bare name, precomputed (see `BIOME_ATTRS`): the dimension
    // layer is read on the same per-position paths.
    DIMENSION_ATTRS.as_ref().ok()?.get(id)?.get(name)
}

/// The dimension layer, re-keyed once from `minecraft:gameplay/<name>` to `<name>`.
static DIMENSION_ATTRS: LazyLock<Result<FxHashMap<String, FxHashMap<String, Value>>, String>> =
    LazyLock::new(|| {
        let raw = DIMENSION_TYPES.as_ref().map_err(Clone::clone)?;
        let mut out: FxHashMap<String, FxHashMap<String, Value>> = FxHashMap::with_capacity_and_hasher(raw.len(), Default::default());
        for (id, def) in raw {
            let Some(attrs) = def.get("attributes").and_then(Value::as_object) else { continue };
            let mut m: FxHashMap<String, Value> = FxHashMap::with_capacity_and_hasher(attrs.len(), Default::default());
            for (k, v) in attrs {
                let bare = k.strip_prefix("minecraft:gameplay/").unwrap_or(k);
                m.insert(bare.to_string(), v.clone());
            }
            out.insert(id.clone(), m);
        }
        Ok(out)
    });

/// A boolean gameplay attribute: the dimension's value, else `default`, the attribute's
/// registered default.
pub fn bool_attribute(id: &str, name: &str, default: bool) -> bool {
    dimension_attribute(id, name).and_then(Value::as_bool).unwrap_or(default)
}

/// `BedRule.Rule`: the `can_sleep` / `can_set_spawn` gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BedGate {
    Always,
    WhenDark,
    Never,
}

/// `BedRule` record as a dimension's
/// `gameplay/bed_rule` or `gameplay/straw_bed_rule` attribute carries it.
/// `error_message` is the translate key of `Optional<Component>`; the vanilla
/// data only ever uses `block.minecraft.bed.no_sleep`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BedRuleSpec {
    pub can_sleep: BedGate,
    pub can_set_spawn: BedGate,
    pub destroy_on_use: bool,
    pub destroy_on_leave: bool,
    pub error_message: Option<&'static str>,
}

const BED_NO_SLEEP: &str = "block.minecraft.bed.no_sleep";

impl BedRuleSpec {
    /// `BedRule.CAN_SLEEP_WHEN_DARK`, the `bed_rule` default.
    pub const CAN_SLEEP_WHEN_DARK: Self = Self {
        can_sleep: BedGate::WhenDark,
        can_set_spawn: BedGate::Always,
        destroy_on_use: false,
        destroy_on_leave: false,
        error_message: Some(BED_NO_SLEEP),
    };
    /// `BedRule.DESTROY_ON_LEAVE`, the `straw_bed_rule` default.
    pub const DESTROY_ON_LEAVE: Self = Self {
        can_sleep: BedGate::WhenDark,
        can_set_spawn: BedGate::Never,
        destroy_on_use: false,
        destroy_on_leave: true,
        error_message: Some(BED_NO_SLEEP),
    };
}

/// `BedRule` of dimension `id` from `attribute` (`bed_rule` or `straw_bed_rule`),
/// or `default` when the dimension type does not set it.
pub fn bed_rule(id: &str, attribute: &str, default: BedRuleSpec) -> BedRuleSpec {
    let Some(rule) = dimension_attribute(id, attribute) else {
        return default;
    };
    let gate = |key: &str, fallback: BedGate| match rule.get(key).and_then(Value::as_str) {
        Some("always") => BedGate::Always,
        Some("when_dark") => BedGate::WhenDark,
        Some("never") => BedGate::Never,
        _ => fallback,
    };
    BedRuleSpec {
        can_sleep: gate("can_sleep", default.can_sleep),
        can_set_spawn: gate("can_set_spawn", default.can_set_spawn),
        destroy_on_use: rule.get("destroy_on_use").and_then(Value::as_bool).unwrap_or(false),
        destroy_on_leave: rule.get("destroy_on_leave").and_then(Value::as_bool).unwrap_or(false),
        error_message: rule
            .get("error_message")
            .and_then(|m| m.get("translate"))
            .and_then(Value::as_str)
            .and_then(|key| (key == BED_NO_SLEEP).then_some(BED_NO_SLEEP)),
    }
}

static BIOMES: LazyLock<Result<FxHashMap<String, Value>, String>> = LazyLock::new(|| {
    let json = read_world_asset("biome_attributes.json")?;
    parse_object(&json, "biome_attributes.json")
});

/// The biome layer, re-keyed ONCE from `minecraft:gameplay/<name>` to `<name>`.
///
/// `positional_bool` runs per position on the fire / snow-golem / portal paths
/// (`fire.rs`, `snowgolem.rs`, `portal`), and the raw asset forces a
/// `format!("minecraft:gameplay/{name}")` — a heap allocation — on every call.
/// Normalising at parse time makes each lookup a `&str` probe.
static BIOME_ATTRS: LazyLock<Result<FxHashMap<String, FxHashMap<String, Value>>, String>> =
    LazyLock::new(|| {
        let raw = BIOMES.as_ref().map_err(Clone::clone)?;
        let mut out: FxHashMap<String, FxHashMap<String, Value>> = FxHashMap::with_capacity_and_hasher(raw.len(), Default::default());
        for (biome, attrs) in raw {
            let Some(obj) = attrs.as_object() else { continue };
            let mut m: FxHashMap<String, Value> = FxHashMap::with_capacity_and_hasher(obj.len(), Default::default());
            for (k, v) in obj {
                let bare = k.strip_prefix("minecraft:gameplay/").unwrap_or(k);
                m.insert(bare.to_string(), v.clone());
            }
            out.insert(biome.clone(), m);
        }
        Ok(out)
    });

/// The biome layer's value of `gameplay/<name>` for `biome` (`minecraft:desert`); `None` when
/// the biome does not override it.
#[inline]
fn biome_attribute(biome: &str, name: &str) -> Option<&'static Value> {
    BIOME_ATTRS.as_ref().ok()?.get(biome)?.get(name)
}

/// A positional boolean gameplay attribute at `biome` in `dimension`: the biome's override
/// when it sets one (a biome replaces the dimension's value), else the dimension's value,
/// else `default`.
pub fn positional_bool(dimension: &str, biome: &str, name: &str, default: bool) -> bool {
    biome_attribute(biome, name)
        .and_then(Value::as_bool)
        .unwrap_or_else(|| bool_attribute(dimension, name, default))
}

/// The kind of a timeline track: a boolean attribute, a float attribute, or a string one (an
/// activity).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Float,
    Str,
}

/// `BooleanModifier`'s operations, `apply(subject, argument)`: the attribute's value is the
/// subject and the track's value the argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BooleanOp {
    And,
    Nand,
    Or,
    Nor,
    Xor,
    Xnor,
}

impl BooleanOp {
    fn apply(self, subject: bool, argument: bool) -> bool {
        match self {
            BooleanOp::And => argument && subject,
            BooleanOp::Nand => !argument || !subject,
            BooleanOp::Or => argument || subject,
            BooleanOp::Nor => !argument && !subject,
            BooleanOp::Xor => argument ^ subject,
            BooleanOp::Xnor => argument == subject,
        }
    }
}

/// `FloatModifier`'s operations on plain floats, `apply(subject, argument)`. `alpha_blend` works
/// on `FloatWithAlpha`, a type this port has no attribute for, so it is refused at load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FloatOp {
    Add,
    Subtract,
    Multiply,
    Minimum,
    Maximum,
}

impl FloatOp {
    fn apply(self, subject: f32, argument: f32) -> f32 {
        match self {
            FloatOp::Add => subject + argument,
            FloatOp::Subtract => subject - argument,
            FloatOp::Multiply => subject * argument,
            FloatOp::Minimum => subject.min(argument),
            FloatOp::Maximum => subject.max(argument),
        }
    }
}

/// A boolean track: keyframes sorted by tick, the ease, and the modifier (`None` replaces).
struct BoolTrack {
    keyframes: Vec<(i64, bool)>,
    easing: Easing,
    op: Option<BooleanOp>,
}

/// A float track: keyframes sorted by tick, the ease, and the modifier (`None` replaces).
struct FloatTrack {
    keyframes: Vec<(i64, f32)>,
    easing: Easing,
    op: Option<FloatOp>,
}

/// A string track (an activity): keyframes sorted by tick, and the ease. A string has no modifier.
struct StrTrack {
    keyframes: Vec<(i64, String)>,
    easing: Easing,
}

enum Track {
    Bool(BoolTrack),
    Float(FloatTrack),
    Str(StrTrack),
}

impl Track {
    fn kind(&self) -> Kind {
        match self {
            Track::Bool(_) => Kind::Bool,
            Track::Float(_) => Kind::Float,
            Track::Str(_) => Kind::Str,
        }
    }
}

/// One clock's timeline: its period in ticks, or `None` for a timeline that never repeats
/// (`early_game`), and its tracks by attribute id.
struct Timeline {
    period: Option<i64>,
    tracks: FxHashMap<String, Track>,
}

/// `assets/timelines.json`, parsed once. An `Err` is a bad asset: `validate` reports it at
/// startup, before any tick samples a track.
static TIMELINES: LazyLock<Result<FxHashMap<String, Timeline>, String>> = LazyLock::new(|| {
    let json = read_world_asset("timelines.json")?;
    parse_timelines(&json)
});

/// Parses `assets/timelines.json`. Each error names its timeline and track.
fn parse_timelines(json: &str) -> Result<FxHashMap<String, Timeline>, String> {
    let root: Value = serde_json::from_str(json).map_err(|e| format!("assets/timelines.json: {e}"))?;
    let timelines = root.as_object().ok_or("assets/timelines.json: not an object")?;
    timelines
        .iter()
        .map(|(name, body)| -> Result<(String, Timeline), String> {
            let period = match body.get("period_ticks") {
                None => None,
                Some(p) => match p.as_i64() {
                    Some(p) if p > 0 => Some(p),
                    _ => return Err(format!("{name}: period_ticks must be a positive integer")),
                },
            };
            let tracks = body
                .get("tracks")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name}: tracks must be an object"))?
                .iter()
                .map(|(track, def)| Ok((track.clone(), parse_track(&format!("{name} {track}"), def, period)?)))
                .collect::<Result<FxHashMap<_, _>, String>>()?;
            Ok((name.clone(), Timeline { period, tracks }))
        })
        .collect()
}

/// Parses one track: its keyframes (one kind, sorted by tick, at most two per tick, inside the
/// period), its ease, and its modifier, which must combine that kind.
fn parse_track(ctx: &str, def: &Value, period: Option<i64>) -> Result<Track, String> {
    let raw = def
        .get("keyframes")
        .and_then(Value::as_array)
        .filter(|k| !k.is_empty())
        .ok_or_else(|| format!("{ctx}: keyframes must be a non-empty array"))?;
    let mut keyframes: Vec<(i64, &Value)> = Vec::with_capacity(raw.len());
    for k in raw {
        let tick = k.get("ticks").and_then(Value::as_i64).ok_or_else(|| format!("{ctx}: keyframe ticks must be an integer"))?;
        if let Some(p) = period {
            if !(0..=p).contains(&tick) {
                return Err(format!("{ctx}: keyframe at tick {tick} is outside [0; {p}]"));
            }
        }
        let value = k.get("value").ok_or_else(|| format!("{ctx}: keyframe at tick {tick} has no value"))?;
        keyframes.push((tick, value));
    }
    if keyframes.windows(2).any(|w| w[0].0 > w[1].0) {
        return Err(format!("{ctx}: keyframes must be ordered by ticks"));
    }
    if keyframes.chunk_by(|a, b| a.0 == b.0).any(|same| same.len() > 2) {
        return Err(format!("{ctx}: more than 2 keyframes on one tick"));
    }
    let easing = parse_ease(ctx, def.get("ease"))?;
    let modifier = match def.get("modifier") {
        None => None,
        Some(m) => Some(m.as_str().ok_or_else(|| format!("{ctx}: modifier must be a name"))?),
    };
    match keyframes[0].1 {
        Value::Bool(_) => {
            let keyframes: Vec<(i64, bool)> = keyframes
                .iter()
                .map(|(tick, v)| v.as_bool().map(|b| (*tick, b)).ok_or_else(|| format!("{ctx}: a boolean track holds only booleans")))
                .collect::<Result<_, String>>()?;
            let op = match modifier {
                None => None,
                Some("and") => Some(BooleanOp::And),
                Some("nand") => Some(BooleanOp::Nand),
                Some("or") => Some(BooleanOp::Or),
                Some("nor") => Some(BooleanOp::Nor),
                Some("xor") => Some(BooleanOp::Xor),
                Some("xnor") => Some(BooleanOp::Xnor),
                Some(other) => return Err(format!("{ctx}: modifier {other} does not combine booleans")),
            };
            Ok(Track::Bool(BoolTrack { keyframes, easing, op }))
        }
        Value::Number(_) => {
            let keyframes: Vec<(i64, f32)> = keyframes
                .iter()
                .map(|(tick, v)| v.as_f64().map(|f| (*tick, f as f32)).ok_or_else(|| format!("{ctx}: a float track holds only numbers")))
                .collect::<Result<_, String>>()?;
            let op = match modifier {
                None => None,
                Some("add") => Some(FloatOp::Add),
                Some("subtract") => Some(FloatOp::Subtract),
                Some("multiply") => Some(FloatOp::Multiply),
                Some("minimum") => Some(FloatOp::Minimum),
                Some("maximum") => Some(FloatOp::Maximum),
                Some("alpha_blend") => {
                    return Err(format!("{ctx}: alpha_blend combines FloatWithAlpha values, which this port does not model"))
                }
                Some(other) => return Err(format!("{ctx}: modifier {other} does not combine floats")),
            };
            Ok(Track::Float(FloatTrack { keyframes, easing, op }))
        }
        Value::String(_) => {
            let keyframes: Vec<(i64, String)> = keyframes
                .iter()
                .map(|(tick, v)| v.as_str().map(|s| (*tick, s.to_owned())).ok_or_else(|| format!("{ctx}: a string track holds only strings")))
                .collect::<Result<_, String>>()?;
            if let Some(name) = modifier {
                return Err(format!("{ctx}: modifier {name} does not combine strings"));
            }
            Ok(Track::Str(StrTrack { keyframes, easing }))
        }
        _ => Err(format!("{ctx}: keyframe values must be booleans, numbers or strings")),
    }
}

/// The track's `ease`: an `EasingType` name, or `{"cubic_bezier": [x1, y1, x2, y2]}` with x1 and
/// x2 in [0, 1]. Absent means linear.
fn parse_ease(ctx: &str, ease: Option<&Value>) -> Result<Easing, String> {
    match ease {
        None => Ok(Easing::Linear),
        Some(Value::String(name)) => Easing::from_name(name).ok_or_else(|| format!("{ctx}: ease {name} is not an EasingType")),
        Some(Value::Object(obj)) => {
            let controls: Option<Vec<f32>> = obj
                .get("cubic_bezier")
                .and_then(Value::as_array)
                .filter(|c| c.len() == 4)
                .and_then(|c| c.iter().map(|v| v.as_f64().map(|f| f as f32)).collect());
            let [x1, y1, x2, y2] = controls.as_deref().and_then(|c| <[f32; 4]>::try_from(c).ok()).ok_or_else(|| {
                format!("{ctx}: cubic_bezier must be four numbers")
            })?;
            if !(0.0..=1.0).contains(&x1) {
                return Err(format!("{ctx}: cubic_bezier x1 must be in range [0; 1]"));
            }
            if !(0.0..=1.0).contains(&x2) {
                return Err(format!("{ctx}: cubic_bezier x2 must be in range [0; 1]"));
            }
            Ok(Easing::CubicBezier { x1, y1, x2, y2 })
        }
        Some(other) => Err(format!("{ctx}: ease must be a name or a cubic_bezier, not {other}")),
    }
}

/// The track `name` (`minecraft:`-less) of `timeline`, with the timeline's period. `None` when
/// the timeline is missing, or the assets did not load (`validate` reports that at startup).
fn track_of(timeline: &str, name: &str) -> Option<(Option<i64>, &'static Track)> {
    let def = TIMELINES.as_ref().ok()?.get(timeline)?;
    let track = mc_data::registry::with_minecraft_prefix(name, |full| def.tracks.get(full))?;
    Some((def.period, track))
}

/// The time on a timeline: wrapped into one period when it repeats.
fn on_timeline(period: Option<i64>, time: i64) -> i64 {
    match period {
        Some(p) => time.rem_euclid(p),
        None => time,
    }
}

/// The keyframes around `t`: the last keyframe at or before `t`, and the one after it. A
/// repeating track wraps: before the first keyframe the last one of the previous period holds,
/// and after the last keyframe the first one of the next period is the target. A track that
/// never repeats holds its first keyframe before it starts and its last after. The keyframes are
/// never empty: `parse_track` refuses an empty track.
fn bracket<V>(keyframes: &[(i64, V)], period: Option<i64>, t: i64) -> ((i64, &V), (i64, &V)) {
    let n = keyframes.len();
    let i = keyframes.partition_point(|(tick, _)| *tick <= t);
    let (first, last) = ((keyframes[0].0, &keyframes[0].1), (keyframes[n - 1].0, &keyframes[n - 1].1));
    match (period, i) {
        (Some(p), 0) => ((last.0 - p, last.1), first),
        (Some(p), i) if i == n => (last, (first.0 + p, first.1)),
        (None, 0) => (first, first),
        (None, i) if i == n => (last, last),
        (_, i) => ((keyframes[i - 1].0, &keyframes[i - 1].1), (keyframes[i].0, &keyframes[i].1)),
    }
}

/// A float track at `t`, as `KeyframeTrackSampler.sample`: the bracketing keyframes at or beyond
/// their ticks, else `lerp(ease(alpha), from, to)` as `from + eased * (to - from)`.
fn sample_float(track: &FloatTrack, period: Option<i64>, t: i64) -> f32 {
    let ((t0, &from), (t1, &to)) = bracket(&track.keyframes, period, t);
    if t <= t0 {
        return from;
    }
    if t >= t1 {
        return to;
    }
    let alpha = (t - t0) as f32 / (t1 - t0) as f32;
    from + track.easing.apply(alpha) * (to - from)
}

/// A step track at `t`, for the values that are not interpolated (`LerpFunction.ofStep(1.0)`):
/// the bracketing keyframes at or beyond their ticks, else the earlier keyframe until the eased
/// alpha reaches 1, then the later one.
fn sample_step<'a, V>(easing: Easing, keyframes: &'a [(i64, V)], period: Option<i64>, t: i64) -> &'a V {
    let ((t0, from), (t1, to)) = bracket(keyframes, period, t);
    if t <= t0 {
        return from;
    }
    if t >= t1 {
        return to;
    }
    let alpha = (t - t0) as f32 / (t1 - t0) as f32;
    if easing.apply(alpha) >= 1.0 {
        to
    } else {
        from
    }
}

/// A boolean track at `t` (see `sample_step`).
fn sample_bool(track: &BoolTrack, period: Option<i64>, t: i64) -> bool {
    *sample_step(track.easing, &track.keyframes, period, t)
}

/// A string track at `t` (see `sample_step`).
fn sample_str(track: &StrTrack, period: Option<i64>, t: i64) -> &str {
    sample_step(track.easing, &track.keyframes, period, t).as_str()
}

/// A float gameplay attribute on `timeline` at `time`, combined with `default` by the track's
/// modifier (`add`, `subtract`, `multiply`, `minimum`, `maximum`, or none). `default` when the
/// timeline or the track is missing, or the track is a boolean one.
pub fn timeline_float(timeline: &str, name: &str, time: i64, default: f32) -> f32 {
    let Some((period, Track::Float(track))) = track_of(timeline, name) else { return default };
    let value = sample_float(track, period, on_timeline(period, time));
    match track.op {
        Some(op) => op.apply(default, value),
        None => value,
    }
}

/// A boolean gameplay attribute on `timeline` at `time`, combined with `default` by the track's
/// modifier (`and`, `nand`, `or`, `nor`, `xor`, `xnor`, or none). `default` when the timeline or
/// the track is missing, or the track is a float one.
pub fn timeline_bool(timeline: &str, name: &str, time: i64, default: bool) -> bool {
    let Some((period, Track::Bool(track))) = track_of(timeline, name) else { return default };
    let value = sample_bool(track, period, on_timeline(period, time));
    match track.op {
        Some(op) => op.apply(default, value),
        None => value,
    }
}

/// A string gameplay attribute (an activity) on `timeline` at `time`: the step the bracketing
/// keyframe holds. `None` when the timeline or the track is missing, or the track is not a
/// string one.
pub fn timeline_str(timeline: &str, name: &str, time: i64) -> Option<&'static str> {
    let Some((period, Track::Str(track))) = track_of(timeline, name) else { return None };
    Some(sample_str(track, period, on_timeline(period, time)))
}

/// Every keyframe value of a string track, for load checks. `None` when the track is missing or
/// is not a string one.
pub fn str_keyframes(timeline: &str, name: &str) -> Option<Vec<&'static str>> {
    let Some((_, Track::Str(track))) = track_of(timeline, name) else { return None };
    Some(track.keyframes.iter().map(|(_, v)| v.as_str()).collect())
}

/// `timeline_float` on the overworld day (`minecraft:day`, period 24000).
pub fn day_float(name: &str, time_of_day: i64, default: f32) -> f32 {
    timeline_float("minecraft:day", name, time_of_day, default)
}

/// `timeline_bool` on the overworld day (`minecraft:day`, period 24000).
pub fn day_bool(name: &str, time_of_day: i64, default: bool) -> bool {
    timeline_bool("minecraft:day", name, time_of_day, default)
}

/// `EnvironmentAttributes.MOON_PHASE` on `minecraft:moon` at an overworld time: the serialized
/// `MoonPhase` name (`startTick` = `index * 24000`). `None` when the track is missing.
pub fn moon_phase(time: i64) -> Option<&'static str> {
    timeline_str("minecraft:moon", "visual/moon_phase", time)
}

/// `CAN_PILLAGER_PATROL_SPAWN` at a position at `game_time`: the
/// biome's override or else the dimension's value, then the early-game track's `and`.
pub fn pillager_patrols_spawn(dimension: &str, biome: &str, game_time: i64) -> bool {
    let base = positional_bool(dimension, biome, "can_pillager_patrol_spawn", true);
    timeline_bool("minecraft:early_game", "gameplay/can_pillager_patrol_spawn", game_time, base)
}

/// `BEES_STAY_IN_HIVE` at a position: the dimension or biome
/// may set it, rain sets it, and the day track ORs it
/// Every layer is an `or`, so the result is their disjunction.
pub fn bees_stay_in_hive(dimension: &str, biome: &str, time_of_day: i64, raining: bool) -> bool {
    let base = positional_bool(dimension, biome, "bees_stay_in_hive", false) || raining;
    timeline_bool("minecraft:day", "gameplay/bees_stay_in_hive", time_of_day, base)
}

/// `CAN_START_RAID` at a position, registered default true. The nether's
/// dimension type sets it false.
pub fn can_start_raid(dimension: &str, biome: &str) -> bool {
    positional_bool(dimension, biome, "can_start_raid", true)
}

/// `CAT_WAKING_UP_GIFT_CHANCE` at the overworld time of day: the day track's
/// `maximum`, 0 by default.
pub fn cat_waking_up_gift_chance(time_of_day: i64) -> f32 {
    day_float("gameplay/cat_waking_up_gift_chance", time_of_day, 0.0)
}

/// The tracks the server reads, with the kind each lookup expects. `validate` checks that each
/// one is in `assets/timelines.json` with that kind.
const READ_TRACKS: &[(&str, &str, Kind)] = &[
    ("minecraft:day", "gameplay/creaking_active", Kind::Bool),
    ("minecraft:day", "gameplay/eyeblossom_open", Kind::Bool),
    ("minecraft:day", "gameplay/monsters_burn", Kind::Bool),
    ("minecraft:day", "gameplay/sky_light_level", Kind::Float),
    ("minecraft:day", "gameplay/turtle_egg_hatch_chance", Kind::Float),
    ("minecraft:day", "gameplay/bees_stay_in_hive", Kind::Bool),
    ("minecraft:day", "gameplay/cat_waking_up_gift_chance", Kind::Float),
    ("minecraft:day", "visual/sun_angle", Kind::Float),
    ("minecraft:early_game", "gameplay/can_pillager_patrol_spawn", Kind::Bool),
    ("minecraft:moon", "gameplay/surface_slime_spawn_chance", Kind::Float),
    ("minecraft:moon", "visual/moon_phase", Kind::Str),
    ("minecraft:villager_schedule", "gameplay/villager_activity", Kind::Str),
    ("minecraft:villager_schedule", "gameplay/baby_villager_activity", Kind::Str),
];

/// Loads every environment asset and checks the tracks the server reads. The server runs this
/// once at startup, so a bad asset stops the start with a message instead of panicking inside a
/// tick.
pub fn validate() -> Result<(), String> {
    DIMENSION_TYPES.as_ref().map_err(Clone::clone)?;
    if dimension_type("minecraft:overworld").is_none() {
        return Err("assets/dimension_types.json: no minecraft:overworld entry".into());
    }
    BIOMES.as_ref().map_err(Clone::clone)?;
    // The re-keyed lookup tables must be non-empty and agree with the raw assets:
    // a bad re-key would silently turn every per-position read into its default.
    let dims = DIMENSION_ATTRS.as_ref().map_err(Clone::clone)?;
    if dims.get("minecraft:the_nether").and_then(|m| m.get("water_evaporates")).and_then(Value::as_bool)
        != Some(true)
    {
        return Err("assets/dimension_types.json: the_nether water_evaporates did not re-key".into());
    }
    let biomes = BIOME_ATTRS.as_ref().map_err(Clone::clone)?;
    if biomes.get("minecraft:badlands").and_then(|m| m.get("snow_golem_melts")).and_then(Value::as_bool)
        != Some(true)
    {
        return Err("assets/biome_attributes.json: badlands snow_golem_melts did not re-key".into());
    }
    check_read_tracks(TIMELINES.as_ref().map_err(Clone::clone)?)
}

/// Checks each `READ_TRACKS` entry is a track of `timelines` with the kind its lookup expects.
fn check_read_tracks(timelines: &FxHashMap<String, Timeline>) -> Result<(), String> {
    for (timeline, name, kind) in READ_TRACKS {
        let track = timelines
            .get(*timeline)
            .and_then(|t| t.tracks.get(&format!("minecraft:{name}")))
            .ok_or_else(|| format!("assets/timelines.json: {timeline} has no track {name}"))?;
        if track.kind() != *kind {
            return Err(format!("assets/timelines.json: {timeline} {name} is not a {kind:?} track"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OVERWORLD: &str = "minecraft:overworld";
    const NETHER: &str = "minecraft:the_nether";
    const END: &str = "minecraft:the_end";

    #[test]
    fn every_corpus_dimension_type_is_present() {
        for id in [OVERWORLD, "minecraft:overworld_caves", END, NETHER] {
            assert!(dimension_type(id).is_some(), "{id} is in assets/dimension_types.json");
        }
        assert!(dimension_type("minecraft:unknown").is_none());
    }

    #[test]
    fn bed_rules_follow_the_dimension_type() {
        let bed = |id| bed_rule(id, "bed_rule", BedRuleSpec::CAN_SLEEP_WHEN_DARK);
        let straw = |id| bed_rule(id, "straw_bed_rule", BedRuleSpec::DESTROY_ON_LEAVE);
        // Overworld: beds sleep when dark; straw beds are destroyed on leave
        // (`dimension_type/overworld.json`).
        assert_eq!(bed(OVERWORLD), BedRuleSpec::CAN_SLEEP_WHEN_DARK);
        assert!(straw(OVERWORLD).destroy_on_leave && !straw(OVERWORLD).destroy_on_use);
        assert_eq!(straw(OVERWORLD).can_set_spawn, BedGate::Never);
        // Nether and end: both beds and straw beds are destroyed on use
        // (128-129`).
        for id in [NETHER, END] {
            assert!(bed(id).destroy_on_use && straw(id).destroy_on_use);
            assert_eq!(bed(id).can_sleep, BedGate::Never);
        }
        assert_eq!(bed(OVERWORLD).error_message, Some("block.minecraft.bed.no_sleep"));
        assert_eq!(bed(NETHER).error_message, None);
    }

    #[test]
    fn respawn_anchors_work_in_the_nether_only() {
        assert!(bool_attribute(NETHER, "respawn_anchor_works", false));
        assert!(!bool_attribute(OVERWORLD, "respawn_anchor_works", false));
        assert!(!bool_attribute(END, "respawn_anchor_works", false));
    }

    #[test]
    fn fluid_rules_are_nether_only() {
        assert!(bool_attribute(NETHER, "water_evaporates", false));
        assert!(bool_attribute(NETHER, "fast_lava", false));
        assert!(!bool_attribute(OVERWORLD, "water_evaporates", false));
        assert!(!bool_attribute(OVERWORLD, "fast_lava", false));
    }

    #[test]
    fn an_unset_key_takes_the_registered_default() {
        // `piglins_zombify` defaults to true; the
        // overworld does not set it, the nether sets it false.
        assert!(bool_attribute(OVERWORLD, "piglins_zombify", true));
        assert!(!bool_attribute(NETHER, "piglins_zombify", true));
        assert!(bool_attribute(OVERWORLD, "no_such_attribute", true));
    }

    #[test]
    fn boolean_tracks_step_at_their_keyframes_and_wrap_around() {
        // `creaking_active` / `eyeblossom_open`: true at 12600, false at 23401.
        assert!(!day_bool("gameplay/creaking_active", 12599, false));
        assert!(day_bool("gameplay/creaking_active", 12600, false));
        assert!(day_bool("gameplay/creaking_active", 23400, false));
        assert!(!day_bool("gameplay/creaking_active", 23401, false));
        // Before the first keyframe, the last keyframe of the previous period holds, and a
        // `replace` track ignores the default.
        assert!(!day_bool("gameplay/eyeblossom_open", 0, true));
        assert!(!day_bool("gameplay/eyeblossom_open", 0, false));
        // Times past one period wrap.
        assert!(day_bool("gameplay/creaking_active", 12600 + 24000, false));
    }

    #[test]
    fn a_constant_track_steps_and_its_maximum_keeps_the_default_floor() {
        // `turtle_egg_hatch_chance`: 1.0 at 21062, 0.002 at 21905, `constant`, `maximum`.
        assert_eq!(day_float("gameplay/turtle_egg_hatch_chance", 21061, 0.002), 0.002);
        assert_eq!(day_float("gameplay/turtle_egg_hatch_chance", 21062, 0.002), 1.0);
        assert_eq!(day_float("gameplay/turtle_egg_hatch_chance", 21904, 0.002), 1.0);
        assert_eq!(day_float("gameplay/turtle_egg_hatch_chance", 21905, 0.002), 0.002);
        assert_eq!(day_float("gameplay/turtle_egg_hatch_chance", 0, 0.002), 0.002);
    }

    #[test]
    fn a_linear_track_multiplies_the_default_between_its_keyframes() {
        // `sky_light_level`: 1.0 at 133 and 11867, 0.26666668 at 13670 and 22330, `multiply`.
        const DUSK: f32 = 0.26666668;
        assert_eq!(day_float("gameplay/sky_light_level", 133, 15.0), 15.0 * 1.0);
        assert_eq!(day_float("gameplay/sky_light_level", 13670, 15.0), 15.0 * DUSK);
        let mid = day_float("gameplay/sky_light_level", 12768, 15.0);
        assert!(mid < 15.0 && mid > 15.0 * DUSK, "the dusk ramp is between its ends: {mid}");
    }

    /// Pins the four closed-form windows this layer replaced, over every tick of the day:
    /// the old `contains` tests and keyframe ramp are the oracle.
    #[test]
    fn the_day_tracks_match_the_windows_they_replaced_at_every_tick() {
        const DUSK: f32 = 0.26666668;
        for t in 0..24_000i64 {
            let old_creaking = (12600..=23400).contains(&t);
            assert_eq!(day_bool("gameplay/creaking_active", t, false), old_creaking, "creaking at {t}");
            assert_eq!(day_bool("gameplay/eyeblossom_open", t, false), old_creaking, "eyeblossom at {t}");
            // `Mob.isSunBurnTick`'s window before this layer: not in 12542..23460.
            assert_eq!(day_bool("gameplay/monsters_burn", t, false), !(12542..23460).contains(&t), "burn at {t}");
            let old_hatch = if (21062..21905).contains(&t) { 1.0 } else { 0.002 };
            assert_eq!(day_float("gameplay/turtle_egg_hatch_chance", t, 0.002), old_hatch, "hatch at {t}");
            let old_value: f32 = if (133..11867).contains(&t) {
                1.0
            } else if (11867..13670).contains(&t) {
                1.0 + (t - 11867) as f32 / 1803.0 * (DUSK - 1.0)
            } else if (13670..22330).contains(&t) {
                DUSK
            } else if t >= 22330 {
                DUSK + (t - 22330) as f32 / 1803.0 * (1.0 - DUSK)
            } else {
                DUSK + (t + 1670) as f32 / 1803.0 * (1.0 - DUSK)
            };
            assert_eq!(day_float("gameplay/sky_light_level", t, 15.0), 15.0 * old_value, "sky light at {t}");
        }
    }

    #[test]
    fn the_surface_slime_chance_steps_through_the_eight_moon_phases() {
        // `surface_slime_spawn_chance` on `minecraft:moon` (period 192000): 0.5 at full moon,
        // 0.0 at the new moon (96000), back to 0.5 after the period.
        let chance = |t| timeline_float("minecraft:moon", "gameplay/surface_slime_spawn_chance", t, 0.0);
        assert_eq!(chance(0), 0.5);
        assert_eq!(chance(23_999), 0.5);
        assert_eq!(chance(24_000), 0.375);
        assert_eq!(chance(96_000), 0.0);
        assert_eq!(chance(191_999), 0.375);
        assert_eq!(chance(192_000), 0.5, "the moon repeats every eight phases");
    }

    #[test]
    fn the_moon_phase_steps_through_the_eight_phases() {
        // `visual/moon_phase` on `minecraft:moon`: one phase per 24000 ticks,
        // `full_moon` first, each step held until the next keyframe.
        assert_eq!(moon_phase(0), Some("full_moon"));
        assert_eq!(moon_phase(23_999), Some("full_moon"));
        assert_eq!(moon_phase(24_000), Some("waning_gibbous"));
        assert_eq!(moon_phase(96_000), Some("new_moon"));
        assert_eq!(moon_phase(191_999), Some("waxing_gibbous"));
        assert_eq!(moon_phase(192_000), Some("full_moon"), "the moon repeats every eight phases");
    }

    #[test]
    fn pillager_patrols_wait_for_day_five() {
        // `can_pillager_patrol_spawn` on `minecraft:early_game` (no period): false until
        // 120000, true after; `and` with the registered default true.
        let allowed = |t| timeline_bool("minecraft:early_game", "gameplay/can_pillager_patrol_spawn", t, true);
        assert!(!allowed(0));
        assert!(!allowed(119_999));
        assert!(allowed(120_000));
        assert!(allowed(10_000_000), "the early-game track never repeats: it stays true");
    }
}

#[cfg(test)]
mod biome_tests {
    use super::*;

    const OVERWORLD: &str = "minecraft:overworld";
    const NETHER: &str = "minecraft:the_nether";

    /// Perf guard (AGENTS rule 11): `positional_bool` runs per position on the
    /// fire / snow-golem / portal paths, so a lookup must not allocate. The
    /// re-keyed tables turn each call into a `&str` probe into a precomputed
    /// map; the old shape built `format!("minecraft:gameplay/{name}")` — one
    /// heap key per call. Pinned with the counting allocator, not a timer.
    #[test]
    fn positional_bool_does_not_allocate() {
        let biomes = BIOME_ATTRS.as_ref().unwrap();
        assert!(biomes["minecraft:badlands"].contains_key("snow_golem_melts"));
        assert!(!biomes["minecraft:badlands"].contains_key("minecraft:gameplay/snow_golem_melts"));
        let dims = DIMENSION_ATTRS.as_ref().unwrap();
        assert!(dims["minecraft:the_nether"].contains_key("water_evaporates"));

        // Warm the lazy tables and the test's own strings first.
        for _ in 0..8 {
            let _ = positional_bool(OVERWORLD, "minecraft:desert", "snow_golem_melts", false);
        }
        let before = crate::alloc_probe::allocations();
        let mut acc = 0u32;
        for i in 0..10_000 {
            let biome = if i % 2 == 0 { "minecraft:desert" } else { "minecraft:plains" };
            acc += positional_bool(OVERWORLD, biome, "snow_golem_melts", false) as u32;
        }
        let allocated = crate::alloc_probe::allocations() - before;
        assert!(acc > 0, "the loop read real values");
        assert_eq!(allocated, 0, "10k positional_bool reads allocated {allocated} times");
    }

    /// The per-tick fire / portal / snow-golem paths read the dimension name
    /// every tick per entity; the old shape was `dimension().to_string()`, one
    /// heap string per read. `LevelAccess::dimension_name` must hand back a
    /// borrow of the level's cached string, so assert the parts it must not do:
    /// a `&str` view of a cached `String` never allocates.
    #[test]
    fn a_cached_dimension_name_borrow_never_allocates() {
        // The cache shape every impl uses (`LevelCtx`, `OfflineLevel`).
        let cached = "minecraft:overworld".to_string();
        let before = crate::alloc_probe::allocations();
        let mut n = 0usize;
        for _ in 0..10_000 {
            let name: &str = &cached;
            n += name.len();
        }
        let allocated = crate::alloc_probe::allocations() - before;
        assert!(n > 0);
        assert_eq!(allocated, 0, "10k &str re-borrows allocated {allocated} times");
        // And the environment lookup itself is allocation-free (the earlier guard).
        // Warm it first: the attribute tables are built lazily on the first lookup in
        // the process, and whichever test thread gets there first pays that one-time
        // build. The guard is about the steady-state per-call cost.
        let _ = positional_bool(&cached, "minecraft:plains", "snow_golem_melts", false);
        let before = crate::alloc_probe::allocations();
        let mut acc = 0u32;
        for i in 0..10_000 {
            let biome = if i % 2 == 0 { "minecraft:desert" } else { "minecraft:plains" };
            acc += positional_bool(&cached, biome, "snow_golem_melts", false) as u32;
        }
        let allocated = crate::alloc_probe::allocations() - before;
        assert!(acc > 0);
        assert_eq!(allocated, 0, "10k &str positional_bool reads allocated {allocated} times");
    }

    /// `snow_golem_melts` is set in the hot biomes (`worldgen/biome/desert.json` and friends),
    /// unset in the plains; the nether's dimension value is true.
    #[test]
    fn a_hot_biome_overrides_the_overworld_for_snow_golems() {
        assert!(positional_bool(OVERWORLD, "minecraft:desert", "snow_golem_melts", false));
        assert!(positional_bool(OVERWORLD, "minecraft:savanna", "snow_golem_melts", false));
        assert!(!positional_bool(OVERWORLD, "minecraft:plains", "snow_golem_melts", false));
        assert!(positional_bool(NETHER, "minecraft:nether_wastes", "snow_golem_melts", false));
    }

    /// A biome without an override takes the dimension's value, and an unset dimension
    /// takes the default.
    #[test]
    fn a_biome_without_an_override_takes_the_dimension_value() {
        assert!(positional_bool(OVERWORLD, "minecraft:swamp", "increased_fire_burnout", false));
        assert!(!positional_bool(OVERWORLD, "minecraft:plains", "increased_fire_burnout", false));
        assert!(positional_bool(OVERWORLD, "minecraft:plains", "no_such_attribute", true));
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    /// One track on a 100-tick repeating timeline, from its JSON body.
    fn one_track(track: &str) -> String {
        format!(r#"{{"minecraft:t": {{"period_ticks": 100, "tracks": {{"minecraft:v": {track}}}}}}}"#)
    }

    #[test]
    fn the_shipped_assets_validate() {
        validate().unwrap();
    }

    #[test]
    fn a_missing_or_mistyped_read_track_fails_validation() {
        let shipped = TIMELINES.as_ref().unwrap();
        check_read_tracks(shipped).unwrap();
        let err = check_read_tracks(&FxHashMap::default()).unwrap_err();
        assert!(err.contains("minecraft:day has no track"), "{err}");
        let mistyped = parse_timelines(
            r#"{"minecraft:day": {"period_ticks": 24000, "tracks": {"minecraft:gameplay/creaking_active": {"keyframes": [{"ticks": 0, "value": 1.0}]}}}}"#,
        )
        .unwrap();
        let err = check_read_tracks(&mistyped).unwrap_err();
        assert!(err.contains("creaking_active is not a Bool track"), "{err}");
    }

    /// Each bad track is refused at load, and the message names the reason.
    #[test]
    fn a_bad_asset_is_refused_at_load_with_its_reason() {
        let cases = [
            (r#"{"keyframes":[{"ticks":0,"value":1.0}],"ease":"in_nonsense"}"#, "not an EasingType"),
            (r#"{"keyframes":[{"ticks":0,"value":1.0}],"modifier":"or"}"#, "modifier or does not combine floats"),
            (r#"{"keyframes":[{"ticks":0,"value":true}],"modifier":"maximum"}"#, "modifier maximum does not combine booleans"),
            (r#"{"keyframes":[{"ticks":0,"value":1.0}],"modifier":"alpha_blend"}"#, "alpha_blend"),
            (r#"{"keyframes":[{"ticks":0,"value":1.0}],"modifier":"override"}"#, "modifier override does not combine floats"),
            (r#"{"keyframes":[{"ticks":120,"value":1.0}]}"#, "outside [0; 100]"),
            (r#"{"keyframes":[{"ticks":50,"value":1.0},{"ticks":10,"value":0.0}]}"#, "ordered by ticks"),
            (r#"{"keyframes":[{"ticks":1,"value":1.0},{"ticks":1,"value":0.0},{"ticks":1,"value":0.5}]}"#, "more than 2 keyframes"),
            (r#"{"keyframes":[{"ticks":0,"value":1.0}],"ease":{"cubic_bezier":[1.5,0,0.5,1]}}"#, "x1 must be in range"),
            (r#"{"keyframes":[{"ticks":0,"value":1.0},{"ticks":5,"value":true}]}"#, "only numbers"),
            (r#"{"keyframes":[]}"#, "non-empty"),
            (r#"{"keyframes":[{"ticks":0,"value":null}]}"#, "booleans, numbers or strings"),
            (r#"{"keyframes":[{"ticks":0,"value":"soon"}],"modifier":"or"}"#, "modifier or does not combine strings"),
        ];
        for (track, want) in cases {
            let err = match parse_timelines(&one_track(track)) {
                Err(err) => err,
                Ok(_) => panic!("{track} must be refused"),
            };
            assert!(err.contains(want), "{track}: {err}");
        }
    }

    /// An eased float track samples its ease between keyframes: `in_quad(0.5) = 0.25`.
    #[test]
    fn a_float_track_samples_its_ease_between_its_keyframes() {
        let timelines = parse_timelines(&one_track(
            r#"{"keyframes":[{"ticks":0,"value":0.0},{"ticks":100,"value":1.0}],"ease":"in_quad"}"#,
        ))
        .unwrap();
        let timeline = &timelines["minecraft:t"];
        let Track::Float(track) = &timeline.tracks["minecraft:v"] else { panic!("a float track") };
        assert_eq!(sample_float(track, timeline.period, 50), 0.25);
        assert_eq!(sample_float(track, timeline.period, 25), 0.0625);
        assert_eq!(sample_float(track, timeline.period, 0), 0.0);
    }

    /// A boolean track is not interpolated, but an overshooting ease reaches 1 early: `out_back`
    /// is past 1 at the midpoint, so the later keyframe takes over before the halfway tick.
    #[test]
    fn a_boolean_track_switches_when_its_ease_reaches_one() {
        let timelines = parse_timelines(&one_track(
            r#"{"keyframes":[{"ticks":0,"value":false},{"ticks":100,"value":true}],"ease":"out_back"}"#,
        ))
        .unwrap();
        let timeline = &timelines["minecraft:t"];
        let Track::Bool(track) = &timeline.tracks["minecraft:v"] else { panic!("a boolean track") };
        assert!(!sample_bool(track, timeline.period, 10));
        assert!(sample_bool(track, timeline.period, 50));
    }

    /// The operations combine the attribute's value (subject) with the track's (argument).
    #[test]
    fn the_modifier_operations_combine_subject_and_argument() {
        assert!(!BooleanOp::Nand.apply(true, true));
        assert!(BooleanOp::Nor.apply(false, false));
        assert!(BooleanOp::Xor.apply(true, false));
        assert!(!BooleanOp::Xnor.apply(true, false));
        assert_eq!(FloatOp::Subtract.apply(5.0, 2.0), 3.0);
        assert_eq!(FloatOp::Minimum.apply(0.5, 0.25), 0.25);
        assert_eq!(FloatOp::Maximum.apply(0.5, 0.25), 0.5);
        assert_eq!(FloatOp::Multiply.apply(0.5, 0.25), 0.125);
        assert_eq!(FloatOp::Add.apply(1.5, 0.25), 1.75);
    }
}

#[cfg(test)]
mod patrol_tests {
    use super::*;

    /// `CAN_PILLAGER_PATROL_SPAWN` per position: the early-game track (day five) combined with the
    /// biome's override. `mushroom_fields` sets it false, and the
    /// track's `and` never turns a refused biome allowed.
    #[test]
    fn pillager_patrols_follow_the_biome_override_and_the_day_track() {
        let overworld = "minecraft:overworld";
        assert!(!pillager_patrols_spawn(overworld, "minecraft:plains", 119_999));
        assert!(pillager_patrols_spawn(overworld, "minecraft:plains", 120_000));
        assert!(pillager_patrols_spawn(overworld, "minecraft:desert", 120_000));
        assert!(!pillager_patrols_spawn(overworld, "minecraft:mushroom_fields", 120_000));
        assert!(!pillager_patrols_spawn(overworld, "minecraft:mushroom_fields", 10_000_000));
    }
}

#[cfg(test)]
mod hive_raid_tests {
    use super::*;

    /// `BEES_STAY_IN_HIVE` ORs rain and the day track (true from 12542 to 23460).
    #[test]
    fn bees_stay_in_the_hive_in_rain_or_on_the_evening_track() {
        let (overworld, plains) = ("minecraft:overworld", "minecraft:plains");
        assert!(!bees_stay_in_hive(overworld, plains, 6000, false));
        assert!(bees_stay_in_hive(overworld, plains, 6000, true), "rain keeps them in by day");
        assert!(!bees_stay_in_hive(overworld, plains, 12541, false));
        assert!(bees_stay_in_hive(overworld, plains, 12542, false));
        assert!(bees_stay_in_hive(overworld, plains, 23459, false));
        assert!(!bees_stay_in_hive(overworld, plains, 23460, false));
    }

    /// `CAN_START_RAID` is false in the nether and true by default.
    #[test]
    fn raids_start_outside_the_nether() {
        assert!(can_start_raid("minecraft:overworld", "minecraft:plains"));
        assert!(can_start_raid("minecraft:the_end", "minecraft:the_end"));
        assert!(!can_start_raid("minecraft:the_nether", "minecraft:nether_wastes"));
    }
}
