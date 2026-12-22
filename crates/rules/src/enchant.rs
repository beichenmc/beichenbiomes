//! Enchantment engine: 26.1 enchantments are data-driven — definitions live in
//! the `minecraft:enchantment` synchronized registry
//! (`mc_data::synced::ALL` → SNBT payloads decoded with `Enchantment.CODEC`,
//! `Enchantment`). This module parses the registry SNBT once into a
//! lazily-built table and evaluates the effect components +
//! `ConditionalEffect` requirements generically, so it handles every vanilla
//! enchant (plus data-added ones) without hardcoded numbers.
//!
//! Ports `EnchantmentHelper` (`EnchantmentHelper`) and the
//! `EnchantmentValueEffect`/`LevelBasedValue`/`LootItemCondition` decode path.
//!
//! Floating-point: everything is `f32` — vanilla does float math here.
//!
//! ## Evaluation model
//! - Level-based values (`LevelBasedValue`) are `f32`.
//! - `LootContext` is collapsed to an `EnchantContext` carrying the three
//!   parameters the vanilla enchant conditions actually read
//!   (`damageContext`/`itemContext`/`entityContext`,
//!   `Enchantment`): enchantment level, damage source flags,
//!   attacker/victim/tool references.
//! - `RandomSource` is abstracted by [`Rand`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use mc_data::synced;
use mc_data::tags;
use mc_nbt::{snbt, Compound, Tag};
use crate::attributes::{EquipmentSlot, ModifierOp, SlotGroup};
use crate::durability;

// ---------------------------------------------------------------------------
// RNG abstraction
// ---------------------------------------------------------------------------

/// Minimal `RandomSource` slice needed by the enchant machinery
/// (`RandomSource` used by `EnchantmentValueEffect.process` /
/// `LootItemRandomChanceCondition.test`). All vanilla paths we port only draw
/// `nextFloat` and, for `RemoveBinomial` with a large n, `nextGaussian`.
pub trait Rand {
    /// `RandomSource.nextFloat()` — uniform `[0,1)`.
    fn next_float(&mut self) -> f32;
    /// `RandomSource.nextInt(bound)` — `[0, bound)`. Implementations backed
    /// by a real `RandomSource` override this; the fallback scales a float
    /// (only used by test/synthetic RNGs).
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            return 0;
        }
        ((self.next_float() * bound as f32) as i32).min(bound - 1)
    }
    /// `RandomSource.nextGaussian()` — standard normal. Default uses the
    /// Box–Muller of two `nextFloat` calls (matches a `java.util.Random`
    /// seeded normally only approximately; pass a real RNG adapter for
    /// exactness).
    fn next_gaussian(&mut self) -> f64 {
        let u1 = (1.0 - self.next_float() as f64).max(f64::MIN_POSITIVE);
        let u2 = self.next_float() as f64;
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
    }
}

/// No-op RNG used for effects that never sample (most evaluators). Panics if
/// actually sampled — call `process` variants that take `&mut dyn Rand` when
/// `RemoveBinomial`/`random_chance` can fire.
pub struct NoRand;
impl Rand for NoRand {
    fn next_float(&mut self) -> f32 {
        panic!("NoRand sampled")
    }
}

/// A real `RandomSource` for the paths that draw (enchantment selection).
impl Rand for mc_random::LegacyRandomSource {
    fn next_float(&mut self) -> f32 {
        mc_random::LegacyRandomSource::next_float(self)
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        mc_random::LegacyRandomSource::next_int_bound(self, bound)
    }
    /// `RandomSource.nextGaussian()` — the legacy polar pair, so `RemoveBinomial`'s large-n branch draws what vanilla draws.
    fn next_gaussian(&mut self) -> f64 {
        mc_random::LegacyRandomSource::next_gaussian(self)
    }
}

// ---------------------------------------------------------------------------
// LevelBasedValue (LevelBasedValue — all record variants)
// ---------------------------------------------------------------------------

/// `LevelBasedValue` (`LevelBasedValue`). `Constant` covers the
/// either-coded bare float form (`CODEC = Codec.either(Constant, DISPATCH)`).
#[derive(Clone, Debug)]
pub enum LevelValue {
    /// Bare float literal.
    Constant(f32),
    /// `linear`: `{base, per_level_above_first}` →
    /// `base + per_level_above_first * (level - 1)` (line 157).
    Linear { base: f32, per_level_above_first: f32 },
    /// `clamped`: `{value, min, max}` → `Mth.clamp(value.calculate(l))`.
    Clamped { value: Box<LevelValue>, min: f32, max: f32 },
    /// `exponent`: `{base, power}` → `base^power`.
    Exponent { base: Box<LevelValue>, power: Box<LevelValue> },
    /// `fraction`: `{numerator, denominator}` → 0 if denom == 0.
    Fraction { numerator: Box<LevelValue>, denominator: Box<LevelValue> },
    /// `levels_squared`: `{added}` → `level² + added`.
    LevelsSquared { added: f32 },
    /// `lookup`: `{values, fallback}` — `values[level-1]` or fallback
    /// (lines 176-178).
    Lookup { values: Vec<f32>, fallback: Box<LevelValue> },
}

impl LevelValue {
    /// `LevelBasedValue.calculate(int level)` — f32 math.
    pub fn calculate(&self, level: i32) -> f32 {
        match self {
            LevelValue::Constant(v) => *v,
            LevelValue::Linear { base, per_level_above_first } => {
                base + per_level_above_first * (level - 1) as f32
            }
            LevelValue::Clamped { value, min, max } => clamp(value.calculate(level), *min, *max),
            LevelValue::Exponent { base, power } => {
                base.calculate(level).powf(power.calculate(level))
            }
            LevelValue::Fraction { numerator, denominator } => {
                let d = denominator.calculate(level);
                if d == 0.0 { 0.0 } else { numerator.calculate(level) / d }
            }
            // `Mth.square(int)` (`Mth`) is `x * x` in Java int
            // arithmetic: it wraps, it does not saturate or promote to float.
            LevelValue::LevelsSquared { added } => {
                level.wrapping_mul(level) as f32 + added
            }
            LevelValue::Lookup { values, fallback } => {
                if level >= 1 && (level as usize) <= values.len() {
                    values[level as usize - 1]
                } else {
                    fallback.calculate(level)
                }
            }
        }
    }
}

/// Decode a `LevelBasedValue` from the encoded NBT
/// (`LevelBasedValue.CODEC` — either bare float or `{type: …, fields}`).
pub fn parse_level_value(tag: &Tag) -> Option<LevelValue> {
    match tag {
        Tag::Float(v) => Some(LevelValue::Constant(*v)),
        Tag::Double(v) => Some(LevelValue::Constant(*v as f32)),
        Tag::Byte(v) => Some(LevelValue::Constant(f32::from(*v))),
        Tag::Short(v) => Some(LevelValue::Constant(f32::from(*v))),
        Tag::Int(v) => Some(LevelValue::Constant(*v as f32)),
        Tag::Long(v) => Some(LevelValue::Constant(*v as f32)),
        Tag::Compound(c) => {
            let ty = c.get_str("type")?;
            let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
            Some(match ty {
                "linear" => LevelValue::Linear {
                    base: c.get("base").and_then(Tag::as_f64)? as f32,
                    per_level_above_first: c
                        .get("per_level_above_first")
                        .and_then(Tag::as_f64)? as f32,
                },
                "clamped" => LevelValue::Clamped {
                    value: Box::new(parse_level_value(c.get("value")?)?),
                    min: c.get("min").and_then(Tag::as_f64)? as f32,
                    max: c.get("max").and_then(Tag::as_f64)? as f32,
                },
                "exponent" => LevelValue::Exponent {
                    base: Box::new(parse_level_value(c.get("base")?)?),
                    power: Box::new(parse_level_value(c.get("power")?)?),
                },
                "fraction" => LevelValue::Fraction {
                    numerator: Box::new(parse_level_value(c.get("numerator")?)?),
                    denominator: Box::new(parse_level_value(c.get("denominator")?)?),
                },
                "levels_squared" => LevelValue::LevelsSquared {
                    added: c.get("added").and_then(Tag::as_f64)? as f32,
                },
                "lookup" => {
                    let values = c
                        .get_list("values")?
                        .iter()
                        .filter_map(|t| t.as_f64().map(|v| v as f32))
                        .collect();
                    LevelValue::Lookup {
                        values,
                        fallback: Box::new(parse_level_value(c.get("fallback")?)?),
                    }
                }
                _ => return None,
            })
        }
        _ => None,
    }
}

/// `Mth.clamp` float variant (`Mth`) — Java semantics:
/// `value < min ? min : Math.min(value, max)`; NaN propagates like
/// `Math.min(NaN, max)` → NaN on the Java side; Rust `f32::clamp` panics on
/// NaN, so we spell it out.
#[inline]
pub fn clamp(value: f32, min: f32, max: f32) -> f32 {
    if value.is_nan() {
        return f32::NAN;
    }
    if value < min {
        min
    } else {
        value.min(max)
    }
}

// ---------------------------------------------------------------------------
// Loot-item conditions used by vanilla enchant JSON
// (ConditionalEffect.matches → LootItemCondition.test)
// ---------------------------------------------------------------------------

/// An entity tag id + optional member query. Vanilla's `entity_properties`
/// predicate only ever uses `type` for enchant conditions (e.g.
/// `#minecraft:sensitive_to_smite`, `#minecraft:arrows`), plus `flags.is_flying`
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EntityQuery<'a> {
    /// Registry id of the entity type (protocol id in `mc-data` entity table /
    pub entity_type_id: Option<u32>,
    /// Exact entity type name, e.g. `minecraft:zombie`. Either field may be
    /// supplied; the entity-type tag check uses `entity_type_id` (and falls
    /// back to resolving `entity_type_name` → id).
    pub entity_type_name: Option<&'a str>,
    /// `Entity.isFallFlying()` (elytra gliding).
    pub is_fall_flying: bool,
    /// `Entity.fallDistance`.
    pub fall_distance: f64,
    /// `entity instanceof Player`.
    pub is_player: bool,
    /// `Entity.onGround()`.
    pub on_ground: bool,
    /// `Entity.isOnFire()`.
    pub on_fire: bool,
    /// `Entity.isCrouching()`.
    pub sneaking: bool,
    /// `Entity.isSprinting()`.
    pub sprinting: bool,
    /// `Entity.isSwimming()`.
    pub swimming: bool,
    /// `EntityFlagsPredicate.isFlying`: `isFallFlying() ||
    /// (Player && abilities.flying)` (`EntityFlagsPredicate`).
    pub flying: bool,
    /// `LivingEntity.isBaby()` (`EntityFlagsPredicate.is_baby`).
    pub baby: bool,
    /// `Entity.isInWater()`.
    pub in_water: bool,
    /// `Entity.getVehicle() != null` — `EntityPredicate.vehicle`
    /// (`EntityPredicate`).
    pub vehicle: bool,
    /// `type_specific/player` fields (`PlayerPredicate`): gamemode id
    /// (0 survival … 3 spectator) and food level.
    pub player_gamemode: Option<u8>,
    pub player_food_level: Option<i32>,
    /// `Entity.tickCount` — `entity_properties.periodic_tick`.
    pub tick_count: i32,
    /// `Entity.getKnownMovement().horizontalDistanceSqr()` —
    /// `MovementPredicate.horizontalSpeed` compares the squared value
    /// (`MovementPredicate`).
    pub horizontal_speed_sqr: f64,
    /// Block name the entity's movement is affected by
    /// (`EntityPredicate.movement_affected_by` → `getBlockStateOnLegacy`),
    /// e.g. `minecraft:soul_sand`.
    pub movement_affected_by: Option<&'a str>,
    /// `ORIGIN` block `canSeeSky` — nested `entity_properties.location`
    /// predicates (`EntityPredicate.location`). Precomputed by the caller:
    /// the rules layer has no world access.
    pub can_see_sky: Option<bool>,
}

/// What the damage-context conditions need (`Enchantment.damageContext`,
/// `Enchantment`).
#[derive(Clone, Copy, Debug, Default)]
pub struct EntityRef<'a> {
    pub entity_type_id: Option<u32>,
    pub entity_type_name: Option<&'a str>,
    pub is_fall_flying: bool,
    pub fall_distance: f64,
    pub is_player: bool,
}

impl<'a> From<EntityRef<'a>> for EntityQuery<'a> {
    fn from(v: EntityRef<'a>) -> Self {
        EntityQuery {
            entity_type_id: v.entity_type_id,
            entity_type_name: v.entity_type_name,
            is_fall_flying: v.is_fall_flying,
            fall_distance: v.fall_distance,
            is_player: v.is_player,
            ..Default::default()
        }
    }
}

/// Tool predicate context for `match_tool`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolQuery<'a> {
    /// Item registry id (`Item.0`), if any.
    pub item_id: Option<u32>,
    /// Item registry name (`minecraft:arrow`), if any.
    pub item_name: Option<&'a str>,
}

/// Damage-source flags read by `damage_source_properties`
/// (`DamageSourcePredicate.matches`): the `tags` list of
/// `{id, expected}` + `is_direct` + `direct_entity`/`source_entity`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DamageQuery<'a> {
    /// Damage type id — index in the `minecraft:damage_type` synced registry
    /// (`mc_data::synced::entry_id("minecraft:damage_type", name)`).
    pub damage_type_id: Option<u32>,
    /// `damageSource.isDirect()` — `causingEntity == directEntity`.
    pub is_direct: Option<bool>,
    /// Direct-attacking entity (`source.getDirectEntity()`).
    pub direct_entity: Option<EntityQuery<'a>>,
    /// Source entity (`source.getEntity()`).
    pub attacker: Option<EntityQuery<'a>>,
    /// `LootContextParams.ORIGIN` of the damage context
    /// (`Enchantment.damageContext`, `Enchantment`: the
    /// victim's position) — the weather/sky data `weather_check` and the
    /// `entity_properties location` predicates read. Callers that know the
    /// world fill it; `None` leaves those predicates unknown (→ `false`).
    pub location: Option<LocationQuery>,
}

/// Loosely-typed location context for `location_check`/`entity_properties`
/// `location` fields (rarely used by the enchant JSON we care about).
/// Values we model: `can_see_sky` (block predicate `can_see_sky` boolean),
/// `weather` predicates.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocationQuery {
    /// `block.canSeeSky` predicate.
    pub can_see_sky: Option<bool>,
    /// `weather_check` fields.
    pub thundering: Option<bool>,
    pub raining: Option<bool>,
    /// Block registry id of the ORIGIN block (`LocationPredicate.block` →
    /// `BlockPredicate.matches`, `BlockPredicate`): the `blocks` holder
    /// set (`#tag` or names) is checked against it. `None` leaves it unknown.
    pub block: Option<u16>,
}

/// Collapsed `LootContext` for the enchanted_damage / enchanted_item /
/// enchanted_entity parameter sets. `level` = `ENCHANTMENT_LEVEL`.
#[derive(Clone, Debug, Default)]
pub struct EnchantContext<'a> {
    /// `LootContextParams.ENCHANTMENT_LEVEL`.
    pub level: i32,
    /// Damage-source view (may be `None` for item/entity contexts).
    pub damage: Option<DamageQuery<'a>>,
    /// `LootContextParams.THIS_ENTITY` (victim in damage contexts).
    pub this_entity: Option<EntityQuery<'a>>,
    /// `LootContextParams.TOOL` (`itemContext`) — the enchanted item as an
    /// `ItemPredicate` subject.
    pub tool: Option<ToolQuery<'a>>,
    /// `LootContextParams.ENCHANTMENT_ACTIVE` (location context).
    pub enchantment_active: Option<bool>,
    /// Location/weather data (only read by `location_check`/`weather_check`).
    pub location: Option<LocationQuery>,
}

/// `TagPredicate` entry inside `damage_source_properties.predicate.tags`
/// (`{id, expected}`). Membership is checked against the `minecraft:damage_type`
/// tag table.
#[derive(Clone, Copy, Debug)]
pub struct DamageTagCheck {
    /// Tag name, e.g. `minecraft:bypasses_invulnerability`.
    pub id: &'static str,
    /// `expected` field — true = must be in tag, false = must not be.
    pub expected: bool,
}

/// `EnchantContext`-driven predicate evaluation for a decoded `LootItemCondition`
/// NBT (`requirements` on `ConditionalEffect`, plus nested conditions).
///
/// Supported vanilla condition types used by `data/minecraft/enchantment/*`:
/// `all_of`, `any_of`, `inverted`, `damage_source_properties`,
/// `entity_properties`, `random_chance`, `match_tool`, `location_check`,
/// `weather_check`, `enchantment_active_check`. Unknown conditions return
/// `EvalOutcome::Unknown` so the caller decides (defensive default → treat as
/// `false`, same as a failed requirement, but flagged).
pub fn eval_condition(tag: &Compound, ctx: &EnchantContext, rand: &mut dyn Rand) -> bool {
    eval_condition_t(tag, ctx, rand).unwrap_or(false)
}

/// Tri-state version: `None` = unknown condition type.
pub fn eval_condition_t(
    tag: &Compound,
    ctx: &EnchantContext,
    rand: &mut dyn Rand,
) -> Option<bool> {
    // 26.3 dispatches conditions on `type` (LootItemCondition); 26.2's key was
    // `condition`. Both are read, `condition` first so a 26.2 file with a payload `type` wins.
    let cond = tag.get_str("condition").or_else(|| tag.get_str("type"))?;
    let cond = cond.strip_prefix("minecraft:").unwrap_or(cond);
    Some(match cond {
        "all_of" => {
            let terms = tag.get_list("terms")?;
            terms.iter().all(|t| {
                t.as_compound()
                    .is_some_and(|c| eval_condition_t(c, ctx, rand).unwrap_or(false))
            })
        }
        "any_of" => {
            let terms = tag.get_list("terms")?;
            terms.iter().any(|t| {
                t.as_compound()
                    .is_some_and(|c| eval_condition_t(c, ctx, rand).unwrap_or(false))
            })
        }
        "inverted" => {
            let term = tag.get_compound("term")?;
            !eval_condition_t(term, ctx, rand).unwrap_or(false)
        }
        "damage_source_properties" => eval_damage_source_predicate(tag, ctx)?,
        "entity_properties" => eval_entity_property(tag, ctx)?,
        "random_chance" => eval_random_chance(tag, ctx, rand)?,
        "match_tool" => eval_match_tool(tag, ctx)?,
        "location_check" => eval_location_check(tag, ctx)?,
        "weather_check" => eval_weather_check(tag, ctx)?,
        // `EnchantmentActiveCheck.test` (`EnchantmentActiveCheck`): the context's
        // active flag must equal the condition's `active` (default true).
        "enchantment_active_check" => ctx.enchantment_active.unwrap_or(false) == tag.get_bool("active").unwrap_or(true),
        // Conditions we never see in the enchantment set but keep from
        // silently dropping to false.
        "entity_scores" | "value_check" | "time_check" | "block_state_properties" => {
            return None
        }
        _ => return None,
    })
}

fn eval_damage_source_predicate(tag: &Compound, ctx: &EnchantContext) -> Option<bool> {
    // DamageSourcePredicate.matches: requires non-null damage source + origin.
    let Some(dmg) = ctx.damage.as_ref() else { return Some(false) };
    let Some(pred) = tag.get_compound("predicate") else {
        return Some(true);
    };
    // `tags` list of `{id, expected}` (`DamageSourcePredicate.matches` line 33):
    if let Some(list) = pred.get_list("tags") {
        for t in list.iter() {
            let Some(c) = t.as_compound() else { continue };
            let Some(tag_name) = c.get_str("id") else { continue };
            // 26.3 writes tag ids with their `#` inside `DamageSourcePredicate`'s holder set
            // (`data/minecraft/enchantment/fire_protection.json`: `#minecraft:is_fire`); the
            // 26.2 files write them bare. The predicate always means the tag.
            let tag_name = tag_name.strip_prefix('#').unwrap_or(tag_name);
            let expected = c.get_bool("expected").unwrap_or(true);
            let in_tag = dmg
                .damage_type_id
                .is_some_and(|id| tags::contains("minecraft:damage_type", tag_name, id as u16));
            if in_tag != expected {
                return Some(false);
            }
        }
    }
    // `is_direct` field (`DamageSourcePredicate` line 44).
    if let Some(want) = pred.get_bool("is_direct") {
        if Some(want) != dmg.is_direct {
            return Some(false);
        }
    }
    // `direct_entity`/`source_entity` sub-predicates.
    if let Some(c) = pred.get_compound("direct_entity") {
        let e = dmg.direct_entity.unwrap_or_default();
        if !eval_entity_predicate(c, &e, None) {
            return Some(false);
        }
    }
    if let Some(c) = pred.get_compound("source_entity") {
        let e = dmg.attacker.unwrap_or_default();
        if !eval_entity_predicate(c, &e, None) {
            return Some(false);
        }
    }
    Some(true)
}

/// `LootItemEntityPropertyCondition.test` — `entity` selects which context
/// entity the `predicate` reads (`this`/`attacker`/`direct_attacker`).
fn eval_entity_property(tag: &Compound, ctx: &EnchantContext) -> Option<bool> {
    let target = tag.get_str("entity").unwrap_or("this");
    let entity: Option<EntityQuery> = match target {
        "this" => ctx.this_entity,
        "attacker" => ctx.damage.and_then(|d| d.attacker),
        "direct_attacker" => ctx.damage.and_then(|d| d.direct_entity),
        "damaging_entity" => ctx.damage.and_then(|d| d.direct_entity),
        "victim" => ctx.this_entity,
        _ => return None,
    };
    let Some(e) = entity else { return Some(false) };
    let Some(pred) = tag.get_compound("predicate") else {
        return Some(true);
    };
    Some(eval_entity_predicate(pred, &e, ctx.location))
}

/// Look up a predicate field by its codec name. The synced SNBT writes the
/// namespaced form (`minecraft:flags`), which is what vanilla's codecs use;
/// the bare form is accepted too.
fn pred_field<'a>(c: &'a Compound, name: &str) -> Option<&'a Tag> {
    c.get(name).or_else(|| {
        let full = format!("minecraft:{name}");
        c.get(&full)
    })
}

fn pred_compound<'a>(c: &'a Compound, name: &str) -> Option<&'a Compound> {
    pred_field(c, name).and_then(Tag::as_compound)
}

fn pred_str<'a>(c: &'a Compound, name: &str) -> Option<&'a str> {
    pred_field(c, name).and_then(Tag::as_str)
}

/// `EntityPredicate` (`advancements/predicates/entity/EntityPredicate`)
/// fields used by the vanilla enchantment JSON: entity type, flags,
/// movement (+`movement_affected_by`), `vehicle`, `type_specific/player`,
/// `periodic_tick` and `location`.
fn eval_entity_predicate(pred: &Compound, e: &EntityQuery, loc: Option<LocationQuery>) -> bool {
    if let Some(ty) = pred_str(pred, "entity_type") {
        // Vanilla resolves a `HolderSet<EntityType>`: `#tag` or bare name.
        let matches = if let Some(tag_name) = ty.strip_prefix('#') {
            let id = match e.entity_type_id {
                Some(id) => id,
                None => match e
                    .entity_type_name
                    .and_then(|n| mc_data::entity::EntityType::from_name(n))
                {
                    Some(t) => t.0 as u32,
                    None => return false,
                },
            };
            tags::contains("minecraft:entity_type", tag_name, id as u16)
        } else {
            // Bare type name.
            match e.entity_type_name {
                Some(n) => strip_ns(n) == strip_ns(ty),
                None => false,
            }
        };
        if !matches {
            return false;
        }
    }
    if let Some(flags) = pred_compound(pred, "flags") {
        // `EntityFlagsPredicate.matches` (`EntityFlagsPredicate`).
        let checks = [
            ("is_on_ground", e.on_ground),
            ("is_on_fire", e.on_fire),
            ("is_sneaking", e.sneaking),
            ("is_sprinting", e.sprinting),
            ("is_swimming", e.swimming),
            ("is_flying", e.flying),
            ("is_baby", e.baby),
            ("is_in_water", e.in_water),
            ("is_fall_flying", e.is_fall_flying),
        ];
        for (name, value) in checks {
            if let Some(want) = flags.get_bool(name) {
                if want != value {
                    return false;
                }
            }
        }
    }
    if let Some(mv) = pred_compound(pred, "movement") {
        if let Some(fd) = mv.get_compound("fall_distance") {
            if !float_range_matches(fd, e.fall_distance as f32) {
                return false;
            }
        }
        if let Some(hs) = mv.get_compound("horizontal_speed") {
            if !float_range_matches(hs, e.horizontal_speed_sqr as f32) {
                return false;
            }
        }
    }
    if let Some(mab) = pred_compound(pred, "movement_affected_by") {
        if let Some(block) = mab.get_compound("block") {
            let Some(state_name) = e.movement_affected_by else {
                return false;
            };
            let Some(block_id) = mc_data::block::Block::from_name(state_name) else {
                return false;
            };
            if let Some(list) = block.get("blocks").and_then(Tag::as_str) {
                let ok = if let Some(tag_name) = list.strip_prefix('#') {
                    tags::block_contains(tag_name, block_id.0)
                } else {
                    strip_ns(state_name) == strip_ns(list)
                };
                if !ok {
                    return false;
                }
            }
        }
    }
    if pred_field(pred, "vehicle").is_some() && !e.vehicle {
        return false;
    }
    if let Some(ts) = pred_compound(pred, "type_specific/player") {
        if let Some(gm) = ts.get("gamemode").and_then(Tag::as_str) {
            let wanted = match gm {
                "survival" => 0,
                "creative" => 1,
                "adventure" => 2,
                "spectator" => 3,
                _ => return false,
            };
            if e.player_gamemode != Some(wanted) {
                return false;
            }
        }
        if let Some(gm_list) = ts.get("gamemode").and_then(Tag::as_list) {
            let ok = gm_list.iter().any(|t| {
                let name = t.as_str().unwrap_or("");
                let id = match name {
                    "survival" => 0,
                    "creative" => 1,
                    "adventure" => 2,
                    "spectator" => 3,
                    _ => return false,
                };
                e.player_gamemode == Some(id)
            });
            if !ok {
                return false;
            }
        }
        if let Some(food) = ts.get_compound("food") {
            if let Some(level) = food.get_compound("level") {
                let food_level = e.player_food_level.unwrap_or(-1);
                if !float_range_matches(level, food_level as f32) {
                    return false;
                }
            }
        }
    }
    if let Some(n) = pred_field(pred, "periodic_tick").and_then(Tag::as_f64) {
        let n = n as i32;
        if n > 0 && e.tick_count.rem_euclid(n) != 0 {
            return false;
        }
    }
    if let Some(loc_pred) = pred_compound(pred, "location") {
        if let Some(want) = loc_pred.get_bool("can_see_sky") {
            let Some(actual) = e.can_see_sky.or(loc.and_then(|l| l.can_see_sky)) else {
                return false;
            };
            if want != actual {
                return false;
            }
        }
        // Block/fluid predicates need world access; the caller precomputes
        // the sky flag only, so an unmodelled block predicate fails closed.
        if loc_pred.get("blocks").is_some() || loc_pred.get("fluids").is_some() {
            return false;
        }
    }
    true
}

/// `FloatRange` / `IntRange` predicate fields `min`/`max` (either may be
/// omitted). Values may be numbers or `{min, max}` compounds handled by
/// callers; this variant handles the `{min, max}` compound form.
fn float_range_matches(c: &Compound, value: f32) -> bool {
    if let Some(min) = c.get("min").and_then(Tag::as_f64) {
        if value < min as f32 {
            return false;
        }
    }
    if let Some(max) = c.get("max").and_then(Tag::as_f64) {
        if value > max as f32 {
            return false;
        }
    }
    true
}

/// `random_chance` — `chance` is a `NumberProvider` (constant or
/// `{type:"enchantment_level", amount: LevelBasedValue}` for thorns).
fn eval_random_chance(
    tag: &Compound,
    ctx: &EnchantContext,
    rand: &mut dyn Rand,
) -> Option<bool> {
    let chance = eval_number_provider(tag.get("chance")?, ctx)?;
    Some(rand.next_float() < chance)
}

/// `NumberProvider` evaluation for the constant/enchantment_level forms used
/// by vanilla enchant requirements.
fn eval_number_provider(tag: &Tag, ctx: &EnchantContext) -> Option<f32> {
    match tag {
        Tag::Float(_) | Tag::Double(_) | Tag::Int(_) | Tag::Short(_) | Tag::Byte(_) | Tag::Long(_) => {
            tag.as_f64().map(|v| v as f32)
        }
        Tag::Compound(c) => {
            let ty = c.get_str("type")?;
            let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
            match ty {
                "constant" => c.get("value").and_then(Tag::as_f64).map(|v| v as f32),
                "enchantment_level" => {
                    let amount = parse_level_value(c.get("amount")?)?;
                    Some(amount.calculate(ctx.level))
                }
                // `uniform`, `binomial`, `score` etc. aren't used by enchant
                // JSON; return None (unsupported).
                _ => None,
            }
        }
        _ => None,
    }
}

/// `match_tool` (`MatchTool.test`) — `predicate.items` is an item id or
/// `#tag`; `item_context` supplies the tool's item id/name.
fn eval_match_tool(tag: &Compound, ctx: &EnchantContext) -> Option<bool> {
    let Some(tool) = ctx.tool else { return Some(false) };
    let Some(pred) = tag.get_compound("predicate") else {
        return Some(true);
    };
    let Some(items) = pred.get("items") else {
        return Some(true);
    };
    Some(item_predicate_matches(items, &tool))
}

fn item_predicate_matches(items: &Tag, tool: &ToolQuery) -> bool {
    match items {
        Tag::String(s) => {
            if let Some(tag_name) = s.strip_prefix('#') {
                let id = match tool.item_id {
                    Some(id) => id,
                    None => match tool
                        .item_name
                        .and_then(|n| mc_data::item::Item::from_name(n))
                    {
                        Some(it) => it.0 as u32,
                        None => return false,
                    },
                };
                tags::contains("minecraft:item", tag_name, id as u16)
            } else {
                match tool.item_name {
                    Some(n) => strip_ns(n) == strip_ns(s),
                    None => false,
                }
            }
        }
        Tag::List(l) => l.iter().any(|t| item_predicate_matches(t, tool)),
        _ => false,
    }
}

fn eval_location_check(tag: &Compound, ctx: &EnchantContext) -> Option<bool> {
    // `LocationCheck` → `LocationPredicate.matches` (`LocationPredicate`):
    // the `block` predicate against the ORIGIN block (channeling's lightning-rod
    // branch: `blocks: #minecraft:lightning_rods`) and the top-level `can_see_sky`.
    let Some(pred) = tag.get("predicate") else {
        return Some(true);
    };
    let Some(c) = pred.as_compound() else { return Some(true) };
    let Some(loc) = ctx.location else { return Some(false) };
    if let Some(block) = c.get_compound("block") {
        if let Some(want) = block.get_bool("can_see_sky") {
            if Some(want) != loc.can_see_sky {
                return Some(false);
            }
        }
        if let Some(blocks) = block.get("blocks") {
            let Some(id) = loc.block else { return None };
            if !block_holder_set_matches(blocks, id) {
                return Some(false);
            }
        }
        // `fluids`/`state`/`nbt` predicates need more world access than the
        // ORIGIN view carries — unknown.
        if block.get("fluids").is_some() {
            return None;
        }
    }
    if let Some(want) = c.get_bool("can_see_sky") {
        if Some(want) != loc.can_see_sky {
            return Some(false);
        }
    }
    Some(true)
}

/// `HolderSet<Block>` membership (`BlockPredicate.blocks`): a `#tag`, a block
/// name, or a list of either. `block_id` is the `Block` registry id.
fn block_holder_set_matches(set: &Tag, block_id: u16) -> bool {
    match set {
        Tag::String(s) => match s.strip_prefix('#') {
            Some(tag_name) => tags::block_contains(tag_name, block_id),
            None => strip_ns(mc_data::block::Block(block_id).name()) == strip_ns(s),
        },
        Tag::List(l) => l.iter().any(|t| block_holder_set_matches(t, block_id)),
        _ => false,
    }
}

fn eval_weather_check(tag: &Compound, ctx: &EnchantContext) -> Option<bool> {
    let Some(loc) = ctx.location else { return Some(false) };
    if let Some(want) = tag.get_bool("thundering") {
        if Some(want) != loc.thundering {
            return Some(false);
        }
    }
    if let Some(want) = tag.get_bool("raining") {
        if Some(want) != loc.raining {
            return Some(false);
        }
    }
    Some(true)
}

#[inline]
fn strip_ns(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}

// ---------------------------------------------------------------------------
// EnchantmentValueEffect + EnchantmentEntityEffect decode
// (EnchantmentValueEffect bootstrap + effects/*)
// ---------------------------------------------------------------------------

/// `EnchantmentValueEffect` (`effects/EnchantmentValueEffect`).
/// `process(level, random, input)`.
#[derive(Clone, Debug)]
pub enum ValueEffect {
    /// `add` — `input + value(level)` (`AddValue`).
    Add(LevelValue),
    /// `set` — `value(level)` (`SetValue`).
    Set(LevelValue),
    /// `multiply` — `input * factor(level)` (`MultiplyValue`).
    Multiply(LevelValue),
    /// `all_of` — fold each effect in order (`AllOf.ValueEffects`).
    AllOf(Vec<ValueEffect>),
    /// `remove_binomial` — reduces a float amount by a Binomial(n,p) count;
    /// falls back to Gaussian approx for large n (`RemoveBinomial`).
    RemoveBinomial(LevelValue),
    /// `exponential` — `input * base^exponent` (`ScaleExponentially`).
    Exponential { base: LevelValue, exponent: LevelValue },
}

impl ValueEffect {
    /// `EnchantmentValueEffect.process`.
    pub fn process(&self, level: i32, rand: &mut dyn Rand, input: f32) -> f32 {
        match self {
            ValueEffect::Add(v) => input + v.calculate(level),
            ValueEffect::Set(v) => v.calculate(level),
            ValueEffect::Multiply(f) => input * f.calculate(level),
            ValueEffect::AllOf(effects) => {
                let mut v = input;
                for e in effects {
                    v = e.process(level, rand, v);
                }
                v
            }
            ValueEffect::Exponential { base, exponent } => {
                input * base.calculate(level).powf(exponent.calculate(level))
            }
            ValueEffect::RemoveBinomial(chance) => {
                // `RemoveBinomial.process` (lines 22-39).
                let p = chance.calculate(level);
                let n = input;
                let mut drop = 0i64;
                if !(n <= 128.0) && !(n * p < 20.0) && !(n * (1.0 - p) < 20.0) {
                    let miu = (n as f64 * p as f64).floor();
                    let sigma = (n as f64 * p as f64 * (1.0 - p as f64)).sqrt();
                    drop = (miu + rand.next_gaussian() * sigma).round() as i64;
                    drop = drop.clamp(0, n as i64);
                } else {
                    let n_i = n as i64;
                    for _ in 0..n_i.max(0) {
                        if rand.next_float() < p {
                            drop += 1;
                        }
                    }
                }
                n - drop as f32
            }
        }
    }
}

/// Decode an `EnchantmentValueEffect` (`CODEC` dispatch on `type`).
pub fn parse_value_effect(tag: &Tag) -> Option<ValueEffect> {
    let c = tag.as_compound()?;
    let ty = c.get_str("type")?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    Some(match ty {
        "add" => ValueEffect::Add(parse_level_value(c.get("value")?)?),
        "set" => ValueEffect::Set(parse_level_value(c.get("value")?)?),
        "multiply" => ValueEffect::Multiply(parse_level_value(c.get("factor")?)?),
        "all_of" => {
            let effects = c
                .get_list("effects")?
                .iter()
                .filter_map(parse_value_effect)
                .collect();
            ValueEffect::AllOf(effects)
        }
        "remove_binomial" => ValueEffect::RemoveBinomial(parse_level_value(c.get("chance")?)?),
        "exponential" => ValueEffect::Exponential {
            base: parse_level_value(c.get("base")?)?,
            exponent: parse_level_value(c.get("exponent")?)?,
        },
        _ => return None,
    })
}

/// `EnchantmentTarget` (`EnchantmentTarget`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnchantTarget {
    Attacker,
    DamagingEntity,
    Victim,
}

impl EnchantTarget {
    fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "attacker" => EnchantTarget::Attacker,
            "damaging_entity" => EnchantTarget::DamagingEntity,
            "victim" => EnchantTarget::Victim,
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------
// Enchantment definition cache — one parse of `synced::ALL` SNBT.
// ---------------------------------------------------------------------------

/// One parsed vanilla enchantment definition.
#[derive(Clone, Debug)]
pub struct EnchantmentDef {
    /// Entry name, e.g. `minecraft:sharpness` (owned: pack definitions are
    /// not `'static`).
    pub name: String,
    /// `definition.slots` — `EquipmentSlotGroup` names (`Enchantment`).
    pub slots: Vec<SlotGroup>,
    /// `definition.max_level`.
    pub max_level: i32,
    /// `definition.weight`.
    pub weight: i32,
    /// `definition.anvil_cost`.
    pub anvil_cost: i32,
    /// `exclusive_set` raw value (`"#minecraft:exclusive_set/armor"` or list).
    pub exclusive_set: Vec<String>,
    /// `supported_items`/`primary_items` raw references (item id or `#tag`).
    pub supported_items: Option<String>,
    pub primary_items: Option<String>,
    /// `min_cost`/`max_cost` (`Enchantment.Cost`: base + perLevelAboveFirst).
    pub min_cost_base: i32,
    pub min_cost_per_level: i32,
    pub max_cost_base: i32,
    pub max_cost_per_level: i32,
    /// Raw `effects` component map, kept for the effect accessors below.
    pub effects: Compound,
}

impl EnchantmentDef {
    /// `Enchantment.matchingSlot(slot)` (`Enchantment`).
    pub fn matches_slot(&self, slot: EquipmentSlot) -> bool {
        self.slots.iter().any(|g| g.matches(slot))
    }

    /// `Enchantment.getMinCost(level)` — `Cost.calculate`.
    pub fn min_cost(&self, level: i32) -> i32 {
        self.min_cost_base + (level - 1) * self.min_cost_per_level
    }

    /// `Enchantment.getMaxCost(level)`.
    pub fn max_cost(&self, level: i32) -> i32 {
        self.max_cost_base + (level - 1) * self.max_cost_per_level
    }

    /// `Enchantment.isSupportedItem`
    /// (`Enchantment`) /
    /// `Enchantment.canEnchant`
    /// (`Enchantment`): the item is in
    /// the enchantment's `supported_items` set. This is the ONE applicability
    /// predicate every enchanting source uses (table offers go through
    /// `is_primary_item`, loot/`enchant_randomly`/anvils through this one).
    /// A definition without `supported_items` supports nothing: `Enchantment
    /// .CODEC` requires the field, so the only way to lack it is a pack entry
    /// that failed validation.
    pub fn is_supported_item(&self, item: mc_data::item::Item) -> bool {
        self.supported_items.as_deref().is_some_and(|r| reference_accepts_item(r, item))
    }

    /// `Enchantment.isPrimaryItem`
    /// (`Enchantment`): supported by
    /// the item AND, when the definition narrows it, in `primary_items`.
    pub fn is_primary_item(&self, item: mc_data::item::Item) -> bool {
        self.is_supported_item(item)
            && self.primary_items.as_deref().is_none_or(|r| reference_accepts_item(r, item))
    }
}

/// `HolderSet` reference (`"#minecraft:tag"` or a plain entry id) accepts an
/// item (`HolderSet`'s `contains`, resolved against the
/// vanilla item tags; an unknown tag is an empty set, which contains nothing).
/// `/give`-style bare ids are accepted with the implied `minecraft:` namespace,
/// like the rest of the data layer.
pub fn reference_accepts_item(reference: &str, item: mc_data::item::Item) -> bool {
    match reference.strip_prefix('#') {
        Some(tag) => mc_data::tags::item_contains(tag, item.0),
        None => {
            mc_data::item::Item::from_name(reference) == Some(item)
                || (!reference.contains(':')
                    && mc_data::item::Item::from_name(&format!("minecraft:{reference}")) == Some(item))
        }
    }
}

// ---------------------------------------------------------------------------
// `EnchantmentHelper.selectEnchantment` / `getAvailableEnchantmentResults` —
// the one selection core used by the enchanting table, `enchant_with_levels`,
// `enchant_randomly`'s trade/loot siblings and the enchantment providers.
// ---------------------------------------------------------------------------

/// `EnchantmentHelper.getAvailableEnchantmentResults`
/// (`EnchantmentHelper`): every candidate that fits the item
/// (`isPrimaryItem`, or anything when the target is a plain book) at the
/// highest level whose `[getMinCost, getMaxCost]` band contains `value`.
/// `candidates` keeps the caller's stream order — the tag/registry order
/// vanilla iterates — because the weighted pick walks the list in it.
pub fn available_enchantment_results(
    reg: &Enchantments,
    value: i32,
    item: mc_data::item::Item,
    is_book: bool,
    candidates: &[String],
) -> Vec<(String, i32)> {
    let mut out = Vec::new();
    for name in candidates {
        let Some(def) = reg.get(name) else { continue };
        if !(is_book || def.is_primary_item(item)) {
            continue;
        }
        for level in (1..=def.max_level).rev() {
            if value >= def.min_cost(level) && value <= def.max_cost(level) {
                out.push((def.name.clone(), level));
                break;
            }
        }
    }
    out
}

/// `WeightedRandom.getRandomItem(random, list, EnchantmentInstance::weight)`
/// (`WeightedRandom`): total weight, then `nextInt(total)` and a
/// walk in list order. A zero total draws nothing and picks nothing.
fn weighted_enchantment_pick(
    reg: &Enchantments,
    rng: &mut dyn Rand,
    list: &[(String, i32)],
) -> Option<(String, i32)> {
    let weight = |name: &str| reg.get(name).map(|d| d.weight.max(0)).unwrap_or(0);
    let total: i64 = list.iter().map(|(n, _)| weight(n) as i64).sum();
    if total <= 0 {
        return None;
    }
    let mut roll = rng.next_int_bound(total as i32);
    for entry in list {
        roll -= weight(&entry.0);
        if roll < 0 {
            return Some(entry.clone());
        }
    }
    None
}

/// `EnchantmentHelper.selectEnchantment`
/// (`EnchantmentHelper`):
/// no `enchantable` component → no picks and no draws; otherwise the two
/// `nextInt(enchantable/4+1)` cost wideners, the ±15% span, one weighted pick
/// from [`available_enchantment_results`], then further picks while
/// `nextInt(50) <= cost`, each round filtered by `Enchantment.areCompatible`
/// against the last pick and halving the cost.
pub fn select_enchantment(
    reg: &Enchantments,
    rng: &mut dyn Rand,
    enchantable: Option<i32>,
    item: mc_data::item::Item,
    is_book: bool,
    cost: i32,
    candidates: &[String],
) -> Vec<(String, i32)> {
    let Some(enchantability) = enchantable else { return Vec::new() };
    let mut cost = cost
        + 1
        + rng.next_int_bound(enchantability / 4 + 1)
        + rng.next_int_bound(enchantability / 4 + 1);
    let random_span = (rng.next_float() + rng.next_float() - 1.0) * 0.15;
    cost = ((cost as f32 + cost as f32 * random_span).round() as i32).clamp(1, i32::MAX);
    let mut available = available_enchantment_results(reg, cost, item, is_book, candidates);
    let mut results: Vec<(String, i32)> = Vec::new();
    if let Some(first) = weighted_enchantment_pick(reg, rng, &available) {
        results.push(first);
        while rng.next_int_bound(50) <= cost {
            // `filterCompatibleEnchantments(available, results.getLast())`
            // (`EnchantmentHelper`).
            let last = results.last().map(|(n, _)| n.clone()).unwrap_or_default();
            available.retain(|(name, _)| reg.compatible(&last, name));
            if available.is_empty() {
                break;
            }
            if let Some(pick) = weighted_enchantment_pick(reg, rng, &available) {
                results.push(pick);
            }
            cost /= 2;
        }
    }
    results
}

/// Parsed registry of every vanilla enchantment, keyed by name.
#[derive(Debug)]
pub struct Enchantments {
    defs: Vec<EnchantmentDef>,
    by_name: HashMap<String, usize, rustc_hash::FxBuildHasher>,
    /// Entry names in registry (wire) order: the synced set, then pack
    /// entries in the order they were merged. `minecraft:enchantment` ids in
    /// item components and the `RegistryData` packet both index this list, so
    /// the server and its clients must agree on it.
    ids: Vec<String>,
    /// Precomputed flag: true iff at least one registered enchantment declares
    /// a `minecraft:tick` effect component. Vanilla 26.4 has none, letting
    /// `enchant_effects::run_tick` skip per-tick equipment NBT serialization in O(1).
    has_tick_effects: bool,
}

static REGISTRY: LazyLock<Enchantments> = LazyLock::new(|| {
    let reg = synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:enchantment")
        .expect("minecraft:enchantment registry missing from synced::ALL");
    let mut defs = Vec::with_capacity(reg.entries.len());
    let mut by_name = HashMap::with_capacity_and_hasher(
        reg.entries.len(),
        rustc_hash::FxBuildHasher::default(),
    );
    for (i, name) in reg.entries.iter().enumerate() {
        let data = reg.data[i];
        let def = parse_def(name, data)
            .unwrap_or_else(|e| panic!("failed to parse enchantment {name}: {e}"));
        by_name.insert(def.name.clone(), defs.len());
        defs.push(def);
    }
    let ids = reg.entries.iter().map(|n| n.to_string()).collect();
    let has_tick_effects = defs.iter().any(|d| d.effects.get("minecraft:tick").is_some());
    Enchantments { defs, by_name, ids, has_tick_effects }
});

impl Enchantments {
    /// True iff any registered enchantment defines a `minecraft:tick` effect.
    #[inline]
    pub fn has_tick_effects(&self) -> bool {
        self.has_tick_effects
    }

    /// Build a registry from vanilla's synced entries plus `extra` pack
    /// definitions (later entries replace a vanilla id of the same name).
    /// `parse_def_tag` is the `Enchantment.CODEC` parse; a definition that
    /// fails is returned in the error list and left out (`ServerFunctionLibrary
    /// .reload`'s per-entry error, `RegistryDataLoader` logs and skips).
    pub fn build(extra: Vec<(String, Tag)>) -> (Self, Vec<String>) {
        let vanilla = &REGISTRY;
        let mut defs = vanilla.defs.clone();
        let mut by_name = vanilla.by_name.clone();
        let mut ids = vanilla.ids.clone();
        let mut failed = Vec::new();
        for (id, tag) in extra {
            match parse_def_tag(&id, &tag) {
                Ok(def) => match by_name.get(&id) {
                    Some(&i) => defs[i] = def,
                    None => {
                        by_name.insert(id.clone(), defs.len());
                        ids.push(id);
                        defs.push(def);
                    }
                },
                Err(e) => failed.push(format!("{id}: {e}")),
            }
        }
        let has_tick_effects = defs.iter().any(|d| d.effects.get("minecraft:tick").is_some());
        (Self { defs, by_name, ids, has_tick_effects }, failed)
    }
}

static HAS_ACTIVE_REGISTRY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static ACTIVE_REGISTRY: std::sync::RwLock<Option<&'static Enchantments>> =
    std::sync::RwLock::new(None);

/// Install (or clear) the active per-server `minecraft:enchantment` registry
/// (including pack-added enchantments) so loot, trades, providers, anvil/grindstone,
/// and command component parsing resolve pack enchantment ids consistently.
pub fn install_active_registry(reg: Option<std::sync::Arc<Enchantments>>) {
    let mut guard = ACTIVE_REGISTRY.write().unwrap_or_else(|e| e.into_inner());
    match reg {
        Some(arc) => {
            let leaked: &'static Enchantments = match std::sync::Arc::try_unwrap(arc) {
                Ok(owned) => Box::leak(Box::new(owned)),
                Err(shared) => {
                    let leaked_arc: &'static std::sync::Arc<Enchantments> =
                        Box::leak(Box::new(shared));
                    leaked_arc.as_ref()
                }
            };
            *guard = Some(leaked);
            HAS_ACTIVE_REGISTRY.store(true, std::sync::atomic::Ordering::Release);
        }
        None => {
            *guard = None;
            HAS_ACTIVE_REGISTRY.store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Static vanilla `minecraft:enchantment` registry parsed once (never mutated
/// by datapacks). Runtime consumers that need datapack enchantments use
/// [`active_registry`] (or `ServerCore::enchantments`).
#[inline]
pub fn registry() -> &'static Enchantments {
    &REGISTRY
}

/// Active `minecraft:enchantment` registry (datapack-overlaid when installed,
/// otherwise the static vanilla table).
#[inline]
pub fn active_registry() -> &'static Enchantments {
    if HAS_ACTIVE_REGISTRY.load(std::sync::atomic::Ordering::Relaxed)
        && let Some(reg) = *ACTIVE_REGISTRY.read().unwrap_or_else(|e| e.into_inner())
    {
        return reg;
    }
    &REGISTRY
}

impl Enchantments {
    /// `minecraft:enchantment` registry order (the item-component / wire id).
    pub fn ids(&self) -> &[String] {
        &self.ids
    }

    /// `Enchantment.STREAM_CODEC`'s id for `name`.
    pub fn id_of(&self, name: &str) -> Option<i32> {
        let full = if name.contains(':') { name.to_string() } else { format!("minecraft:{name}") };
        self.ids.iter().position(|n| *n == full).map(|i| i as i32)
    }

    /// Inverse of [`Self::id_of`].
    pub fn name_of(&self, id: i32) -> Option<&str> {
        if id < 0 {
            return None;
        }
        self.ids.get(id as usize).map(String::as_str)
    }

    pub fn get(&self, name: &str) -> Option<&EnchantmentDef> {
        let name = if name.contains(':') {
            Cow::Borrowed(name)
        } else {
            Cow::Owned(format!("minecraft:{name}"))
        };
        self.by_name.get(name.as_ref()).map(|&i| &self.defs[i])
    }

    pub fn iter(&self) -> impl Iterator<Item = &EnchantmentDef> {
        self.defs.iter()
    }

    /// `Enchantment.areCompatible` (`Enchantment`): not-equal +
    /// each other's exclusive_set must not contain the other.
    pub fn compatible(&self, a: &str, b: &str) -> bool {
        if a == b {
            return false;
        }
        let (Some(ae), Some(be)) = (self.get(a), self.get(b)) else {
            return true; // unknown → not in each other's sets
        };
        !in_exclusive_set(self, ae, b) && !in_exclusive_set(self, be, a)
    }

    /// Level of `ench` on `enchantments` component (the
    /// `minecraft:enchantments` component, a `{id: level}` map;
    /// `ItemEnchantments.CODEC` is a `Holder→int` map).
    pub fn level_on(&self, components: &Compound, ench: &str, slot: EquipmentSlot) -> i32 {
        let Some(map) = components.get_compound("minecraft:enchantments") else {
            return 0;
        };
        let Some(level) = map.get(ench).and_then(Tag::as_f64) else {
            return 0;
        };
        let Some(def) = self.get(ench) else { return 0 };
        if !def.matches_slot(slot) {
            return 0;
        }
        level as i32
    }
}

/// `EnchantmentHelper.isEnchantmentCompatible` (`EnchantmentHelper`):
/// the target is compatible when every existing enchantment is `Enchantment.areCompatible` with it
/// (`Enchantment`, `Enchantments::compatible`).
pub fn is_enchantment_compatible(reg: &Enchantments, existing: &[&str], target: &str) -> bool {
    existing.iter().all(|other| reg.compatible(other, target))
}

fn in_exclusive_set(reg: &Enchantments, def: &EnchantmentDef, other: &str) -> bool {
    for entry in &def.exclusive_set {
        if let Some(tag) = entry.strip_prefix('#') {
            // `#minecraft:exclusive_set/*` — resolved via the enchantment tag
            // table; element ids are synced-registry indices.
            if let Some(other_id) = synced::entry_id("minecraft:enchantment", strip_ns(other))
                .or_else(|| synced::entry_id("minecraft:enchantment", other))
            {
                let tag_name = tag.strip_prefix("minecraft:").unwrap_or(tag);
                if tags::contains("minecraft:enchantment", tag_name, other_id) {
                    return true;
                }
            }
        } else if strip_ns(entry) == strip_ns(other) {
            return true;
        }
    }
    let _ = reg;
    false
}

fn parse_def(name: &str, data: &'static str) -> Result<EnchantmentDef, String> {
    let tag = snbt::parse(data).map_err(|e| format!("snbt: {e:?}"))?;
    parse_def_tag(name, &tag)
}

/// `Enchantment.CODEC` over a parsed definition: vanilla registry data (SNBT
/// above) and datapack `data/<ns>/enchantment/*.json` alike.
pub fn parse_def_tag(name: &str, tag: &Tag) -> Result<EnchantmentDef, String> {
    let c = tag.as_compound().ok_or("root not compound")?;
    let slots = c
        .get_list("slots")
        .map(|l| {
            l.iter()
                .filter_map(|t| t.as_str().and_then(SlotGroup::from_name))
                .collect()
        })
        .unwrap_or_default();
    let excl = match c.get("exclusive_set") {
        Some(Tag::String(s)) => vec![s.clone()],
        Some(Tag::List(l)) => l.iter().filter_map(|t| t.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    };
    let cost = |key| {
        c.get_compound(key)
            .map(|cc| {
                (
                    cc.get("base").and_then(Tag::as_f64).unwrap_or(0.0) as i32,
                    cc.get("per_level_above_first")
                        .and_then(Tag::as_f64)
                        .unwrap_or(0.0) as i32,
                )
            })
            .unwrap_or((0, 0))
    };
    let (min_b, min_p) = cost("min_cost");
    let (max_b, max_p) = cost("max_cost");
    Ok(EnchantmentDef {
        name: name.to_string(),
        slots,
        max_level: c.get("max_level").and_then(Tag::as_f64).unwrap_or(1.0) as i32,
        weight: c.get("weight").and_then(Tag::as_f64).unwrap_or(1.0) as i32,
        anvil_cost: c.get("anvil_cost").and_then(Tag::as_f64).unwrap_or(0.0) as i32,
        exclusive_set: excl,
        supported_items: c.get_str("supported_items").map(String::from),
        primary_items: c.get_str("primary_items").map(String::from),
        min_cost_base: min_b,
        min_cost_per_level: min_p,
        max_cost_base: max_b,
        max_cost_per_level: max_p,
        effects: c.get_compound("effects").cloned().unwrap_or_default(),
    })
}

// ---------------------------------------------------------------------------
// Effect-component accessors
// ---------------------------------------------------------------------------

/// Iterate `(def, level, item)` for each enchantment on an item's
/// `minecraft:enchantments` component, restricted to `def.matchingSlot(slot)`
/// (`EnchantmentHelper.runIterationOnItem` lines 126-150,
/// `runIterationOnEquipment` line 152-156).
pub fn for_each_in_slot<F>(
    reg: &Enchantments,
    components: &Compound,
    slot: EquipmentSlot,
    mut f: F,
) where
    F: FnMut(&EnchantmentDef, i32, &Compound),
{
    let Some(enchantments) = components.get_compound("minecraft:enchantments") else {
        return;
    };
    for (key, value) in enchantments.iter() {
        let Some(level) = value.as_f64() else { continue };
        let Some(def) = reg.get(key) else { continue };
        if !def.matches_slot(slot) {
            continue;
        }
        f(def, level as i32, components);
    }
}

/// Iterate every enchantment on the item regardless of slot (vanilla
/// `runIterationOnItem` without slot — used for `modifyDamage`/`getEnchantments…`).
pub fn for_each<F>(reg: &Enchantments, components: &Compound, mut f: F)
where
    F: FnMut(&EnchantmentDef, i32, &Compound),
{
    let Some(enchantments) = components.get_compound("minecraft:enchantments") else {
        return;
    };
    for (key, value) in enchantments.iter() {
        let Some(level) = value.as_f64() else { continue };
        let Some(def) = reg.get(key) else { continue };
        f(def, level as i32, components);
    }
}

/// A `ConditionalEffect<T>` where `T` is an `EnchantmentValueEffect` — the
/// decode shape used by `damage`, `damage_protection`, `knockback`,
/// `armor_effectiveness`, `item_damage`, `projectile_piercing`,
/// `ammo_use`, `block_experience`, `mob_experience`, `equipment_drops`,
/// `projectile_count`, `projectile_spread`, `fishing_*`,
/// `trident_return_acceleration`, `repair_with_xp`, `smash_damage_per_fallen_block`.
#[derive(Clone, Debug)]
pub struct ConditionalValueEffect {
    pub effect: ValueEffect,
    /// Raw `requirements` NBT (a `LootItemCondition`); evaluated lazily.
    pub requirements: Option<Compound>,
}

impl ConditionalValueEffect {
    /// `ConditionalEffect.matches` — empty requirements = always.
    pub fn matches(&self, ctx: &EnchantContext, rand: &mut dyn Rand) -> bool {
        match &self.requirements {
            Some(c) => eval_condition(c, ctx, rand),
            None => true,
        }
    }
}

/// Decode a `List<ConditionalEffect<EnchantmentValueEffect>>` component.
pub fn parse_value_effect_list(tag: Option<&Tag>) -> Vec<ConditionalValueEffect> {
    let Some(Tag::List(list)) = tag else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.len());
    for entry in list.iter() {
        let Some(c) = entry.as_compound() else { continue };
        let Some(effect) = c.get("effect").and_then(parse_value_effect) else {
            continue;
        };
        out.push(ConditionalValueEffect {
            effect,
            requirements: c.get_compound("requirements").cloned(),
        });
    }
    out
}

/// Build a damage context (`Enchantment.damageContext` line 463-473) for a
/// given enchantment level: `this_entity` = victim, `damage` =
/// DamageSourcePredicate inputs.
pub fn damage_context<'a>(
    level: i32,
    victim: EntityQuery<'a>,
    damage: DamageQuery<'a>,
) -> EnchantContext<'a> {
    EnchantContext {
        level,
        damage: Some(damage),
        this_entity: Some(victim),
        tool: None,
        enchantment_active: None,
        // `ORIGIN` rides along so `weather_check` (channeling) and the
        // `entity_properties location` predicates see the world state.
        location: damage.location,
    }
}

/// Build the `itemContext` (`Enchantment`) used by
/// `item_damage`/`ammo_use`/`projectile_piercing`/`block_experience`/
/// `mob_experience`/`repair_with_xp`: `ENCHANTMENT_LEVEL` + `TOOL`.
pub fn item_context<'a>(level: i32, tool_item: Option<ToolQuery<'a>>) -> EnchantContext<'a> {
    EnchantContext {
        level,
        damage: None,
        this_entity: None,
        tool: tool_item,
        enchantment_active: None,
        location: None,
    }
}

/// Build the `entityContext` (`Enchantment`): `THIS_ENTITY` +
/// `ENCHANTMENT_LEVEL` + `ORIGIN`.
pub fn entity_context<'a>(level: i32, entity: EntityQuery<'a>) -> EnchantContext<'a> {
    EnchantContext {
        level,
        damage: None,
        this_entity: Some(entity),
        tool: None,
        enchantment_active: None,
        location: None,
    }
}

/// `EnchantmentHelper.getEnchantmentsForCrafting` — the
/// `minecraft:enchantments` map (`{id: level}`), or empty.
pub fn item_enchantments<'a>(components: &'a Compound) -> Option<&'a Compound> {
    components.get_compound("minecraft:enchantments")
}

/// `ItemEnchantments` on a book (`STORED_ENCHANTMENTS` instead).
/// `EnchantmentHelper.getComponentType` (line 81-83).
pub fn enchantments_component<'a>(components: &'a Compound, is_enchanted_book: bool) -> Option<&'a Compound> {
    if is_enchanted_book {
        components.get_compound("minecraft:stored_enchantments")
    } else {
        components.get_compound("minecraft:enchantments")
    }
}

/// `processDurabilityChange` (`EnchantmentHelper`) — the
/// `item_damage` effects; `n` starts at `amount` and each effect `process`es it.
/// `amount` is the raw durability damage requested (e.g. 1 per attack).
/// Returns the post-effect value (>=0).
pub fn process_durability_change(
    reg: &Enchantments,
    components: &Compound,
    amount: i32,
    tool_item_id: Option<u32>,
    tool_item_name: Option<&str>,
    rand: &mut dyn Rand,
) -> i32 {
    let mut value = amount as f32;
    for_each(reg, components, |def, level, item| {
        let effects = parse_value_effect_list(def.effects.get("minecraft:item_damage"));
        if effects.is_empty() {
            return;
        }
        let ctx = item_context(
            level,
            Some(ToolQuery {
                item_id: tool_item_id,
                item_name: tool_item_name,
            }),
        );
        for eff in &effects {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
        let _ = item;
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.getDamageProtection` (`EnchantmentHelper`): sums the
/// `damage_protection` effects across `runIterationOnEquipment` (`EnchantmentHelper`, `for_each_in_slot`).
/// `Enchantment.modifyDamageProtection` (`Enchantment`) filters each effect on
/// `damageContext` and processes the running value with `victim.getRandom()`; `rand` carries that stream (the caller's
/// victim roll source), and the requirement checks draw from it too, in the same order.
/// `pieces` = `(slot, components)` of every worn piece with an enchantments map — pass all `EquipmentSlot.VALUES` pieces the entity has.
pub fn get_damage_protection(
    reg: &Enchantments,
    pieces: &[(EquipmentSlot, &Compound)],
    victim: EntityQuery,
    damage: DamageQuery,
    rand: &mut dyn Rand,
) -> f32 {
    let mut total = 0.0f32;
    for (slot, components) in pieces {
        for_each_in_slot(reg, components, *slot, |def, level, _| {
            let ctx = damage_context(level, victim, damage);
            for eff in parse_value_effect_list(def.effects.get("minecraft:damage_protection")) {
                if eff.matches(&ctx, rand) {
                    total = eff.effect.process(level, rand, total);
                }
            }
        });
    }
    total
}

/// `EnchantmentHelper.modifyDamage` (`EnchantmentHelper`): the `damage`
/// value effects over every enchantment on the weapon (`runIterationOnItem` without a slot, `EnchantmentHelper`).
/// `Enchantment.modifyDamage` (`Enchantment`) →
/// `modifyDamageFilteredValue` (`Enchantment`): filtered on `damageContext`,
/// processed with `victim.getRandom()`, so `rand` is the victim's stream as in `get_damage_protection`.
pub fn modify_damage(
    reg: &Enchantments,
    weapon_components: &Compound,
    victim: EntityQuery,
    damage: DamageQuery,
    base_damage: f32,
    rand: &mut dyn Rand,
) -> f32 {
    let mut value = base_damage;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = damage_context(level, victim, damage);
        for eff in parse_value_effect_list(def.effects.get("minecraft:damage")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value
}

/// `EnchantmentHelper.modifyFallBasedDamage` (`EnchantmentHelper`)
/// — `smash_damage_per_fallen_block` effects on the weapon (mace).
pub fn modify_fall_based_damage(
    reg: &Enchantments,
    weapon_components: &Compound,
    victim: EntityQuery,
    damage: DamageQuery,
    input: f32,
) -> f32 {
    let mut value = input;
    let mut rand = NoRand;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = damage_context(level, victim, damage);
        for eff in
            parse_value_effect_list(def.effects.get("minecraft:smash_damage_per_fallen_block"))
        {
            if eff.matches(&ctx, &mut rand) {
                value = eff.effect.process(level, &mut rand, value);
            }
        }
    });
    value
}

/// `EnchantmentHelper.modifyArmorEffectiveness` (`EnchantmentHelper`)
/// — `armor_effectiveness` effects (breach). Input is the armor fraction
/// computed by `CombatRules.getDamageAfterAbsorb` (0..=0.8), output is
/// post-effect.
pub fn modify_armor_effectiveness(
    reg: &Enchantments,
    weapon_components: &Compound,
    victim: EntityQuery,
    damage: DamageQuery,
    armor_fraction: f32,
) -> f32 {
    let mut value = armor_fraction;
    let mut rand = NoRand;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = damage_context(level, victim, damage);
        for eff in parse_value_effect_list(def.effects.get("minecraft:armor_effectiveness")) {
            if eff.matches(&ctx, &mut rand) {
                value = eff.effect.process(level, &mut rand, value);
            }
        }
    });
    value
}

/// `EnchantmentHelper.modifyKnockback` (`EnchantmentHelper`).
pub fn modify_knockback(
    reg: &Enchantments,
    weapon_components: &Compound,
    victim: EntityQuery,
    damage: DamageQuery,
    knockback: f32,
) -> f32 {
    let mut value = knockback;
    let mut rand = NoRand;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = damage_context(level, victim, damage);
        for eff in parse_value_effect_list(def.effects.get("minecraft:knockback")) {
            if eff.matches(&ctx, &mut rand) {
                value = eff.effect.process(level, &mut rand, value);
            }
        }
    });
    value
}

/// `EnchantmentHelper.processAmmoUse` (`EnchantmentHelper`) —
/// `ammo_use` effects (infinity).
pub fn process_ammo_use(
    reg: &Enchantments,
    weapon_components: &Compound,
    ammo: Option<ToolQuery>,
    amount: i32,
    rand: &mut dyn Rand,
) -> i32 {
    let mut value = amount as f32;
    for_each(reg, weapon_components, |def, level, _| {
        // `Enchantment.modifyAmmoCount` → `modifyItemFilteredCount(AMMO_USE,
        // …, itemStack, …)` builds `itemContext(…, itemStack)` from the **ammo**
        // stack (`Enchantment`), so infinity's
        // `match_tool {items: "minecraft:arrow"}` requirement tests the arrow.
        // Passing `None` here made the requirement unreachable and infinity a
        // no-op (the shot always spent an arrow).
        let ctx = item_context(level, ammo);
        for eff in parse_value_effect_list(def.effects.get("minecraft:ammo_use")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.processProjectileCount` (`EnchantmentHelper`)
/// — `projectile_count` (multishot).
pub fn process_projectile_count(
    reg: &Enchantments,
    weapon_components: &Compound,
    shooter: EntityQuery,
    count: i32,
    rand: &mut dyn Rand,
) -> i32 {
    let mut value = count as f32;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = entity_context(level, shooter);
        for eff in parse_value_effect_list(def.effects.get("minecraft:projectile_count")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.processProjectileSpread` (`EnchantmentHelper`)
/// — `projectile_spread` (multishot 10°).
pub fn process_projectile_spread(
    reg: &Enchantments,
    weapon_components: &Compound,
    shooter: EntityQuery,
    angle_degrees: f32,
    rand: &mut dyn Rand,
) -> f32 {
    let mut value = angle_degrees;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = entity_context(level, shooter);
        for eff in parse_value_effect_list(def.effects.get("minecraft:projectile_spread")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0)
}

/// `EnchantmentHelper.getPiercingCount` (`EnchantmentHelper`)
/// — `projectile_piercing` (piercing on crossbow bolts).
pub fn get_piercing_count(
    reg: &Enchantments,
    weapon_components: &Compound,
    ammo_item: Option<ToolQuery>,
    rand: &mut dyn Rand,
) -> i32 {
    let mut value = 0.0f32;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = item_context(level, ammo_item);
        for eff in parse_value_effect_list(def.effects.get("minecraft:projectile_piercing")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.onProjectileSpawned` (`EnchantmentHelper`)
/// → `Enchantment.onProjectileSpawned` (`Enchantment`).
///
/// Every `minecraft:projectile_spawned` conditional effect on the firing
/// weapon, evaluated against the PROJECTILE (`entityContext(…, projectile,
/// projectile.position())` — the entity predicate is the arrow, not the
/// shooter) and returned for the caller to apply to the projectile. Flame's
/// `ignite` of `duration 100` is the only vanilla entry
/// (`flame.json`), but the component is data-driven, so the whole list is
/// decoded.
pub fn projectile_spawned_effects(
    reg: &Enchantments,
    weapon_components: &Compound,
    projectile: EntityQuery,
    rand: &mut dyn Rand,
) -> Vec<AppliedEffect> {
    let mut out = Vec::new();
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = entity_context(level, projectile);
        let Some(list) = def
            .effects
            .get("minecraft:projectile_spawned")
            .and_then(Tag::as_list)
        else {
            return;
        };
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            let ok = match c.get_compound("requirements") {
                Some(r) => eval_condition(r, &ctx, rand),
                None => true,
            };
            if !ok {
                continue;
            }
            if let Some(eff) = c.get("effect") {
                out.extend(parse_entity_effect(eff, level, rand));
            }
        }
    });
    out
}

/// `EnchantmentHelper.modifyCrossbowChargingTime` (`EnchantmentHelper`)
/// — `crossbow_charge_time` (quick charge, single value effect, not a list).
pub fn modify_crossbow_charge_time(reg: &Enchantments, weapon_components: &Compound, time: f32, rand: &mut dyn Rand) -> f32 {
    let mut value = time;
    for_each(reg, weapon_components, |def, level, _| {
        let Some(effect) = def
            .effects
            .get("minecraft:crossbow_charge_time")
            .and_then(parse_value_effect)
        else {
            return;
        };
        value = effect.process(level, rand, value);
    });
    value.max(0.0)
}

/// `EnchantmentHelper.getTridentReturnToOwnerAcceleration` (`EnchantmentHelper`):
/// `trident_return_acceleration` (loyalty) effects over the trident's entity context, clamped to
/// `max(0, intValue)` (`Enchantment.modifyTridentReturnToOwnerAcceleration`,
/// `Enchantment`, through `modifyEntityFilteredValue`,
/// `Enchantment`).
pub fn get_trident_return_acceleration(
    reg: &Enchantments,
    weapon_components: &Compound,
    trident_entity: EntityQuery,
    rand: &mut dyn Rand,
) -> i32 {
    let mut value = 0.0f32;
    for_each(reg, weapon_components, |def, level, _| {
        let ctx = entity_context(level, trident_entity);
        for eff in parse_value_effect_list(def.effects.get("minecraft:trident_return_acceleration")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.getTridentSpinAttackStrength` (line 429-433) —
/// `trident_spin_attack_strength` (riptide): a single unfiltered
/// EnchantmentValueEffect.
pub fn get_trident_spin_attack_strength(reg: &Enchantments, weapon_components: &Compound, rand: &mut dyn Rand) -> f32 {
    let mut value = 0.0f32;
    for_each(reg, weapon_components, |def, level, _| {
        let Some(effect) = def
            .effects
            .get("minecraft:trident_spin_attack_strength")
            .and_then(parse_value_effect)
        else {
            return;
        };
        value = effect.process(level, rand, value);
    });
    value
}

/// `EnchantmentHelper.pickHighestLevel(stack, TRIDENT_SOUND)`
/// (`EnchantmentHelper` +): the highest-level
/// enchantment carrying a `minecraft:trident_sound` list wins and the entry
/// is `list[min(level, list.size()) - 1]` — riptide 1..3 → `riptide_1..3`.
/// `None` = no `trident_sound` on the stack (the caller falls back to
/// `SOUNDEvents.TRIDENT_THROW`, `TridentItem`).
pub fn pick_trident_sound(reg: &Enchantments, weapon_components: &Compound) -> Option<String> {
    let mut best: Option<(i32, String)> = None;
    for_each(reg, weapon_components, |def, level, _| {
        if best.as_ref().is_some_and(|(l, _)| *l >= level) {
            return;
        }
        let Some(sounds) = def.effects.get("minecraft:trident_sound").and_then(|t| t.as_list())
        else {
            return;
        };
        if sounds.is_empty() {
            return;
        }
        let idx = (level.min(sounds.len() as i32) - 1).max(0) as usize;
        if let Some(s) = sounds.iter().nth(idx).and_then(|t| t.as_str()) {
            best = Some((level, s.to_owned()));
        }
    });
    best.map(|(_, s)| s)
}

/// `EnchantmentHelper.getFishingLuckBonus` (`EnchantmentHelper`):
/// `fishing_luck_bonus` effects over the fisher's entity context, clamped to `max(0, intValue)`
/// (`Enchantment.modifyFishingLuckBonus`, `Enchantment`,
/// through `modifyEntityFilteredValue`, `Enchantment`).
pub fn get_fishing_luck_bonus(reg: &Enchantments, rod_components: &Compound, fisher: EntityQuery, rand: &mut dyn Rand) -> i32 {
    let mut value = 0.0f32;
    for_each(reg, rod_components, |def, level, _| {
        let ctx = entity_context(level, fisher);
        for eff in parse_value_effect_list(def.effects.get("minecraft:fishing_luck_bonus")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.getFishingTimeReduction` (`EnchantmentHelper`):
/// `fishing_time_reduction` effects over the fisher's entity context, clamped to `max(0.0F, …)`
/// (`Enchantment.modifyFishingTimeReduction`, `Enchantment`,
/// through `modifyEntityFilteredValue`, `Enchantment`).
pub fn get_fishing_time_reduction(reg: &Enchantments, rod_components: &Compound, fisher: EntityQuery, rand: &mut dyn Rand) -> f32 {
    let mut value = 0.0f32;
    for_each(reg, rod_components, |def, level, _| {
        let ctx = entity_context(level, fisher);
        for eff in parse_value_effect_list(def.effects.get("minecraft:fishing_time_reduction")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0)
}

/// `EnchantmentHelper.processBlockExperience` (line 102-106).
pub fn process_block_experience(reg: &Enchantments, components: &Compound, amount: i32, rand: &mut dyn Rand) -> i32 {
    let mut value = amount as f32;
    for_each(reg, components, |def, level, _| {
        let ctx = item_context(level, None);
        for eff in parse_value_effect_list(def.effects.get("minecraft:block_experience")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// `EnchantmentHelper.processMobExperience` (line 108-118).
pub fn process_mob_experience(
    reg: &Enchantments,
    killer_equipment: &[(EquipmentSlot, &Compound)],
    killed: EntityQuery,
    amount: i32,
    rand: &mut dyn Rand,
) -> i32 {
    let mut value = amount as f32;
    for (slot, components) in killer_equipment {
        for_each_in_slot(reg, components, *slot, |def, level, _| {
            let ctx = entity_context(level, killed);
            for eff in parse_value_effect_list(def.effects.get("minecraft:mob_experience")) {
                if eff.matches(&ctx, rand) {
                    value = eff.effect.process(level, rand, value);
                }
            }
        });
    }
    value.max(0.0) as i32
}

/// `EnchantmentHelper.getRandomItemWith`'s filter
/// (`EnchantmentHelper`): a stack qualifies for Mending only when an
/// applied enchantment actually carries a `repair_with_xp` component.
pub fn has_effect_component(reg: &Enchantments, components: &Compound, name: &str) -> bool {
    let Some(enchantments) = components.get_compound("minecraft:enchantments") else {
        return false;
    };
    enchantments.iter().any(|(key, _)| {
        reg.get(key)
            .and_then(|def| def.effects.get(name))
            .and_then(Tag::as_list)
            .is_some_and(|l| !l.iter().next().is_none())
    })
}

/// `EnchantmentHelper.modifyDurabilityToRepairFromXp` (`EnchantmentHelper`):
/// `repair_with_xp` (mending) effects over the item's context, the `modifyItemFilteredCount` path of
/// `Enchantment.modifyDurabilityToRepairFromXp` (`Enchantment`,
/// `Enchantment`). The item context's `TOOL` is not
/// passed (no item id here); mending is the only `repair_with_xp` enchantment in the 26.3 data and it has
/// no requirements.
pub fn modify_durability_repair_from_xp(reg: &Enchantments, components: &Compound, durability: i32, rand: &mut dyn Rand) -> i32 {
    let mut value = durability as f32;
    for_each(reg, components, |def, level, _| {
        let ctx = item_context(level, None);
        for eff in parse_value_effect_list(def.effects.get("minecraft:repair_with_xp")) {
            if eff.matches(&ctx, rand) {
                value = eff.effect.process(level, rand, value);
            }
        }
    });
    value.max(0.0) as i32
}

/// A stack `ExperienceOrb.repairPlayerItems` may pick: its enchantment components, its damage and its max damage
/// (`isDamageableItem` is `max_damage > 0`).
pub struct MendItem {
    pub components: Compound,
    pub damage: i32,
    pub max_damage: i32,
}

/// `ExperienceOrb.repairPlayerItems` (`ExperienceOrb`): the XP left after mending. A step picks one
/// stack among the damaged ones with a `repair_with_xp` enchantment (`EnchantmentHelper.getRandomItemWith`,
/// `EnchantmentHelper`, then `Util.getRandomSafe`, `Util`: `list.get(random.nextInt(size))`),
/// repairs it by `min(modifyDurabilityToRepairFromXp(amount), damage)`, and continues with the XP the repair did not
/// use, `amount - repair * amount / toRepair` (int math), while that is positive. `items` are the equipment in
/// `EquipmentSlot.VALUES` order; their damage is updated in place.
pub fn repair_player_items(reg: &Enchantments, items: &mut [MendItem], amount: i32, rand: &mut dyn Rand) -> i32 {
    let mut amount = amount;
    loop {
        let candidates: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.max_damage > 0 && it.damage > 0 && has_effect_component(reg, &it.components, "minecraft:repair_with_xp"))
            .map(|(i, _)| i)
            .collect();
        if candidates.is_empty() {
            return amount;
        }
        let pick = candidates[rand.next_int_bound(candidates.len() as i32) as usize];
        let item = &mut items[pick];
        let to_repair = modify_durability_repair_from_xp(reg, &item.components, amount, rand);
        let repair = to_repair.min(item.damage);
        item.damage -= repair;
        if repair > 0 {
            let remaining = amount - repair.wrapping_mul(amount) / to_repair;
            if remaining > 0 {
                amount = remaining;
                continue;
            }
        }
        return 0;
    }
}

/// `EnchantmentHelper.processEquipmentDropChance` (line 344-385) —
/// `equipment_drops` (looting). Full `TargetedConditionalEffect` semantics:
/// the victim's equipment applies when `enchanted: victim`, the attacker's
/// when `enchanted: attacker`; in both cases `affected` must be `victim`
/// (`equipmentDropsCodec` forces `affected: VICTIM`, `Enchantment`).
pub fn process_equipment_drop_chance(
    reg: &Enchantments,
    victim_equipment: &[(EquipmentSlot, &Compound)],
    attacker_equipment: Option<&[(EquipmentSlot, &Compound)]>,
    victim: EntityQuery,
    damage: DamageQuery,
    base_chance: f32,
    rand: &mut dyn Rand,
) -> f32 {
    let mut chance = base_chance;
    let apply = |want_enchanted: EnchantTarget,
                 def: &EnchantmentDef,
                 level: i32,
                 ctx: &EnchantContext,
                 rand: &mut dyn Rand,
                 chance: &mut f32| {
        let Some(list) = def
            .effects
            .get("minecraft:equipment_drops")
            .and_then(Tag::as_list)
        else {
            return;
        };
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            if c
                .get_str("enchanted")
                .and_then(EnchantTarget::from_name)
                .unwrap_or(EnchantTarget::Victim)
                != want_enchanted
            {
                continue;
            }
            if c.get_str("affected").is_some_and(|s| {
                EnchantTarget::from_name(s).is_some_and(|t| t != EnchantTarget::Victim)
            }) {
                continue;
            }
            let ok = match c.get_compound("requirements") {
                Some(r) => eval_condition(r, ctx, rand),
                None => true,
            };
            if !ok {
                continue;
            }
            if let Some(eff) = c.get("effect").and_then(parse_value_effect) {
                *chance = eff.process(level, rand, *chance);
            }
        }
    };
    // Victim's own equipment (enchanted=VICTIM, affected=VICTIM).
    for (slot, components) in victim_equipment {
        for_each_in_slot(reg, components, *slot, |def, level, _| {
            let ctx = damage_context(level, victim, damage);
            apply(EnchantTarget::Victim, def, level, &ctx, rand, &mut chance);
        });
    }
    if let Some(attacker) = attacker_equipment {
        for (slot, components) in attacker {
            for_each_in_slot(reg, components, *slot, |def, level, _| {
                let ctx = damage_context(level, victim, damage);
                apply(EnchantTarget::Attacker, def, level, &ctx, rand, &mut chance);
            });
        }
    }
    chance
}

/// `EnchantmentHelper.isImmuneToDamage` (`EnchantmentHelper`) — `damage_immunity`.
/// `Enchantment.isImmuneToDamage` (`Enchantment`): any
/// `damage_immunity` effect whose requirements match the damage context makes the victim immune.
pub fn is_immune_to_damage(
    reg: &Enchantments,
    equipment: &[(EquipmentSlot, &Compound)],
    victim: EntityQuery,
    damage: DamageQuery,
    rand: &mut dyn Rand,
) -> bool {
    let mut immune = false;
    for (slot, components) in equipment {
        for_each_in_slot(reg, components, *slot, |def, level, _| {
            if immune {
                return;
            }
            let ctx = damage_context(level, victim, damage);
            if let Some(list) = def.effects.get("minecraft:damage_immunity").and_then(Tag::as_list) {
                for entry in list.iter() {
                    let Some(c) = entry.as_compound() else { continue };
                    let ok = match c.get_compound("requirements") {
                        Some(r) => eval_condition(r, &ctx, rand),
                        None => true,
                    };
                    if ok {
                        immune = true;
                        return;
                    }
                }
            }
        });
    }
    immune
}

/// One evaluated `EnchantmentEntityEffect` (`world/item/enchantment/effects/*`).
/// Level-based values are already calculated for the enchantment level and
/// any `FloatProvider`/random pick has been sampled from `Rand`.
///
/// The caller applies the effect to a target entity at a position; the
/// `AppliedEffect` itself carries no entity ids.
#[derive(Clone, Debug)]
pub enum AppliedEffect {
    /// `ApplyMobEffect.apply` (`effects/ApplyMobEffect`).
    ApplyMobEffect {
        effect: String,
        duration_ticks: i32,
        amplifier: i32,
    },
    /// `ApplyExhaustion.apply` (`effects/ApplyExhaustion`).
    ApplyExhaustion { amount: f32 },
    /// `ApplyEntityImpulse.apply` (`effects/ApplyEntityImpulse`).
    ApplyImpulse {
        direction: (f64, f64, f64),
        coordinate_scale: (f64, f64, f64),
        magnitude: f32,
    },
    /// `ChangeItemDamage.apply` (`effects/ChangeItemDamage`).
    ChangeItemDamage { amount: f32 },
    /// `DamageEntity.apply` (`effects/DamageEntity`).
    DamageEntity {
        min_damage: f32,
        max_damage: f32,
        damage_type: String,
    },
    /// `ExplodeEffect.apply` (`effects/ExplodeEffect`).
    Explode(ExplodeEffectOutcome),
    /// `Ignite.apply` (`effects/Ignite`).
    Ignite { duration_seconds: f32 },
    /// `PlaySoundEffect.apply` (`effects/PlaySoundEffect`).
    PlaySound {
        sound: String,
        volume: f32,
        pitch: f32,
    },
    /// `ReplaceBlock.apply` (`effects/ReplaceBlock`).
    ReplaceBlock {
        offset: (i32, i32, i32),
        predicate: Option<BlockPredicate>,
        block_state: BlockStateSpec,
        trigger_game_event: Option<String>,
    },
    /// `SetBlockProperties.apply` (`effects/SetBlockProperties`).
    SetBlockProperties {
        properties: Vec<(String, String)>,
        offset: (i32, i32, i32),
        trigger_game_event: Option<String>,
    },
    /// `SpawnParticlesEffect.apply` (`effects/SpawnParticlesEffect`).
    SpawnParticles(SpawnParticlesOutcome),
    /// `SummonEntityEffect.apply` (`effects/SummonEntityEffect`).
    SummonEntity {
        entity_types: Vec<String>,
        join_team: bool,
    },
    /// `RunFunction.apply` (`effects/RunFunction`): the function id
    /// (`ResourceLocation`), resolved against the function library when applied.
    RunFunction {
        function: String,
    },
}

/// `ExplodeEffect` fields evaluated for the enchantment level.
#[derive(Clone, Debug)]
pub struct ExplodeEffectOutcome {
    pub attribute_to_user: bool,
    pub damage_type: Option<String>,
    pub knockback_multiplier: Option<f32>,
    /// `immune_blocks` — a `#tag` or a block name.
    pub immune_blocks: Option<String>,
    pub offset: (f64, f64, f64),
    pub radius: f32,
    pub create_fire: bool,
    /// `Level.ExplosionInteraction` name (`none`/`block`/`mob`/`tnt`/`trigger`).
    pub block_interaction: &'static str,
    pub small_particle: String,
    pub large_particle: String,
    pub sound: String,
}

/// A block state with its properties — `BlockStateProvider.simple`.
#[derive(Clone, Debug, Default)]
pub struct BlockStateSpec {
    pub name: String,
    pub properties: Vec<(String, String)>,
}

/// `BlockPredicate` subset used by enchantment data: matching blocks/tags/
/// fluids, `unobstructed`, and the boolean combinators.
#[derive(Clone, Debug)]
pub enum BlockPredicate {
    MatchingBlocks { offset: (i32, i32, i32), blocks: Vec<String> },
    MatchingBlockTag { offset: (i32, i32, i32), tag: String },
    MatchingFluids { offset: (i32, i32, i32), fluids: Vec<String> },
    Unobstructed { offset: (i32, i32, i32) },
    AllOf(Vec<BlockPredicate>),
    AnyOf(Vec<BlockPredicate>),
    Not(Box<BlockPredicate>),
}

/// `SpawnParticlesEffect.PositionSource`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PositionSource {
    /// `in_bounding_box` (true) or `entity_position` (false).
    pub in_bounding_box: bool,
    pub offset: f32,
    pub scale: f32,
}

/// `SpawnParticlesEffect.VelocitySource` with the `base` provider sampled.
#[derive(Clone, Copy, Debug, Default)]
pub struct VelocitySource {
    pub movement_scale: f32,
    pub base: f32,
}

/// `SpawnParticlesEffect` evaluated fields.
#[derive(Clone, Debug)]
pub struct SpawnParticlesOutcome {
    pub particle: String,
    pub horizontal_position: PositionSource,
    pub vertical_position: PositionSource,
    pub horizontal_velocity: VelocitySource,
    pub vertical_velocity: VelocitySource,
    pub speed: f32,
}

/// One `TargetedConditionalEffect<EnchantmentEntityEffect>` hit: the effect
/// plus the entity it applies to.
#[derive(Clone, Debug)]
pub struct PostAttackOutcome {
    pub target: EnchantTarget,
    pub effect: AppliedEffect,
}

/// Decode a `Vec3` from `[x, y, z]` (or the `{x,y,z}` compound form).
fn parse_vec3(tag: &Tag) -> Option<(f64, f64, f64)> {
    match tag {
        Tag::List(l) if l.len() == 3 => Some((
            l[0].as_f64()?,
            l[1].as_f64()?,
            l[2].as_f64()?,
        )),
        // `[I; x, y, z]` — the synced vanilla `Vec3i` encoding (`IntArray`).
        Tag::IntArray(a) if a.len() == 3 => Some((f64::from(a[0]), f64::from(a[1]), f64::from(a[2]))),
        Tag::Compound(c) => Some((
            c.get("x").and_then(Tag::as_f64)?,
            c.get("y").and_then(Tag::as_f64)?,
            c.get("z").and_then(Tag::as_f64)?,
        )),
        _ => None,
    }
}

/// Decode a `Vec3i` from `[x, y, z]` (or `{x,y,z}`).
fn parse_vec3i(tag: &Tag) -> Option<(i32, i32, i32)> {
    parse_vec3(tag).map(|(x, y, z)| (x as i32, y as i32, z as i32))
}

/// `FloatProvider` sampling (`FloatProviders`): bare float, `constant`,
/// `uniform`, `clamped_normal`. Unmodelled providers fall back to 0.
fn sample_float_provider(tag: Option<&Tag>, rand: &mut dyn Rand) -> f32 {
    let Some(tag) = tag else { return 0.0 };
    if let Some(v) = tag.as_f64() {
        return v as f32;
    }
    let Some(c) = tag.as_compound() else { return 0.0 };
    let ty = c.get_str("type").unwrap_or("constant");
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    match ty {
        "constant" => c.get("value").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
        "uniform" => {
            let min = c.get("min_inclusive").and_then(Tag::as_f64).unwrap_or(0.0) as f32;
            let max = c.get("max_exclusive").and_then(Tag::as_f64).unwrap_or(1.0) as f32;
            min + rand.next_float() * (max - min)
        }
        "clamped_normal" => {
            let mean = c.get("mean").and_then(Tag::as_f64).unwrap_or(0.0) as f32;
            let dev = c.get("deviation").and_then(Tag::as_f64).unwrap_or(0.0) as f32;
            let min = c.get("min").and_then(Tag::as_f64).unwrap_or(f64::NEG_INFINITY) as f32;
            let max = c.get("max").and_then(Tag::as_f64).unwrap_or(f64::INFINITY) as f32;
            clamp(mean + rand.next_gaussian() as f32 * dev, min, max)
        }
        _ => 0.0,
    }
}

/// `Mth.randomBetween(random, min, max)` (`Mth` roster; the
/// float variant is `min + random.nextFloat() * (max - min)`).
fn random_between(rand: &mut dyn Rand, min: f32, max: f32) -> f32 {
    min + rand.next_float() * (max - min)
}

/// Decode a `HolderSet<X>` (single name, list of names, or `#tag`).
fn parse_holder_set(tag: &Tag) -> Option<Vec<String>> {
    match tag {
        Tag::String(s) => Some(vec![s.clone()]),
        Tag::List(l) => Some(l.iter().filter_map(|t| t.as_str().map(String::from)).collect()),
        Tag::Compound(c) => {
            // `{id: ...}` holder form.
            c.get_str("id").map(|s| vec![s.to_string()])
        }
        _ => None,
    }
}

/// Resolve a `HolderSet<MobEffect>` to concrete registry names (expanding a
/// `#tag` through the synced tag table).
fn resolve_mob_effects(set: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for name in set {
        if let Some(tag_name) = name.strip_prefix('#') {
            if let Some(ids) = tags::sorted("minecraft:mob_effect", tag_name) {
                for &id in ids {
                    if let Some(n) = mc_data::registry::entry_name("minecraft:mob_effect", id as i32) {
                        out.push(n.to_string());
                    }
                }
            }
        } else {
            out.push(name.clone());
        }
    }
    out
}

/// `BlockStateProvider` (`BlockStateProvider.DIRECT_CODEC`,
/// `.vanilla-26.3/src/BlockStateProvider`):
/// the provider is a `Codec.xor(BlockState.FULL_CODEC, TYPED_CODEC)`, so 26.3's
/// data writes a bare block state — `{id:"minecraft:frosted_ice",
/// properties:{age:"0"}}` — instead of 26.2's
/// `{type:"minecraft:simple_state_provider",state:{Name:…,Properties:…}}`.
/// 26.3 also renamed the state's keys `Name`/`Properties` to `id`/`properties`
/// (`StateHolder.codec`, `StateHolder`). Both shapes are accepted;
/// weighted/rotated providers are not used by the enchantment data.
fn parse_block_state_provider(tag: &Tag) -> Option<BlockStateSpec> {
    let c = tag.as_compound()?;
    let ty = c.get_str("type").unwrap_or("minecraft:simple_state_provider");
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    if ty != "simple_state_provider" {
        return None;
    }
    // 26.3 direct form: the state fields sit on the provider itself.
    let state = match c.get_compound("state") {
        Some(s) => s,
        None => c,
    };
    let name = state
        .get_str("id")
        .or_else(|| state.get_str("Name"))?
        .to_string();
    let mut properties = Vec::new();
    let props = state
        .get_compound("properties")
        .or_else(|| state.get_compound("Properties"));
    if let Some(props) = props {
        for (k, v) in props.iter() {
            if let Some(value) = v.as_str() {
                properties.push((k.to_string(), value.to_string()));
            }
        }
    }
    Some(BlockStateSpec { name, properties })
}

/// `BlockPredicate` decode for the enchantment `replace_block`/`replace_disk`
/// predicates.
fn parse_block_predicate(tag: &Tag) -> Option<BlockPredicate> {
    let c = tag.as_compound()?;
    let ty = c.get_str("type")?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    let offset = c
        .get("offset")
        .and_then(parse_vec3i)
        .unwrap_or((0, 0, 0));
    Some(match ty {
        "matching_blocks" => BlockPredicate::MatchingBlocks {
            offset,
            blocks: c.get("blocks").and_then(parse_holder_set)?,
        },
        "matching_block_tag" => BlockPredicate::MatchingBlockTag {
            offset,
            tag: c.get_str("tag")?.to_string(),
        },
        "matching_fluids" => BlockPredicate::MatchingFluids {
            offset,
            fluids: c.get("fluids").and_then(parse_holder_set)?,
        },
        "unobstructed" => BlockPredicate::Unobstructed { offset },
        "all_of" => BlockPredicate::AllOf(
            c.get_list("predicates")?
                .iter()
                .filter_map(parse_block_predicate)
                .collect(),
        ),
        "any_of" => BlockPredicate::AnyOf(
            c.get_list("predicates")?
                .iter()
                .filter_map(parse_block_predicate)
                .collect(),
        ),
        "not" => BlockPredicate::Not(Box::new(parse_block_predicate(c.get("term")?)?)),
        // `true`/`false` constant predicates exist in the codec; anything
        // else fails closed.
        _ => return None,
    })
}

fn parse_position_source(tag: Option<&Tag>) -> PositionSource {
    let Some(c) = tag.and_then(Tag::as_compound) else { return PositionSource::default() };
    let in_bounding_box = c.get_str("type").is_some_and(|t| {
        t.strip_prefix("minecraft:").unwrap_or(t) == "in_bounding_box"
    });
    PositionSource {
        in_bounding_box,
        offset: c.get("offset").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
        scale: c.get("scale").and_then(Tag::as_f64).unwrap_or(1.0) as f32,
    }
}

fn parse_velocity_source(tag: Option<&Tag>, rand: &mut dyn Rand) -> VelocitySource {
    let Some(c) = tag.and_then(Tag::as_compound) else { return VelocitySource::default() };
    VelocitySource {
        movement_scale: c.get("movement_scale").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
        base: sample_float_provider(c.get("base"), rand),
    }
}

/// Decode one `EnchantmentEntityEffect` (`EnchantmentEntityEffect.bootstrap`).
/// `all_of` flattens recursively; the returned effects are applied in order.
pub fn parse_entity_effect(
    tag: &Tag,
    level: i32,
    rand: &mut dyn Rand,
) -> Vec<AppliedEffect> {
    let mut out = Vec::new();
    collect_entity_effects(tag, level, rand, &mut out);
    out
}

fn collect_entity_effects(
    tag: &Tag,
    level: i32,
    rand: &mut dyn Rand,
    out: &mut Vec<AppliedEffect>,
) {
    let Some(c) = tag.as_compound() else { return };
    let Some(ty) = c.get_str("type") else { return };
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    match ty {
        "all_of" => {
            if let Some(list) = c.get_list("effects") {
                for e in list.iter() {
                    collect_entity_effects(e, level, rand, out);
                }
            }
        }
        "apply_mob_effect" => {
            let Some(set) = c.get("to_apply").and_then(parse_holder_set) else { return };
            let effects = resolve_mob_effects(&set);
            if effects.is_empty() {
                return;
            }
            // `getRandomElement(random)` always draws `nextInt(size)`.
            let idx = rand.next_int_bound(effects.len() as i32) as usize;
            let effect = effects.get(idx.clamp(0, effects.len() - 1)).cloned().unwrap_or_default();
            let min_dur = c
                .get("min_duration")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(0.0);
            let max_dur = c
                .get("max_duration")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(min_dur);
            let ticks = (random_between(rand, min_dur, max_dur) * 20.0).round() as i32;
            let min_amp = c
                .get("min_amplifier")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(0.0);
            let max_amp = c
                .get("max_amplifier")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(min_amp);
            let amplifier = random_between(rand, min_amp, max_amp).round().max(0.0) as i32;
            out.push(AppliedEffect::ApplyMobEffect { effect, duration_ticks: ticks, amplifier });
        }
        "apply_exhaustion" => {
            let amount = c
                .get("amount")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(0.0);
            out.push(AppliedEffect::ApplyExhaustion { amount });
        }
        "apply_impulse" => {
            let Some(direction) = c.get("direction").and_then(parse_vec3) else { return };
            let Some(scale) = c.get("coordinate_scale").and_then(parse_vec3) else { return };
            let magnitude = c
                .get("magnitude")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(0.0);
            out.push(AppliedEffect::ApplyImpulse {
                direction,
                coordinate_scale: scale,
                magnitude,
            });
        }
        "change_item_damage" => {
            let amount = c
                .get("amount")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .or_else(|| c.get("amount").and_then(Tag::as_f64).map(|v| v as f32))
                .unwrap_or(0.0);
            out.push(AppliedEffect::ChangeItemDamage { amount });
        }
        "damage_entity" => {
            let min_damage = c
                .get("min_damage")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(0.0);
            let max_damage = c
                .get("max_damage")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(min_damage);
            let damage_type = c
                .get_str("damage_type")
                .unwrap_or("minecraft:thorns")
                .to_string();
            out.push(AppliedEffect::DamageEntity { min_damage, max_damage, damage_type });
        }
        "explode" => {
            let block_interaction = match c.get_str("block_interaction").unwrap_or("none") {
                "none" => "none",
                "block" => "block",
                "mob" => "mob",
                "tnt" => "tnt",
                _ => "trigger",
            };
            let radius = c
                .get("radius")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .unwrap_or(0.0)
                .max(0.0);
            out.push(AppliedEffect::Explode(ExplodeEffectOutcome {
                attribute_to_user: c.get_bool("attribute_to_user").unwrap_or(false),
                damage_type: c.get_str("damage_type").map(String::from),
                knockback_multiplier: c
                    .get("knockback_multiplier")
                    .and_then(parse_level_value)
                    .map(|v| v.calculate(level)),
                immune_blocks: c.get_str("immune_blocks").map(String::from),
                offset: c.get("offset").and_then(parse_vec3).unwrap_or((0.0, 0.0, 0.0)),
                radius,
                create_fire: c.get_bool("create_fire").unwrap_or(false),
                block_interaction,
                small_particle: c
                    .get_compound("small_particle")
                    .and_then(|p| p.get_str("type"))
                    .unwrap_or("minecraft:poof")
                    .to_string(),
                large_particle: c
                    .get_compound("large_particle")
                    .and_then(|p| p.get_str("type"))
                    .unwrap_or("minecraft:explosion")
                    .to_string(),
                sound: c
                    .get_str("sound")
                    .unwrap_or("minecraft:entity.generic.explode")
                    .to_string(),
            }));
        }
        "ignite" => {
            let duration = c
                .get("duration")
                .and_then(parse_level_value)
                .map(|v| v.calculate(level))
                .or_else(|| c.get("duration").and_then(Tag::as_f64).map(|v| v as f32))
                .unwrap_or(0.0);
            out.push(AppliedEffect::Ignite { duration_seconds: duration });
        }
        "play_sound" => {
            let Some(sounds) = c.get("sound").and_then(parse_holder_set) else { return };
            if sounds.is_empty() {
                return;
            }
            // `Mth.clamp(enchantmentLevel - 1, 0, size - 1)`.
            let idx = (level - 1).clamp(0, sounds.len() as i32 - 1) as usize;
            out.push(AppliedEffect::PlaySound {
                sound: sounds[idx].clone(),
                volume: c
                    .get("volume")
                    .map(|v| sample_float_provider(Some(v), rand))
                    .unwrap_or(1.0),
                pitch: c
                    .get("pitch")
                    .map(|v| sample_float_provider(Some(v), rand))
                    .unwrap_or(1.0),
            });
        }
        "replace_block" => {
            let Some(block_state) = c.get("block_state").and_then(parse_block_state_provider) else {
                return;
            };
            out.push(AppliedEffect::ReplaceBlock {
                offset: c.get("offset").and_then(parse_vec3i).unwrap_or((0, 0, 0)),
                predicate: c.get("predicate").and_then(parse_block_predicate),
                block_state,
                trigger_game_event: c.get_str("trigger_game_event").map(String::from),
            });
        }
        "set_block_properties" => {
            let mut properties = Vec::new();
            if let Some(props) = c.get_compound("properties") {
                for (k, v) in props.iter() {
                    if let Some(value) = v.as_str() {
                        properties.push((k.to_string(), value.to_string()));
                    }
                }
            }
            out.push(AppliedEffect::SetBlockProperties {
                properties,
                offset: c.get("offset").and_then(parse_vec3i).unwrap_or((0, 0, 0)),
                trigger_game_event: c.get_str("trigger_game_event").map(String::from),
            });
        }
        "spawn_particles" => {
            let Some(particle) = c
                .get_compound("particle")
                .and_then(|p| p.get_str("type"))
                .map(String::from)
            else {
                return;
            };
            out.push(AppliedEffect::SpawnParticles(SpawnParticlesOutcome {
                particle,
                horizontal_position: parse_position_source(c.get("horizontal_position")),
                vertical_position: parse_position_source(c.get("vertical_position")),
                horizontal_velocity: parse_velocity_source(c.get("horizontal_velocity"), rand),
                vertical_velocity: parse_velocity_source(c.get("vertical_velocity"), rand),
                speed: sample_float_provider(c.get("speed"), rand),
            }));
        }
        "summon_entity" => {
            let Some(entity_types) = c.get("entity").and_then(parse_holder_set) else { return };
            out.push(AppliedEffect::SummonEntity {
                entity_types,
                join_team: c.get_bool("join_team").unwrap_or(false),
            });
        }
        // `RunFunction.CODEC` (`effects/RunFunction`): the function id.
        "run_function" => {
            let Some(function) = c.get_str("function") else { return };
            out.push(AppliedEffect::RunFunction { function: function.to_string() });
        }
        // `replace_disk` is only reachable through `location_changed`
        // (frost walker), which the server does not run yet, so the effect
        // audit reports it rather than silently applying it.
        _ => {}
    }
}

/// `EnchantmentHelper.doPostAttackEffectsWithItemSourceOnBreak` (`EnchantmentHelper`), attacker half: the
/// `enchanted: attacker` `post_attack` effects of the attacker's mainhand weapon (fire aspect, wind burst, bane,
/// channeling), each applied to its `affected` entity. `Enchantment.doPostAttack` (`Enchantment`) filters
/// by the target side, matches `damageContext` and resolves `affected`. The victim's armour is walked by
/// [`victim_post_attack_effects`] when the hit lands. Not ported: the attackerless branch (`attackerlessOnBreak`, a
/// source whose attacker is not a `LivingEntity`), which builds an `EnchantedItemInUse` with a break callback.
///
/// `attacker_weapon_components` — the weapon's components (mainhand only per `runIterationOnItem`).
pub fn post_attack_effects(
    reg: &Enchantments,
    attacker_weapon_components: Option<&Compound>,
    victim: EntityQuery,
    damage: DamageQuery,
    rand: &mut dyn Rand,
) -> Vec<PostAttackOutcome> {
    let mut out = Vec::new();
    if let Some(weapon) = attacker_weapon_components {
        for_each_in_slot(reg, weapon, EquipmentSlot::Mainhand, |def, level, _| {
            let ctx = damage_context(level, victim, damage);
            let Some(list) = def.effects.get("minecraft:post_attack").and_then(Tag::as_list) else {
                return;
            };
            for entry in list.iter() {
                let Some(c) = entry.as_compound() else { continue };
                let enchanted = c
                    .get_str("enchanted")
                    .and_then(EnchantTarget::from_name)
                    .unwrap_or(EnchantTarget::Victim);
                if enchanted != EnchantTarget::Attacker {
                    continue;
                }
                let ok = match c.get_compound("requirements") {
                    Some(r) => eval_condition(r, &ctx, rand),
                    None => true,
                };
                if !ok {
                    continue;
                }
                let affected = c
                    .get_str("affected")
                    .and_then(EnchantTarget::from_name)
                    .unwrap_or(EnchantTarget::Victim);
                if let Some(eff) = c.get("effect") {
                    for effect in parse_entity_effect(eff, level, rand) {
                        out.push(PostAttackOutcome { target: affected, effect });
                    }
                }
            }
        });
    }
    out
}

/// `Mth.randomBetween(entity.getRandom(), min, max)` (`Mth`), the amount `DamageEntity.apply`
/// (`effects/DamageEntity`) hurts with. It always draws one float, even when `min == max`.
pub fn damage_entity_amount(min: f32, max: f32, rand: &mut dyn Rand) -> f32 {
    rand.next_float() * (max - min) + min
}

/// An armour piece of a post-attack victim as the walk reads it (`components`, the item, `damageable`) and writes it
/// (`stack`, the durability state after each `ChangeItemDamage`).
pub struct VictimPiece<'a> {
    pub slot: EquipmentSlot,
    pub components: &'a Compound,
    pub item_id: u32,
    pub item_name: &'a str,
    /// `DataComponents.MAX_DAMAGE` and `DAMAGE` both present (`ChangeItemDamage.apply`'s guard).
    pub damageable: bool,
    pub stack: durability::Durability,
}

/// One resolved victim-side `post_attack` effect, in the order vanilla applies it.
#[derive(Clone, Debug)]
pub enum PostAttackStep {
    /// `DamageEntity.apply`: `hurtServer` on `target` with `DamageSource(damage_type, owner)`, where the owner is the
    /// enchanted victim (`item.owner()`).
    Damage { target: EnchantTarget, amount: f32, damage_type: String },
    /// `ChangeItemDamage.apply` (`effects/ChangeItemDamage`): `hurtAndBreak` on the victim's piece in `slot`,
    /// owned by the victim. `outcome` is the stack after the write.
    Wear { slot: EquipmentSlot, outcome: durability::HurtOutcome },
    /// Any other effect, applied to `target` as before.
    Other(PostAttackOutcome),
}

/// `EnchantmentHelper.doPostAttackEffectsWithItemSourceOnBreak` (`EnchantmentHelper`), victim half: every
/// `enchanted: victim` `post_attack` effect of the victim's armour, pieces in the order given (vanilla's equipment
/// order, FEET, LEGS, CHEST, HEAD). Thorns is the only vanilla enchantment with one (`thorns.json`: chance
/// `0.15 × level`, `damage_entity` 1-5, `change_item_damage` 2 on the enchanted piece, affected attacker).
///
/// Draws are interleaved as vanilla makes them: the chance roll and each `ChangeItemDamage` Unbreaking roll use
/// `level_rand` (`serverLevel.getRandom()`), and each `DamageEntity` amount uses `entity_rand` (the damaged entity's
/// own random). A piece is written before the next piece's roll, so later pieces see the new durability. `creative`
/// is the victim's `hasInfiniteMaterials` (`ItemStack.processDurabilityChange`, `ItemStack`).
pub fn victim_post_attack_effects(
    reg: &Enchantments,
    pieces: &mut [VictimPiece<'_>],
    creative: bool,
    victim: EntityQuery,
    damage: DamageQuery,
    level_rand: &mut dyn Rand,
    entity_rand: &mut dyn Rand,
) -> Vec<PostAttackStep> {
    let mut out = Vec::new();
    for i in 0..pieces.len() {
        let comps: &Compound = pieces[i].components;
        let slot = pieces[i].slot;
        for_each_in_slot(reg, comps, slot, |def, level, _| {
            let ctx = damage_context(level, victim, damage);
            let Some(list) = def.effects.get("minecraft:post_attack").and_then(Tag::as_list) else {
                return;
            };
            for entry in list.iter() {
                let Some(c) = entry.as_compound() else { continue };
                let enchanted = c
                    .get_str("enchanted")
                    .and_then(EnchantTarget::from_name)
                    .unwrap_or(EnchantTarget::Victim);
                if enchanted != EnchantTarget::Victim {
                    continue;
                }
                let ok = match c.get_compound("requirements") {
                    Some(r) => eval_condition(r, &ctx, level_rand),
                    None => true,
                };
                if !ok {
                    continue;
                }
                let affected = c
                    .get_str("affected")
                    .and_then(EnchantTarget::from_name)
                    .unwrap_or(EnchantTarget::Victim);
                let Some(eff) = c.get("effect") else { continue };
                for effect in parse_entity_effect(eff, level, level_rand) {
                    match effect {
                        AppliedEffect::DamageEntity { min_damage, max_damage, damage_type } => {
                            let amount = damage_entity_amount(min_damage, max_damage, entity_rand);
                            out.push(PostAttackStep::Damage { target: affected, amount, damage_type });
                        }
                        AppliedEffect::ChangeItemDamage { amount } => {
                            let piece = &mut pieces[i];
                            let wearer = durability::Wearer {
                                item_id: piece.item_id,
                                item_name: piece.item_name,
                                enchantments: piece.components,
                                damageable: piece.damageable,
                                infinite_materials: creative,
                            };
                            let outcome = durability::hurt_and_break(reg, piece.stack, wearer, amount as i32, level_rand);
                            piece.stack = outcome.stack;
                            if outcome.trigger_damage.is_some() {
                                out.push(PostAttackStep::Wear { slot, outcome });
                            }
                        }
                        other => out.push(PostAttackStep::Other(PostAttackOutcome { target: affected, effect: other })),
                    }
                }
            }
        });
    }
    out
}

/// `EnchantmentHelper.doPostPiercingAttackEffects` (line 218-225) —
/// `post_piercing_attack` effects on the user's weapon (`Enchantment
/// .doPostPiercingAttack` line 351-357 applies each to the user).
pub fn post_piercing_attack_effects(
    reg: &Enchantments,
    weapon_components: &Compound,
    user: EntityQuery,
    rand: &mut dyn Rand,
) -> Vec<PostAttackOutcome> {
    let mut out = Vec::new();
    for_each_in_slot(reg, weapon_components, EquipmentSlot::Mainhand, |def, level, _| {
        let ctx = entity_context(level, user);
        let Some(list) = def
            .effects
            .get("minecraft:post_piercing_attack")
            .and_then(Tag::as_list)
        else {
            return;
        };
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            let ok = match c.get_compound("requirements") {
                Some(r) => eval_condition(r, &ctx, rand),
                None => true,
            };
            if !ok {
                continue;
            }
            if let Some(eff) = c.get("effect") {
                for effect in parse_entity_effect(eff, level, rand) {
                    out.push(PostAttackOutcome { target: EnchantTarget::Attacker, effect });
                }
            }
        }
    });
    out
}

/// `EnchantmentHelper.onHitBlock` (`EnchantmentHelper`) →
/// `Enchantment.onHitBlock` (`Enchantment`): the weapon's
/// `hit_block` effects for a projectile that landed on a block. `projectile`
/// is `THIS_ENTITY` and `location` the ORIGIN view at the compensated hit
/// position (`blockHitContext`, `Enchantment`). The returned
/// effects apply at that position, in enchantment order.
pub fn hit_block_effects(
    reg: &Enchantments,
    weapon_components: &Compound,
    projectile: EntityQuery,
    location: LocationQuery,
    rand: &mut dyn Rand,
) -> Vec<AppliedEffect> {
    let mut out = Vec::new();
    for_each_in_slot(reg, weapon_components, EquipmentSlot::Mainhand, |def, level, _| {
        let ctx = EnchantContext {
            level,
            damage: None,
            this_entity: Some(projectile),
            tool: None,
            enchantment_active: None,
            location: Some(location),
        };
        let Some(list) = def.effects.get("minecraft:hit_block").and_then(Tag::as_list) else {
            return;
        };
        for entry in list.iter() {
            let Some(c) = entry.as_compound() else { continue };
            let ok = match c.get_compound("requirements") {
                Some(r) => eval_condition(r, &ctx, rand),
                None => true,
            };
            if !ok {
                continue;
            }
            if let Some(eff) = c.get("effect") {
                out.extend(parse_entity_effect(eff, level, rand));
            }
        }
    });
    out
}

/// `EnchantmentHelper.tickEffects` (`EnchantmentHelper`):
/// the `tick` effects of every worn/held piece, in `runIterationOnEquipment` slot order, applied to the
/// wearer each tick (`LivingEntity.baseTick`). `target` in the outcomes is the wearer. Per piece,
/// `Enchantment.tick` (`Enchantment`) applies each
/// `tick` effect whose requirements match the wearer's entity context.
pub fn tick_effects(
    reg: &Enchantments,
    equipment: &[(EquipmentSlot, &Compound)],
    wearer: EntityQuery,
    rand: &mut dyn Rand,
) -> Vec<PostAttackOutcome> {
    let mut out = Vec::new();
    for (slot, components) in equipment {
        for_each_in_slot(reg, components, *slot, |def, level, _| {
            let ctx = entity_context(level, wearer);
            let Some(list) = def.effects.get("minecraft:tick").and_then(Tag::as_list) else {
                return;
            };
            for entry in list.iter() {
                let Some(c) = entry.as_compound() else { continue };
                let ok = match c.get_compound("requirements") {
                    Some(r) => eval_condition(r, &ctx, rand),
                    None => true,
                };
                if !ok {
                    continue;
                }
                if let Some(eff) = c.get("effect") {
                    for effect in parse_entity_effect(eff, level, rand) {
                        out.push(PostAttackOutcome { target: EnchantTarget::Attacker, effect });
                    }
                }
            }
        });
    }
    out
}

// ---------------------------------------------------------------------------
// `EnchantmentLocationBasedEffect` (`location_changed`):
// `Enchantment.runLocationChangedEffects` (`Enchantment`).
// ---------------------------------------------------------------------------

/// One `EnchantmentAttributeEffect` modifier evaluated at the enchantment level
/// (`EnchantmentAttributeEffect.getModifier`, `EnchantmentAttributeEffect`).
#[derive(Clone, Debug, PartialEq)]
pub struct AttributeMod {
    pub attribute: String,
    pub id: String,
    pub amount: f64,
    pub operation: ModifierOp,
}

/// `ReplaceDisk` with its `LevelBasedValue`s evaluated (`ReplaceDisk`).
#[derive(Clone, Debug)]
pub struct ReplaceDisk {
    /// `(int) radius.calculate(level)`.
    pub radius: i32,
    /// `(int) height.calculate(level)`.
    pub height: i32,
    pub offset: (i32, i32, i32),
    pub predicate: Option<BlockPredicate>,
    pub block_state: BlockStateSpec,
    pub trigger_game_event: Option<String>,
}

/// One evaluated `EnchantmentLocationBasedEffect`.
#[derive(Clone, Debug)]
pub enum LocationApplied {
    /// `EnchantmentAttributeEffect.onChangedBlock`: one transient modifier.
    Attribute(AttributeMod),
    /// `ReplaceDisk.apply` (`ReplaceDisk`).
    ReplaceDisk(ReplaceDisk),
}

/// A `location_changed` effect active on one entity: its equipment slot, its
/// enchantment, its index in that enchantment's `location_changed` list and the
/// attribute modifiers it added (removed again on deactivation).
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveLocation {
    pub slot: EquipmentSlot,
    pub enchantment: String,
    pub effect: usize,
    pub attributes: Vec<AttributeMod>,
}

/// One `location_changed` callback, in vanilla order.
#[derive(Clone, Debug)]
pub enum LocationOutcome {
    /// `EnchantmentLocationBasedEffect.onChangedBlock(.., becameActive)`.
    Changed { key: ActiveLocation, became_active: bool, applied: Vec<LocationApplied> },
    /// `EnchantmentLocationBasedEffect.onDeactivated`.
    Deactivated(ActiveLocation),
}

/// Decode one `location_changed` effect and evaluate it at `level`; `all_of`
/// flattens. Effect types outside `attribute`, `replace_disk` and `all_of` are not
/// in the vanilla 26.2 data this port ships, so they decode to nothing.
pub fn parse_location_effect(tag: &Tag, level: i32) -> Vec<LocationApplied> {
    let mut out = Vec::new();
    collect_location_effects(tag, level, &mut out);
    out
}

fn collect_location_effects(tag: &Tag, level: i32, out: &mut Vec<LocationApplied>) {
    let Some(c) = tag.as_compound() else { return };
    let Some(ty) = c.get_str("type") else { return };
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    match ty {
        "all_of" => {
            if let Some(list) = c.get_list("effects") {
                for e in list.iter() {
                    collect_location_effects(e, level, out);
                }
            }
        }
        "attribute" => {
            let (Some(attribute), Some(amount), Some(operation)) = (
                c.get_str("attribute"),
                c.get("amount").and_then(parse_level_value),
                c.get_str("operation").and_then(ModifierOp::from_name),
            ) else {
                return;
            };
            out.push(LocationApplied::Attribute(AttributeMod {
                attribute: attribute.to_string(),
                id: c.get_str("id").unwrap_or("").to_string(),
                amount: f64::from(amount.calculate(level)),
                operation,
            }));
        }
        "replace_disk" => {
            let (Some(radius), Some(height), Some(block_state)) = (
                c.get("radius").and_then(parse_level_value),
                c.get("height").and_then(parse_level_value),
                c.get("block_state").and_then(parse_block_state_provider),
            ) else {
                return;
            };
            // An optional predicate that fails to decode fails the whole effect
            // closed (vanilla would not know the predicate type either).
            let predicate = match c.get("predicate") {
                Some(p) => match parse_block_predicate(p) {
                    Some(p) => Some(p),
                    None => return,
                },
                None => None,
            };
            out.push(LocationApplied::ReplaceDisk(ReplaceDisk {
                radius: radius.calculate(level) as i32,
                height: height.calculate(level) as i32,
                offset: c.get("offset").and_then(parse_vec3i).unwrap_or((0, 0, 0)),
                predicate,
                block_state,
                trigger_game_event: c.get_str("trigger_game_event").map(str::to_string),
            }));
        }
        _ => {}
    }
}

/// `Enchantment.runLocationChangedEffects` over every equipped piece
/// (`EnchantmentHelper.runLocationChangedEffects`, `EnchantmentHelper`).
///
/// `active` is the entity's live set (`LivingEntity.activeLocationDependentEnchantments`)
/// and is updated in place. Each requirement is evaluated with `enchantment_active` set to
/// whether that effect was already active (`Enchantment`, `locationContext`). An
/// active entry whose enchantment is no longer on its slot is deactivated, which is what
/// `stopLocationBasedEffects` does on unequip (`Enchantment`).
/// `scope` is the slot set this pass covers: all six for a move, the changed slots for an
/// equipment change (`LivingEntity.collectEquipmentChanges`, `LivingEntity`).
/// Only active entries in `scope` are deactivated.
pub fn location_changed_effects(
    reg: &Enchantments,
    equipment: &[(EquipmentSlot, &Compound)],
    scope: &[EquipmentSlot],
    entity: EntityQuery,
    active: &mut Vec<ActiveLocation>,
    rand: &mut dyn Rand,
) -> Vec<LocationOutcome> {
    let mut out = Vec::new();
    let mut present: Vec<(EquipmentSlot, String)> = Vec::new();
    for (slot, components) in equipment {
        for_each_in_slot(reg, components, *slot, |def, level, _| {
            present.push((*slot, def.name.clone()));
            let Some(list) = def.effects.get("minecraft:location_changed").and_then(Tag::as_list) else {
                return;
            };
            for (index, entry) in list.iter().enumerate() {
                let Some(c) = entry.as_compound() else { continue };
                let was = active
                    .iter()
                    .position(|a| a.slot == *slot && a.enchantment == def.name && a.effect == index);
                let mut ctx = entity_context(level, entity);
                ctx.enchantment_active = Some(was.is_some());
                let matches = match c.get_compound("requirements") {
                    Some(r) => eval_condition(r, &ctx, &mut *rand),
                    None => true,
                };
                if matches {
                    let applied = c
                        .get("effect")
                        .map(|e| parse_location_effect(e, level))
                        .unwrap_or_default();
                    let attributes = applied
                        .iter()
                        .filter_map(|a| match a {
                            LocationApplied::Attribute(m) => Some(m.clone()),
                            LocationApplied::ReplaceDisk(_) => None,
                        })
                        .collect();
                    let key = ActiveLocation {
                        slot: *slot,
                        enchantment: def.name.to_string(),
                        effect: index,
                        attributes,
                    };
                    match was {
                        Some(i) => active[i] = key.clone(),
                        None => active.push(key.clone()),
                    }
                    out.push(LocationOutcome::Changed { key, became_active: was.is_none(), applied });
                } else if let Some(i) = was {
                    out.push(LocationOutcome::Deactivated(active.remove(i)));
                }
            }
        });
    }
    let mut i = 0;
    while i < active.len() {
        let a = &active[i];
        if !scope.contains(&a.slot) || present.iter().any(|(s, n)| *s == a.slot && *n == a.enchantment) {
            i += 1;
        } else {
            out.push(LocationOutcome::Deactivated(active.remove(i)));
        }
    }
    out
}

/// `EnchantmentHelper.getEnchantmentLevel` (`EnchantmentHelper`) — best level of
/// `ench` over the given equipment slots. The slot filter is `Enchantment.getSlotItems`
/// (`Enchantment`): a piece counts only in a slot
/// `ench` matches (`matches_slot`).
pub fn get_enchantment_level(
    reg: &'static Enchantments,
    enchantments_components: &[(EquipmentSlot, &Compound)],
    ench: &str,
) -> i32 {
    let Some(def) = reg.get(ench) else { return 0 };
    let mut best = 0;
    for (slot, components) in enchantments_components {
        if !def.matches_slot(*slot) {
            continue;
        }
        let Some(map) = components.get_compound("minecraft:enchantments") else {
            continue;
        };
        if let Some(level) = map.get(ench).and_then(Tag::as_f64) {
            best = best.max(level as i32);
        }
    }
    best
}

// ---------------------------------------------------------------------------
// `types` helper namespace — the tags/types enums used by the caller for the
// `for_each_effect_of_type` generic in `attributes.rs`.
// ---------------------------------------------------------------------------

/// Effect-component decode types. Only `Attributes` is materialized (needed by
/// `attributes::collect_enchant_attribute_modifiers`); other effect components
/// are consumed via the raw `effects` map + the `*_effect_list` helpers above.
pub mod types {
    use super::{parse_level_value, ModifierOp};
    use mc_nbt::Compound;

    /// Decoded `minecraft:attributes` component on one enchantment — a list of
    /// `{attribute, amount, id, operation}` (`EnchantmentAttributeEffect.MAP_CODEC`).
    #[derive(Clone, Debug, Default)]
    pub struct Attributes {
        /// `(attribute_name, amount: LevelValue, operation, id)`
        pub entries: Vec<(String, super::LevelValue, ModifierOp, String)>,
    }

    impl Attributes {
        /// Decode the `minecraft:attributes` effect component of one
        /// enchantment def (`effects["minecraft:attributes"]` list).
        pub fn decode(effects: &Compound) -> Self {
            let mut entries = Vec::new();
            if let Some(list) = effects.get("minecraft:attributes").and_then(|t| t.as_list()) {
                for entry in list.iter() {
                    let Some(c) = entry.as_compound() else { continue };
                    let Some(attr) = c.get_str("attribute") else { continue };
                    let Some(amount) = c.get("amount").and_then(parse_level_value) else {
                        continue;
                    };
                    let Some(op) = c
                        .get_str("operation")
                        .and_then(ModifierOp::from_name)
                    else {
                        continue;
                    };
                    let id = c.get_str("id").unwrap_or("").to_string();
                    entries.push((attr.to_string(), amount, op, id));
                }
            }
            Attributes { entries }
        }
    }
}

/// Generic `for_each` over one effect component type.
/// Only `types::Attributes` is decoded today; adding new decoded component
/// types is a matter of adding a `decode` impl + `EffectComponent` impl.
pub fn for_each_effect_of_type<T: EffectComponent>(
    reg: &Enchantments,
    components: &Compound,
    slot: EquipmentSlot,
    mut f: impl FnMut(i32, T),
) {
    for_each_in_slot(reg, components, slot, |def, level, _| {
        f(level, T::decode(&def.effects));
    });
}

/// Decode an effect component struct from an `EnchantmentDef.effects` map.
pub trait EffectComponent {
    fn decode(effects: &Compound) -> Self;
}
impl EffectComponent for types::Attributes {
    fn decode(effects: &Compound) -> Self {
        types::Attributes::decode(effects)
    }
}
