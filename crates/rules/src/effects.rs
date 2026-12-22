//! Mob effects — ported from vanilla 26.1.2 `effect`.
//!
//! Layout mirrors the vanilla structure:
//! - [`MobEffect`] — static per-effect data (`MobEffects` / per-class overrides).
//! - [`MobEffectInstance`] — one active application on an entity
//!   (`MobEffectInstance`), including the hidden lower-level instance list.
//! - [`ActiveEffects`] — the `LivingEntity.activeEffects` map plus `tickServer`
//!   driver (`LivingEntity.tickEffects`/`addEffect`/`removeEffect`).
//!
//! Damage sources are modelled as plain [`DamageType`]s — the world layer maps
//! them onto the real `minecraft:damage_type` registry.

use mc_data::entity::EntityType;
use mc_data::tags;

/// `minecraft:damage_type` name used by an effect when it hurts an entity.
/// Keeps `mc-rules` decoupled from the damage module; the caller resolves the
/// name through `mc_data::registry::protocol_id("minecraft:damage_type", name)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DamageType {
    /// `minecraft:magic` — poison, instant damage, poison splash on water-sensitive mobs.
    Magic,
    /// `minecraft:wither` — the wither effect.
    Wither,
    /// `minecraft:starve` — starvation (`FoodData.tick`).
    Starve,
    /// `minecraft:indirect_magic` — splash instant damage/heal with an attacker.
    IndirectMagic,
    /// `minecraft:ender_pearl` — ender pearl throw damage.
    EnderPearl,
    /// `minecraft:wind_charge` — direct wind charge hit.
    WindCharge,
    /// `minecraft:fall` — fall damage.
    Fall,
    /// `minecraft:explosion` / `minecraft:player_explosion`-family damage.
    Explosion,
}

/// Attribute-modifier operation. Mirrors `AttributeModifier.Operation`
/// (`world/entity/ai/attributes/AttributeModifier`) — `#[repr(u8)]` is the
/// protocol id (0..=2) sent in `ClientboundUpdateAttributesPacket`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum AttributeOp {
    /// `ADD_VALUE` — flat addition (applied first).
    AddValue = 0,
    /// `ADD_MULTIPLIED_BASE` — `(base + add) * (1 + sum)`.
    AddMultipliedBase = 1,
    /// `ADD_MULTIPLIED_TOTAL` — running total multiplied by `(1 + amount)`.
    AddMultipliedTotal = 2,
}

/// One attribute modifier an active effect contributes
/// (`MobEffect.AttributeTemplate` — `MobEffect`).
///
/// `id` is the modifier identifier (`minecraft:effect.<name>`);
/// `amount` is `base * (amplifier + 1)` computed lazily by
/// [`MobEffect::modifiers_for`].
#[derive(Clone, Copy, Debug)]
pub struct AttributeModifier {
    /// Attribute registry name, e.g. `"minecraft:movement_speed"`.
    pub attribute: &'static str,
    /// Modifier id, e.g. `"minecraft:effect.speed"`.
    pub id: &'static str,
    /// Base amount — multiplied by `amplifier + 1` at application time.
    pub amount: f64,
    /// `AttributeModifier.Operation`.
    pub op: AttributeOp,
}

/// `MobEffectCategory` (`world/effect/MobEffectCategory`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EffectCategory {
    /// `BENEFICIAL`.
    Beneficial,
    /// `HARMFUL`.
    Harmful,
    /// `NEUTRAL`.
    Neutral,
}

/// How an effect applies on its server tick — models the per-class
/// `MobEffect` subclasses (`shouldApplyEffectTickThisTick`/`applyEffectTick`).
#[derive(Clone, Copy, Debug)]
pub enum EffectKind {
    /// Plain base effect — `shouldApplyEffectTickThisTick` always false.
    Passive,
    /// `RegenerationMobEffect`: every `50 >> amplifier` ticks, heals 1 hp when
    /// `health < max_health` (`RegenerationMobEffect`).
    Regeneration,
    /// `PoisonMobEffect`: every `25 >> amplifier` ticks, 1 `magic` damage while
    /// `health > 1` — never kills (`PoisonMobEffect`).
    Poison,
    /// `WitherMobEffect`: every `40 >> amplifier` ticks, 1 `wither` damage —
    /// can kill (`WitherMobEffect`).
    Wither,
    /// `HealOrHarmMobEffect` (instant_health/instant_damage): every tick while
    /// duration ≥ 1 (`InstantaneousMobEffect`). Heals
    /// `4 << amp` or hurts `6 << amp` magic, swapped for undead
    /// (`HealOrHarmMobEffect`).
    HealOrHarm {
        /// `isHarm` — true for instant_damage.
        harm: bool,
    },
    /// `HungerMobEffect`: every tick, `0.005 * (amp+1)` exhaustion
    /// (players only — `HungerMobEffect`).
    Hunger,
    /// `SaturationMobEffect` (instantaneous): every tick while duration ≥ 1,
    /// `foodData.eat(amp+1, 1.0)` (`SaturationMobEffect`).
    Saturation,
    /// `AbsorptionMobEffect`: every tick; the instance ends early once
    /// `absorption_amount <= 0` (`AbsorptionMobEffect`).
    Absorption,
    /// `RaidOmenMobEffect`: applies only on the last tick (`d == 1`)
    /// (`RaidOmenMobEffect`). The raid itself is world logic; the
    /// engine sees [`TickOutcome::Expire`] after the apply.
    RaidOmen,
    /// The environment tick combines this with powder snow and thawing.
    Freezing,
}

/// Static per-effect table row (`MobEffects`).
#[derive(Clone, Copy, Debug)]
pub struct MobEffect {
    /// Registry name, `"minecraft:speed"`.
    pub name: &'static str,
    /// `mob_effect` registry protocol id (registries.json order, dense 0..=39).
    pub id: u16,
    /// `MobEffectCategory`.
    pub category: EffectCategory,
    /// Particle color as ARGB-less RGB (`MobEffect#getColor`).
    pub color: u32,
    /// Behaviour class.
    pub kind: EffectKind,
    /// Attribute modifiers (`addAttributeModifier` calls).
    pub modifiers: &'static [AttributeModifier],
    /// `setBlendDuration(in, out, advance)` — client rendering only.
    pub blend_in_ticks: u16,
    /// See above.
    pub blend_out_ticks: u16,
    /// See above.
    pub blend_out_advance_ticks: u16,
}

const fn effect(
    name: &'static str,
    id: u16,
    category: EffectCategory,
    color: u32,
    kind: EffectKind,
    modifiers: &'static [AttributeModifier],
) -> MobEffect {
    MobEffect {
        name,
        id,
        category,
        color,
        kind,
        modifiers,
        blend_in_ticks: 0,
        blend_out_ticks: 0,
        blend_out_advance_ticks: 0,
    }
}

const fn blended(
    name: &'static str,
    id: u16,
    category: EffectCategory,
    color: u32,
    kind: EffectKind,
    modifiers: &'static [AttributeModifier],
    in_ticks: u16,
    out_ticks: u16,
    advance_ticks: u16,
) -> MobEffect {
    MobEffect {
        name,
        id,
        category,
        color,
        kind,
        modifiers,
        blend_in_ticks: in_ticks,
        blend_out_ticks: out_ticks,
        blend_out_advance_ticks: advance_ticks,
    }
}

const fn modifier(
    attribute: &'static str,
    id: &'static str,
    amount: f64,
    op: AttributeOp,
) -> AttributeModifier {
    AttributeModifier {
        attribute,
        id,
        amount,
        op,
    }
}

// MobEffects — one row per `register(...)` call,
// in registry order. `amount` is the literal constructor argument.
const MOD_SPEED: &[AttributeModifier] = &[modifier(
    "minecraft:movement_speed",
    "minecraft:effect.speed",
    0.20000000298023224,
    AttributeOp::AddMultipliedTotal,
)];
const MOD_SLOWNESS: &[AttributeModifier] = &[modifier(
    "minecraft:movement_speed",
    "minecraft:effect.slowness",
    -0.15000000596046448,
    AttributeOp::AddMultipliedTotal,
)];
const MOD_HASTE: &[AttributeModifier] = &[modifier(
    "minecraft:attack_speed",
    "minecraft:effect.haste",
    0.10000000149011612,
    AttributeOp::AddMultipliedTotal,
)];
const MOD_MINING_FATIGUE: &[AttributeModifier] = &[modifier(
    "minecraft:attack_speed",
    "minecraft:effect.mining_fatigue",
    -0.10000000149011612,
    AttributeOp::AddMultipliedTotal,
)];
const MOD_STRENGTH: &[AttributeModifier] = &[modifier(
    "minecraft:attack_damage",
    "minecraft:effect.strength",
    3.0,
    AttributeOp::AddValue,
)];
const MOD_JUMP_BOOST: &[AttributeModifier] = &[modifier(
    "minecraft:safe_fall_distance",
    "minecraft:effect.jump_boost",
    1.0,
    AttributeOp::AddValue,
)];
const MOD_INVISIBILITY: &[AttributeModifier] = &[modifier(
    "minecraft:waypoint_transmit_range",
    "minecraft:effect.waypoint_transmit_range_hide",
    -1.0,
    AttributeOp::AddMultipliedTotal,
)];
const MOD_WEAKNESS: &[AttributeModifier] = &[modifier(
    "minecraft:attack_damage",
    "minecraft:effect.weakness",
    -4.0,
    AttributeOp::AddValue,
)];
const MOD_HEALTH_BOOST: &[AttributeModifier] = &[modifier(
    "minecraft:max_health",
    "minecraft:effect.health_boost",
    4.0,
    AttributeOp::AddValue,
)];
const MOD_ABSORPTION: &[AttributeModifier] = &[modifier(
    "minecraft:max_absorption",
    "minecraft:effect.absorption",
    4.0,
    AttributeOp::AddValue,
)];
const MOD_LUCK: &[AttributeModifier] = &[modifier(
    "minecraft:luck",
    "minecraft:effect.luck",
    1.0,
    AttributeOp::AddValue,
)];
const MOD_UNLUCK: &[AttributeModifier] = &[modifier(
    "minecraft:luck",
    "minecraft:effect.unluck",
    -1.0,
    AttributeOp::AddValue,
)];

pub const FREEZING: u16 = 40;

/// All `MobEffect`s indexed by registry id (0..=40).
/// Source: `MobEffects` + `generated/reports/registries.json`.
pub static MOB_EFFECTS: &[MobEffect] = &[
    // 0 speed
    effect(
        "minecraft:speed",
        0,
        EffectCategory::Beneficial,
        3402751,
        EffectKind::Passive,
        MOD_SPEED,
    ),
    // 1 slowness
    effect(
        "minecraft:slowness",
        1,
        EffectCategory::Harmful,
        9154528,
        EffectKind::Passive,
        MOD_SLOWNESS,
    ),
    // 2 haste
    effect(
        "minecraft:haste",
        2,
        EffectCategory::Beneficial,
        14270531,
        EffectKind::Passive,
        MOD_HASTE,
    ),
    // 3 mining_fatigue
    effect(
        "minecraft:mining_fatigue",
        3,
        EffectCategory::Harmful,
        4866583,
        EffectKind::Passive,
        MOD_MINING_FATIGUE,
    ),
    // 4 strength
    effect(
        "minecraft:strength",
        4,
        EffectCategory::Beneficial,
        16762624,
        EffectKind::Passive,
        MOD_STRENGTH,
    ),
    // 5 instant_health (HealOrHarm, isHarm=false)
    effect(
        "minecraft:instant_health",
        5,
        EffectCategory::Beneficial,
        16262179,
        EffectKind::HealOrHarm { harm: false },
        &[],
    ),
    // 6 instant_damage (HealOrHarm, isHarm=true)
    effect(
        "minecraft:instant_damage",
        6,
        EffectCategory::Harmful,
        11101546,
        EffectKind::HealOrHarm { harm: true },
        &[],
    ),
    // 7 jump_boost
    effect(
        "minecraft:jump_boost",
        7,
        EffectCategory::Beneficial,
        16646020,
        EffectKind::Passive,
        MOD_JUMP_BOOST,
    ),
    // 8 nausea (blend 150/20/60)
    blended(
        "minecraft:nausea",
        8,
        EffectCategory::Harmful,
        5578058,
        EffectKind::Passive,
        &[],
        150,
        20,
        60,
    ),
    // 9 regeneration
    effect(
        "minecraft:regeneration",
        9,
        EffectCategory::Beneficial,
        13458603,
        EffectKind::Regeneration,
        &[],
    ),
    // 10 resistance
    effect(
        "minecraft:resistance",
        10,
        EffectCategory::Beneficial,
        9520880,
        EffectKind::Passive,
        &[],
    ),
    // 11 fire_resistance
    effect(
        "minecraft:fire_resistance",
        11,
        EffectCategory::Beneficial,
        16750848,
        EffectKind::Passive,
        &[],
    ),
    // 12 water_breathing
    effect(
        "minecraft:water_breathing",
        12,
        EffectCategory::Beneficial,
        10017472,
        EffectKind::Passive,
        &[],
    ),
    // 13 invisibility
    effect(
        "minecraft:invisibility",
        13,
        EffectCategory::Beneficial,
        16185078,
        EffectKind::Passive,
        MOD_INVISIBILITY,
    ),
    // 14 blindness
    effect(
        "minecraft:blindness",
        14,
        EffectCategory::Harmful,
        2039587,
        EffectKind::Passive,
        &[],
    ),
    // 15 night_vision
    effect(
        "minecraft:night_vision",
        15,
        EffectCategory::Beneficial,
        12779366,
        EffectKind::Passive,
        &[],
    ),
    // 16 hunger
    effect(
        "minecraft:hunger",
        16,
        EffectCategory::Harmful,
        5797459,
        EffectKind::Hunger,
        &[],
    ),
    // 17 weakness
    effect(
        "minecraft:weakness",
        17,
        EffectCategory::Harmful,
        4738376,
        EffectKind::Passive,
        MOD_WEAKNESS,
    ),
    // 18 poison
    effect(
        "minecraft:poison",
        18,
        EffectCategory::Harmful,
        8889187,
        EffectKind::Poison,
        &[],
    ),
    // 19 wither
    effect(
        "minecraft:wither",
        19,
        EffectCategory::Harmful,
        7561558,
        EffectKind::Wither,
        &[],
    ),
    // 20 health_boost
    effect(
        "minecraft:health_boost",
        20,
        EffectCategory::Beneficial,
        16284963,
        EffectKind::Passive,
        MOD_HEALTH_BOOST,
    ),
    // 21 absorption
    effect(
        "minecraft:absorption",
        21,
        EffectCategory::Beneficial,
        2445989,
        EffectKind::Absorption,
        MOD_ABSORPTION,
    ),
    // 22 saturation
    effect(
        "minecraft:saturation",
        22,
        EffectCategory::Beneficial,
        16262179,
        EffectKind::Saturation,
        &[],
    ),
    // 23 glowing
    effect(
        "minecraft:glowing",
        23,
        EffectCategory::Neutral,
        9740385,
        EffectKind::Passive,
        &[],
    ),
    // 24 levitation
    effect(
        "minecraft:levitation",
        24,
        EffectCategory::Harmful,
        13565951,
        EffectKind::Passive,
        &[],
    ),
    // 25 luck
    effect(
        "minecraft:luck",
        25,
        EffectCategory::Beneficial,
        5882118,
        EffectKind::Passive,
        MOD_LUCK,
    ),
    // 26 unluck
    effect(
        "minecraft:unluck",
        26,
        EffectCategory::Harmful,
        12624973,
        EffectKind::Passive,
        MOD_UNLUCK,
    ),
    // 27 slow_falling
    effect(
        "minecraft:slow_falling",
        27,
        EffectCategory::Beneficial,
        15978425,
        EffectKind::Passive,
        &[],
    ),
    // 28 conduit_power
    effect(
        "minecraft:conduit_power",
        28,
        EffectCategory::Beneficial,
        1950417,
        EffectKind::Passive,
        &[],
    ),
    // 29 dolphins_grace
    effect(
        "minecraft:dolphins_grace",
        29,
        EffectCategory::Beneficial,
        8954814,
        EffectKind::Passive,
        &[],
    ),
    // 30 bad_omen (BadOmenMobEffect — village conversion is world logic)
    effect(
        "minecraft:bad_omen",
        30,
        EffectCategory::Neutral,
        745784,
        EffectKind::Passive,
        &[],
    ),
    // 31 hero_of_the_village
    effect(
        "minecraft:hero_of_the_village",
        31,
        EffectCategory::Beneficial,
        4521796,
        EffectKind::Passive,
        &[],
    ),
    // 32 darkness (blend 22/22/22, DARKNESS_EFFECT_FACTOR_PADDING_DURATION_TICKS=22)
    blended(
        "minecraft:darkness",
        32,
        EffectCategory::Harmful,
        2696993,
        EffectKind::Passive,
        &[],
        22,
        22,
        22,
    ),
    // 33 trial_omen
    effect(
        "minecraft:trial_omen",
        33,
        EffectCategory::Neutral,
        1484454,
        EffectKind::Passive,
        &[],
    ),
    // 34 raid_omen
    effect(
        "minecraft:raid_omen",
        34,
        EffectCategory::Neutral,
        14565464,
        EffectKind::RaidOmen,
        &[],
    ),
    // 35 wind_charged
    effect(
        "minecraft:wind_charged",
        35,
        EffectCategory::Harmful,
        12438015,
        EffectKind::Passive,
        &[],
    ),
    // 36 weaving (WindChargedMobEffect/WeavingMobEffect spawn hooks are world logic)
    effect(
        "minecraft:weaving",
        36,
        EffectCategory::Harmful,
        7891290,
        EffectKind::Passive,
        &[],
    ),
    // 37 oozing
    effect(
        "minecraft:oozing",
        37,
        EffectCategory::Harmful,
        10092451,
        EffectKind::Passive,
        &[],
    ),
    // 38 infested
    effect(
        "minecraft:infested",
        38,
        EffectCategory::Harmful,
        9214860,
        EffectKind::Passive,
        &[],
    ),
    // 39 breath_of_the_nautilus
    effect(
        "minecraft:breath_of_the_nautilus",
        39,
        EffectCategory::Beneficial,
        65518,
        EffectKind::Passive,
        &[],
    ),
    effect(
        "minecraft:freezing",
        FREEZING,
        EffectCategory::Harmful,
        10415854,
        EffectKind::Freezing,
        &[],
    ),
];

impl MobEffect {
    /// Look up by registry name (with or without the `minecraft:` prefix).
    pub fn from_name(name: &str) -> Option<&'static MobEffect> {
        let name = name.strip_prefix("minecraft:").unwrap_or(name);
        MOB_EFFECTS
            .iter()
            .find(|e| e.name.strip_prefix("minecraft:").unwrap_or(e.name) == name)
    }

    /// `MOB_EFFECTS[id]` — `None` when out of range.
    #[inline]
    pub fn from_id(id: u16) -> Option<&'static MobEffect> {
        MOB_EFFECTS.get(id as usize)
    }

    /// `MobEffect.isInstantaneous()` — only instantaneous effects use
    /// `applyInstantaneousEffect` in potion code paths.
    #[inline]
    pub fn is_instantaneous(&self) -> bool {
        matches!(
            self.kind,
            EffectKind::HealOrHarm { .. } | EffectKind::Saturation
        )
    }

    /// `MobEffect.isBeneficial()`.
    #[inline]
    pub fn is_beneficial(&self) -> bool {
        self.category == EffectCategory::Beneficial
    }

    /// `MobEffect.createModifiers(amplifier, consumer)` — concrete modifiers for
    /// an amplifier (amount scaled by `amplifier + 1`, `MobEffect`).
    pub fn modifiers_for(&self, amplifier: i32) -> impl Iterator<Item = (&'static str, &'static str, f64, AttributeOp)> {
        let scale = (amplifier.clamp(0, 255) + 1) as f64;
        self.modifiers
            .iter()
            .map(move |m| (m.attribute, m.id, m.amount * scale, m.op))
    }
}

/// Convert one mob-effect modifier row into the shared
/// [`crate::attributes::AttributeModifier`] transport (allocates the id —
/// fine outside the tick hot path).
#[inline]
pub fn to_rules_modifier(
    id: &'static str,
    amount: f64,
    op: AttributeOp,
) -> crate::attributes::AttributeModifier {
    crate::attributes::AttributeModifier {
        id: id.to_string(),
        amount,
        operation: to_rules_op(op),
    }
}

/// Narrow an [`AttributeOp`] into the shared [`crate::attributes::ModifierOp`].
#[inline]
pub const fn to_rules_op(op: AttributeOp) -> crate::attributes::ModifierOp {
    match op {
        AttributeOp::AddValue => crate::attributes::ModifierOp::AddValue,
        AttributeOp::AddMultipliedBase => crate::attributes::ModifierOp::AddMultipliedBase,
        AttributeOp::AddMultipliedTotal => crate::attributes::ModifierOp::AddMultipliedTotal,
    }
}

impl MobEffect {
    /// `shouldApplyEffectTickThisTick(tickCount, amplifier)`.
    ///
    /// `tick_count` is `duration` for finite instances and the entity's
    /// `tick_count` for infinite ones (`MobEffectInstance.tickServer`,
    /// `MobEffectInstance`). Java `>>` on `i32` is arithmetic with a
    /// masked count — `50 >> 6` is `50 >> (6 & 31) = 0`, and `interval <= 0`
    /// means "every tick".
    pub fn should_apply_effect_tick_this_tick(&self, tick_count: i32, amplifier: i32) -> bool {
        let amp = amplifier.clamp(0, 255);
        match self.kind {
            EffectKind::Passive => false,
            // `interval > 0 ? tickCount % interval == 0 : true`. Java masks the
            // shift count to 5 bits (`RegenerationMobEffect`,
            // `PoisonMobEffect`), so `50 >> 255` is `50 >> 31 = 0`: every
            // tick. A plain `>>` panics in debug builds for amp >= 32, and the
            // Meetups extra-HP grant applies regeneration at amplifier 255
            // (`ScenarioManager`). `wrapping_shr` masks like Java.
            EffectKind::Regeneration => apply_every(50i32.wrapping_shr(amp as u32), tick_count),
            EffectKind::Poison => apply_every(25i32.wrapping_shr(amp as u32), tick_count),
            EffectKind::Wither => apply_every(40i32.wrapping_shr(amp as u32), tick_count),
            EffectKind::HealOrHarm { .. } | EffectKind::Saturation => tick_count >= 1,
            EffectKind::Hunger | EffectKind::Absorption | EffectKind::Freezing => true,
            EffectKind::RaidOmen => tick_count == 1,
        }
    }
}

#[inline]
fn apply_every(interval: i32, tick_count: i32) -> bool {
    if interval > 0 {
        tick_count % interval == 0
    } else {
        true
    }
}

/// `MobEffectInstance.INFINITE_DURATION`.
pub const INFINITE_DURATION: i32 = -1;
/// `MobEffectInstance.MIN_AMPLIFIER`.
pub const MIN_AMPLIFIER: i32 = 0;
/// `MobEffectInstance.MAX_AMPLIFIER`.
pub const MAX_AMPLIFIER: i32 = 255;

/// Side effect produced by `MobEffectInstance::tick_server` — the caller
/// (entity state) applies it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TickAction {
    /// Heal `amount` hp (regeneration: `mob.heal(1.0)` gated by caller).
    Heal(f32),
    /// Deal `amount` damage of `source` type.
    Damage {
        /// Damage type.
        source: DamageType,
        /// Amount in hp.
        amount: f32,
    },
    /// `player.causeFoodExhaustion(v)` — hunger effect tick.
    Exhaust(f32),
    /// `foodData.eat(nutrition, 1.0)` — saturation effect tick.
    Eat {
        /// Nutrition value.
        nutrition: i32,
    },
}

/// Per-tick outcome of an active effect instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TickOutcome {
    /// Nothing to apply this tick; instance stays alive.
    Alive,
    /// `applyEffectTick` ran: apply `action` to the entity.
    Applied(TickAction),
    /// `applyEffectTick` returned false OR duration reached 0: remove the
    /// instance (after downgrade to the hidden instance if any).
    ///
    /// A tick that both applies and ends carries the action here as
    /// [`TickOutcome::AppliedAndExpire`] instead — vanilla's `tickServer`
    /// runs `applyEffectTick` and *then* `tickDownDuration`, so a
    /// `remainingDuration >= 1` instant effect (duration 1) applies on the
    /// very tick that expires it (`MobEffectInstance`,
    /// `InstantaneousMobEffect.shouldApplyEffectTickThisTick`).
    Expire,
    /// The effect applied its final tick and the instance ends now: apply
    /// `action`, then remove the instance.
    AppliedAndExpire(TickAction),
    /// Duration hit 0 but a hidden lower-level instance took over. The instance stays: `tickServer` returns
    /// `hasRemainingDuration()` (`MobEffectInstance`) and `tickEffects` keeps it, while the
    /// `onEffectUpdated(effect, true)` callback re-applies the attribute modifiers at the new amplifier. The
    /// action of this tick is carried here, because vanilla applies `applyEffectTick` before the downgrade.
    Downgraded(Option<TickAction>),
}

/// One active `MobEffectInstance` (`MobEffectInstance`).
#[derive(Clone, Debug, PartialEq)]
pub struct MobEffectInstance {
    /// Registry id into [`MOB_EFFECTS`].
    pub effect: u16,
    /// Remaining ticks; `-1` = infinite.
    pub duration: i32,
    /// Amplifier 0..=255 (clamped at construction, `MobEffectInstance`).
    pub amplifier: i32,
    /// Ambient (beacon/conduit-style) flag.
    pub ambient: bool,
    /// `visible` (show particles).
    pub visible: bool,
    /// `showIcon` — defaults to `visible` when omitted by codec
    /// (`Details.create`, `MobEffectInstance`).
    pub show_icon: bool,
    /// Hidden lower-level instance chain — a `Vec` used as a vanilla linked
    /// list (`hiddenEffect`). First element = current hidden head.
    pub hidden: Vec<Box<MobEffectInstance>>,
}

impl MobEffectInstance {
    /// `new MobEffectInstance(effect, duration)` — amplifier 0, not ambient,
    /// visible + icon.
    pub fn new(effect: &MobEffect, duration: i32) -> Self {
        MobEffectInstance {
            effect: effect.id,
            duration,
            amplifier: 0,
            ambient: false,
            visible: true,
            show_icon: true,
            hidden: Vec::new(),
        }
    }

    /// `new MobEffectInstance(effect, duration, amplifier, ambient, visible, showIcon)`.
    pub fn with_details(
        effect: &MobEffect,
        duration: i32,
        amplifier: i32,
        ambient: bool,
        visible: bool,
        show_icon: bool,
    ) -> Self {
        MobEffectInstance {
            effect: effect.id,
            duration,
            amplifier: amplifier.clamp(MIN_AMPLIFIER, MAX_AMPLIFIER),
            ambient,
            visible,
            show_icon,
            hidden: Vec::new(),
        }
    }

    /// The effect definition.
    #[inline]
    pub fn effect_data(&self) -> &'static MobEffect {
        &MOB_EFFECTS[self.effect as usize]
    }

    /// `MobEffectInstance.isInfiniteDuration()`.
    #[inline]
    pub fn is_infinite(&self) -> bool {
        self.duration == INFINITE_DURATION
    }

    /// `MobEffectInstance.endsWithin(ticks)`.
    #[inline]
    pub fn ends_within(&self, ticks: i32) -> bool {
        !self.is_infinite() && self.duration <= ticks
    }

    /// `MobEffectInstance.withScaledDuration(scale)` — a copy whose duration is
    /// `max(floor(d * scale), 1)` (skips infinite/0; `MobEffectInstance`). The copy is
    /// `new MobEffectInstance(this)`, which takes the details only, so the hidden chain is dropped.
    pub fn with_scaled_duration(&self, scale: f32) -> Self {
        let mut copy = self.clone();
        copy.hidden = Vec::new();
        if !copy.is_infinite() && copy.duration != 0 {
            copy.duration = ((copy.duration as f32 * scale).floor() as i32).max(1);
        }
        copy
    }

    /// `isShorterDurationThan(other)` (`MobEffectInstance`).
    fn is_shorter_duration_than(&self, other: &MobEffectInstance) -> bool {
        !self.is_infinite() && (self.duration < other.duration || other.is_infinite())
    }

    /// `MobEffectInstance.update(takeOver)` (`MobEffectInstance`).
    ///
    /// `take_over` must have the same `effect` as `self`. Returns whether the
    /// visible instance changed (→ `onEffectUpdated` / resync).
    pub fn update(&mut self, take_over: &MobEffectInstance) -> bool {
        let mut changed = false;
        if take_over.amplifier > self.amplifier {
            if take_over.is_shorter_duration_than(self) {
                // `hiddenEffect = new MobEffectInstance(this)` — copies the
                // *details* only (`setDetailsFrom` never copies the hidden
                // link); then `hiddenEffect.hiddenEffect = prevHiddenEffect`
                // pushes the old chain behind it.
                let head = Box::new(MobEffectInstance {
                    effect: self.effect,
                    duration: self.duration,
                    amplifier: self.amplifier,
                    ambient: self.ambient,
                    visible: self.visible,
                    show_icon: self.show_icon,
                    hidden: std::mem::take(&mut self.hidden),
                });
                self.hidden = vec![head];
            }
            self.amplifier = take_over.amplifier;
            self.duration = take_over.duration;
            changed = true;
        } else if self.is_shorter_duration_than(take_over) {
            if take_over.amplifier == self.amplifier {
                self.duration = take_over.duration;
                changed = true;
            } else {
                // Lower amplifier, longer duration: merge into the hidden
                // chain (`hiddenEffect == null ? new(takeOver) : .update`).
                let copy = Box::new(MobEffectInstance {
                    effect: take_over.effect,
                    duration: take_over.duration,
                    amplifier: take_over.amplifier,
                    ambient: take_over.ambient,
                    visible: take_over.visible,
                    show_icon: take_over.show_icon,
                    hidden: Vec::new(),
                });
                match self.hidden.first_mut() {
                    None => self.hidden.push(copy),
                    Some(head) => {
                        head.update(&copy);
                    }
                }
            }
        }

        if (!take_over.ambient && self.ambient) || changed {
            self.ambient = take_over.ambient;
            changed = true;
        }
        if take_over.visible != self.visible {
            self.visible = take_over.visible;
            changed = true;
        }
        if take_over.show_icon != self.show_icon {
            self.show_icon = take_over.show_icon;
            changed = true;
        }
        changed
    }

    /// `hasRemainingDuration` (`MobEffectInstance`).
    #[inline]
    fn has_remaining_duration(&self) -> bool {
        self.is_infinite() || self.duration > 0
    }

    /// `tickDownDuration` (`MobEffectInstance`) — decrements every
    /// hidden instance too; skips `-1` and `0` (`mapDuration` rule).
    fn tick_down_duration(&mut self) {
        for hidden in &mut self.hidden {
            hidden.tick_down_duration();
        }
        if !self.is_infinite() && self.duration != 0 {
            self.duration -= 1;
        }
    }

    /// `downgradeToHiddenEffect` (`MobEffectInstance`) — copies the
    /// hidden head's details into `self` when this duration hits 0.
    fn downgrade_to_hidden_effect(&mut self) -> bool {
        if self.duration == 0 {
            if !self.hidden.is_empty() {
                let head = self.hidden.remove(0);
                // `setDetailsFrom(hiddenEffect)` + `hiddenEffect =
                // hiddenEffect.hiddenEffect` (`MobEffectInstance`).
                self.duration = head.duration;
                self.amplifier = head.amplifier;
                self.ambient = head.ambient;
                self.visible = head.visible;
                self.show_icon = head.show_icon;
                self.hidden = head.hidden;
                return true;
            }
        }
        false
    }

    /// `MobEffectInstance.tickServer` (`MobEffectInstance`) reduced
    /// to a pure decision: `ctx` carries entity state the effect applies onto.
    ///
    /// Apply happens *before* the decrement; an apply returning false ends the
    /// effect (vanilla removes it via `LivingEntity.tickEffects`).
    pub fn tick_server(&mut self, ctx: &EffectTickCtx) -> (TickOutcome, bool) {
        if !self.has_remaining_duration() {
            return (TickOutcome::Expire, false);
        }
        let data = self.effect_data();
        let tick_count = if self.is_infinite() {
            ctx.entity_tick_count
        } else {
            self.duration
        };
        // `applyEffectTick` returning `false` ends the effect before any
        // duration decrement (`MobEffectInstance`).
        let mut action = None;
        let mut expired = false;
        if data.should_apply_effect_tick_this_tick(tick_count, self.amplifier) {
            match apply_effect_tick(data, self.amplifier, ctx) {
                None => expired = true,
                Some(a) => action = a,
            }
        }
        if expired {
            return (TickOutcome::Expire, false);
        }
        self.tick_down_duration();
        if self.downgrade_to_hidden_effect() && self.has_remaining_duration() {
            // `onEffectUpdate.run()` then `return hasRemainingDuration()` (`MobEffectInstance`).
            return (TickOutcome::Downgraded(action), true);
        }
        if !self.has_remaining_duration() {
            // `tickServer` applies first and only then decides the instance
            // ended, so a final-tick action is NOT dropped.
            match action {
                Some(a) => (TickOutcome::AppliedAndExpire(a), true),
                None => (TickOutcome::Expire, false),
            }
        } else if let Some(a) = action {
            (TickOutcome::Applied(a), true)
        } else {
            (TickOutcome::Alive, false)
        }
    }
}

/// Entity state needed by `applyEffectTick` — filled by the caller each tick.
#[derive(Clone, Copy, Debug)]
pub struct EffectTickCtx {
    /// Entity age in ticks (used for infinite-duration effects).
    pub entity_tick_count: i32,
    /// `mob.getHealth()`.
    pub health: f32,
    /// `mob.getMaxHealth()`.
    pub max_health: f32,
    /// `mob.getAbsorptionAmount()`.
    pub absorption: f32,
    /// `mob.isInvertedHealAndHarm()` — `entity_type ∈ #inverted_healing_and_harm`.
    pub inverted_heal_and_harm: bool,
    /// Whether the entity is a player (hunger/saturation effects apply only to
    /// players, `HungerMobEffect`/`SaturationMobEffect`).
    pub is_player: bool,
    /// `ServerPlayer.getRaidOmenPosition() != null` — gates the raid-omen
    /// expiry path (`RaidOmenMobEffect.applyEffectTick`).
    pub has_raid_omen_position: bool,
    /// `mob.isSpectator()`.
    pub is_spectator: bool,
}

/// `MobEffect.applyEffectTick(serverLevel, mob, amplifier)` → `false` means
/// remove the effect. Returns `Some(Some(action))` when an action was produced,
/// `Some(None)` when the tick applied but produced no action (e.g. regen while
/// full health still counts as applied → continue), `None` when the effect
/// returned false (expire).
fn apply_effect_tick(
    effect: &MobEffect,
    amplifier: i32,
    ctx: &EffectTickCtx,
) -> Option<Option<TickAction>> {
    match effect.kind {
        EffectKind::Passive | EffectKind::Freezing => Some(None),
        EffectKind::Regeneration => {
            if ctx.health < ctx.max_health {
                Some(Some(TickAction::Heal(1.0)))
            } else {
                Some(None)
            }
        }
        EffectKind::Poison => {
            if ctx.health > 1.0 {
                Some(Some(TickAction::Damage {
                    source: DamageType::Magic,
                    amount: 1.0,
                }))
            } else {
                Some(None)
            }
        }
        EffectKind::Wither => Some(Some(TickAction::Damage {
            source: DamageType::Wither,
            amount: 1.0,
        })),
        EffectKind::HealOrHarm { harm } => {
            // HealOrHarmMobEffect.applyEffectTick — Java `4 << amp` /
            // `6 << amp` with `<<` masking to 31 bits: `i32.wrapping_shl`.
            let shifted = |base: i32| base.wrapping_shl(amplifier as u32);
            if harm == ctx.inverted_heal_and_harm {
                Some(Some(TickAction::Heal(shifted(4).max(0) as f32)))
            } else {
                Some(Some(TickAction::Damage {
                    source: DamageType::Magic,
                    amount: shifted(6).max(0) as f32,
                }))
            }
        }
        EffectKind::Hunger => {
            if ctx.is_player {
                Some(Some(TickAction::Exhaust(0.005 * (amplifier + 1) as f32)))
            } else {
                Some(None)
            }
        }
        EffectKind::Saturation => {
            if ctx.is_player {
                Some(Some(TickAction::Eat {
                    nutrition: amplifier + 1,
                }))
            } else {
                Some(None)
            }
        }
        EffectKind::Absorption => {
            // `return mob.getAbsorptionAmount() > 0.0F` — false ends the effect.
            if ctx.absorption > 0.0 {
                Some(None)
            } else {
                None
            }
        }
        EffectKind::RaidOmen => {
            // `RaidOmenMobEffect.applyEffectTick` — creates the raid (the
            // caller sees `TickOutcome::Expire` and uses
            // `ctx.has_raid_omen_position`) only for a non-spectator player
            // with a stored omen position.
            if ctx.is_player && !ctx.is_spectator && ctx.has_raid_omen_position {
                None
            } else {
                Some(None)
            }
        }
    }
}

/// `HealOrHarmMobEffect.applyInstantaneousEffect`
/// (`HealOrHarmMobEffect`) — the path used by splash/drink/lingering
/// potions. `scale` is distance falloff.
///
/// Returns `(heal_amount, damage_amount, indirect)` — the caller picks
/// `mob.heal` or `hurtServer(magic|indirectMagic)`.
pub fn apply_instantenous_effect(
    effect: &MobEffect,
    amplifier: i32,
    scale: f64,
    inverted_heal_and_harm: bool,
    has_source: bool,
) -> InstantOutcome {
    match effect.kind {
        EffectKind::HealOrHarm { harm } if harm == inverted_heal_and_harm => {
            let amount = (scale * f64::from(4i32.wrapping_shl(amplifier as u32)) + 0.5) as i32;
            InstantOutcome::Heal(amount)
        }
        EffectKind::HealOrHarm { .. } => {
            let amount = (scale * f64::from(6i32.wrapping_shl(amplifier as u32)) + 0.5) as i32;
            if has_source {
                InstantOutcome::DamageIndirect(amount)
            } else {
                InstantOutcome::Damage(amount)
            }
        }
        // `SaturationMobEffect` instant applies through `applyEffectTick`
        // (`MobEffect.applyInstantaneousEffect` base delegates to it when the
        // instance is ambient or `shouldApplyEffectTickThisTick` passes — the
        // saturation override always returns true for non-spectator players).
        EffectKind::Saturation => InstantOutcome::Eat(amplifier + 1),
        _ => InstantOutcome::Nothing,
    }
}

/// Result of an instant application.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InstantOutcome {
    /// `mob.heal(n)`.
    Heal(i32),
    /// `mob.hurtServer(magic(), n)` — no attacker.
    Damage(i32),
    /// `mob.hurtServer(indirectMagic(source, owner), n)` — thrown potion.
    DamageIndirect(i32),
    /// `foodData.eat(n, 1.0)` — saturation instant.
    Eat(i32),
    /// Effect isn't instant / no-op.
    Nothing,
}


/// `MobEffect.onEffectStarted` for absorption — the only effect with a
/// non-empty `onEffectStarted` that matters to combat (`AbsorptionMobEffect`).
/// Returns the new absorption amount to set on the entity.
pub fn absorption_on_effect_started(current: f32, amplifier: i32) -> f32 {
    current.max(4.0 * (amplifier + 1) as f32)
}

/// Compact, zero-allocation-when-empty ordered map of active mob effects
/// (`u16 -> MobEffectInstance`), preserving ascending `u16` iteration order.
///
/// Bit `id` (`0..63`) tracks presence of vanilla effect IDs in one CPU cycle;
/// bit `63` marks whether any entry with `id >= 63` is present.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EffectMap {
    mask: u64,
    entries: Vec<(u16, MobEffectInstance)>,
}

impl EffectMap {
    const OVERFLOW_BIT: u64 = 1u64 << 63;

    #[inline(always)]
    const fn bit_for(id: u16) -> u64 {
        if id < 63 {
            1u64 << id
        } else {
            Self::OVERFLOW_BIT
        }
    }

    #[inline(always)]
    pub const fn new() -> Self {
        Self {
            mask: 0,
            entries: Vec::new(),
        }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.mask == 0
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.mask = 0;
        self.entries.clear();
    }

    #[inline(always)]
    pub fn contains_key(&self, id: &u16) -> bool {
        let id = *id;
        let bit = Self::bit_for(id);
        if (self.mask & bit) == 0 {
            return false;
        }
        if id < 63 {
            true
        } else {
            self.entries.binary_search_by_key(&id, |&(k, _)| k).is_ok()
        }
    }

    #[inline]
    pub fn get(&self, id: &u16) -> Option<&MobEffectInstance> {
        let id = *id;
        if (self.mask & Self::bit_for(id)) == 0 {
            return None;
        }
        for &(k, ref v) in &self.entries {
            if k == id {
                return Some(v);
            }
            if k > id {
                break;
            }
        }
        None
    }

    #[inline]
    pub fn get_mut(&mut self, id: &u16) -> Option<&mut MobEffectInstance> {
        let id = *id;
        if (self.mask & Self::bit_for(id)) == 0 {
            return None;
        }
        for &mut (k, ref mut v) in &mut self.entries {
            if k == id {
                return Some(v);
            }
            if k > id {
                break;
            }
        }
        None
    }

    pub fn insert(&mut self, id: u16, value: MobEffectInstance) -> Option<MobEffectInstance> {
        self.mask |= Self::bit_for(id);
        match self.entries.binary_search_by_key(&id, |&(k, _)| k) {
            Ok(pos) => Some(std::mem::replace(&mut self.entries[pos].1, value)),
            Err(pos) => {
                self.entries.insert(pos, (id, value));
                None
            }
        }
    }

    pub fn remove(&mut self, id: &u16) -> Option<MobEffectInstance> {
        let id = *id;
        let bit = Self::bit_for(id);
        if (self.mask & bit) == 0 {
            return None;
        }
        let pos = self.entries.binary_search_by_key(&id, |&(k, _)| k).ok()?;
        let (_, removed) = self.entries.remove(pos);
        if id < 63 {
            self.mask &= !bit;
        } else if !self.entries.iter().any(|&(k, _)| k >= 63) {
            self.mask &= !Self::OVERFLOW_BIT;
        }
        Some(removed)
    }

    pub fn retain(&mut self, mut f: impl FnMut(&u16, &mut MobEffectInstance) -> bool) {
        if self.mask == 0 {
            return;
        }
        let mut new_mask = 0u64;
        self.entries.retain_mut(|(k, v)| {
            if f(k, v) {
                new_mask |= Self::bit_for(*k);
                true
            } else {
                false
            }
        });
        self.mask = new_mask;
    }

    #[inline]
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &u16> + ExactSizeIterator {
        self.entries.iter().map(|(k, _)| k)
    }

    #[inline]
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &MobEffectInstance> + ExactSizeIterator {
        self.entries.iter().map(|(_, v)| v)
    }

    #[inline]
    pub fn values_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = &mut MobEffectInstance> + ExactSizeIterator {
        self.entries.iter_mut().map(|(_, v)| v)
    }

    #[inline]
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&u16, &MobEffectInstance)> + ExactSizeIterator {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    #[inline]
    pub fn iter_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = (&u16, &mut MobEffectInstance)> + ExactSizeIterator {
        self.entries.iter_mut().map(|(k, v)| (&*k, v))
    }
}

impl IntoIterator for EffectMap {
    type Item = (u16, MobEffectInstance);
    type IntoIter = std::vec::IntoIter<(u16, MobEffectInstance)>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a EffectMap {
    type Item = (&'a u16, &'a MobEffectInstance);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (u16, MobEffectInstance)>,
        fn(&'a (u16, MobEffectInstance)) -> (&'a u16, &'a MobEffectInstance),
    >;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        fn split(pair: &(u16, MobEffectInstance)) -> (&u16, &MobEffectInstance) {
            (&pair.0, &pair.1)
        }
        self.entries.iter().map(split as fn(&'a (u16, MobEffectInstance)) -> (&'a u16, &'a MobEffectInstance))
    }
}

impl<'a> IntoIterator for &'a mut EffectMap {
    type Item = (&'a u16, &'a mut MobEffectInstance);
    type IntoIter = std::iter::Map<
        std::slice::IterMut<'a, (u16, MobEffectInstance)>,
        fn(&'a mut (u16, MobEffectInstance)) -> (&'a u16, &'a mut MobEffectInstance),
    >;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        fn split_mut(pair: &mut (u16, MobEffectInstance)) -> (&u16, &mut MobEffectInstance) {
            (&pair.0, &mut pair.1)
        }
        self.entries.iter_mut().map(split_mut as fn(&'a mut (u16, MobEffectInstance)) -> (&'a u16, &'a mut MobEffectInstance))
    }
}

impl std::ops::Index<&u16> for EffectMap {
    type Output = MobEffectInstance;

    #[inline]
    fn index(&self, key: &u16) -> &Self::Output {
        self.get(key).expect("no entry found for key")
    }
}

impl FromIterator<(u16, MobEffectInstance)> for EffectMap {
    fn from_iter<T: IntoIterator<Item = (u16, MobEffectInstance)>>(iter: T) -> Self {
        let mut map = Self::new();
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

/// `LivingEntity.addEffect` merge decision (`LivingEntity`):
/// insert or update `instance` inside `map`.
///
/// Returns `true` if the effective (visible) instance changed → the caller
/// must resync (packets + attribute modifiers).
pub fn add_effect(
    map: &mut EffectMap,
    new_effect: MobEffectInstance,
    can_be_affected: bool,
) -> bool {
    if !can_be_affected {
        return false;
    }
    match map.get_mut(&new_effect.effect) {
        None => {
            map.insert(new_effect.effect, new_effect);
            true
        }
        Some(existing) => existing.update(&new_effect),
    }
}

/// `LivingEntity.canBeAffected` (`LivingEntity`) — the
/// entity-type-tag gates.
pub fn can_be_affected(entity_type: EntityType, new_effect: &MobEffectInstance) -> bool {
    // Immunities overlap: test only the tag for the incoming effect.
    let tag = match new_effect.effect {
        9 => "immune_to_regeneration",
        18 => "immune_to_poison",
        37 => "immune_to_oozing",
        38 => "immune_to_infested",
        FREEZING => "immune_to_freezing",
        _ => return true,
    };
    !tags::contains("minecraft:entity_type", tag, entity_type.0)
}

/// `LivingEntity.isInvertedHealAndHarm` (`LivingEntity`).
pub fn is_inverted_heal_and_harm(entity_type: EntityType) -> bool {
    tags::contains(
        "minecraft:entity_type",
        "inverted_healing_and_harm",
        entity_type.0,
    )
}

// ---------------------------------------------------------------------------
// Resistance / invisibility / jump helpers (LivingEntity in-line formulas)
// ---------------------------------------------------------------------------

/// `LivingEntity.actuallyHurt` resistance block
/// (`LivingEntity`): `damage * max(25 - 5*(amp+1), 0) / 25`.
/// `amplifier` is the entity's resistance amplifier; `bypasses` mirrors the
/// `!BYPASSES_RESISTANCE && !BYPASSES_EFFECTS` source check the caller does.
pub fn damage_after_resistance(damage: f32, amplifier: Option<i32>, bypasses: bool) -> f32 {
    match (amplifier, bypasses) {
        (Some(amp), false) => {
            let absorb = (amp + 1) as f32 * 5.0;
            let mul = (25.0 - absorb).max(0.0) / 25.0;
            damage * mul
        }
        _ => damage,
    }
}

/// `LivingEntity.getVisibilityPercent` (`LivingEntity`, 26.3). `armor_cover` is
/// `getArmorCoverPercentage`; the invisibility factor uses `max(cover, 0.1)`.
pub fn visibility_percent(is_discrete: bool, is_invisible: bool, armor_cover: f32) -> f64 {
    let mut pct = 1.0f64;
    if is_discrete {
        pct *= 0.8;
    }
    if is_invisible {
        let cover = if armor_cover < 0.1 { 0.1 } else { armor_cover };
        pct *= 0.7 * cover as f64;
    }
    pct
}

/// `LivingEntity.getJumpBoostPower` (`LivingEntity`) —
/// `0.1 * (amplifier+1)` added to jump velocity.
pub fn jump_boost_power(amplifier: Option<i32>) -> f32 {
    amplifier.map_or(0.0, |a| 0.1 * (a + 1) as f32)
}

/// `LivingEntity.getEffectiveGravity` slow-falling cap
/// (`LivingEntity`): `min(gravity, 0.01)` while falling.
pub fn effective_gravity(gravity: f64, falling: bool, has_slow_falling: bool) -> f64 {
    if falling && has_slow_falling {
        gravity.min(0.01)
    } else {
        gravity
    }
}

/// `LivingEntity.travel` levitation accel (`LivingEntity`):
/// `dy += (0.05*(amp+1) - dy) * 0.2`.
pub fn levitation_delta_y(current_dy: f64, amplifier: i32) -> f64 {
    current_dy + (0.05 * (amplifier + 1) as f64 - current_dy) * 0.2
}

/// `MobEffectUtil.hasWaterBreathing` (`MobEffectUtil`).
pub fn has_water_breathing(has_water_breathing_effect: bool, has_conduit: bool, has_nautilus: bool) -> bool {
    has_water_breathing_effect || has_conduit || has_nautilus
}

/// `MobEffectUtil.shouldEffectsRefillAirsupply` (`MobEffectUtil`).
pub fn should_effects_refill_air(has_nautilus: bool, has_water_breathing: bool, has_conduit: bool) -> bool {
    !has_nautilus || has_water_breathing || has_conduit
}

/// `MobEffectUtil.hasDigSpeed` / `getDigSpeedAmplification`
/// (`MobEffectUtil`).
pub fn dig_speed_amplifier(haste: Option<i32>, conduit: Option<i32>) -> i32 {
    haste.unwrap_or(0).max(conduit.unwrap_or(0))
}

/// `LivingEntity.areAllEffectsAmbient` (`LivingEntity`).
pub fn all_effects_ambient<'a>(mut effects: impl Iterator<Item = &'a MobEffectInstance>) -> bool {
    effects.all(|e| !e.visible || e.ambient)
}

/// `PotionContents.getColorOptional` (`PotionContents`): the visible effects' colours
/// averaged with weight `amplifier + 1`, as an opaque ARGB int. `None` when no visible effect has
/// weight (`totalWeight == 0`).
pub fn color_optional<'a>(effects: impl IntoIterator<Item = &'a MobEffectInstance>) -> Option<i32> {
    let (mut red, mut green, mut blue, mut total) = (0i32, 0i32, 0i32, 0i32);
    for effect in effects.into_iter().filter(|e| e.visible) {
        let color = effect.effect_data().color;
        let weight = effect.amplifier + 1;
        red += weight * ((color >> 16) & 0xFF) as i32;
        green += weight * ((color >> 8) & 0xFF) as i32;
        blue += weight * (color & 0xFF) as i32;
        total += weight;
    }
    if total == 0 {
        return None;
    }
    let (r, g, b) = (red / total, green / total, blue / total);
    Some((0xFF00_0000u32 | (r as u32) << 16 | (g as u32) << 8 | b as u32) as i32)
}

/// `MobEffectInstance.compareTo` sort key — for packet ordering / tab-complete
/// displays (`MobEffectInstance`). Returns a `PartialOrd` chain
/// collapsing to `Equal` via tuples — matches vanilla's ComparisonChain.
pub fn compare(a: &MobEffectInstance, b: &MobEffectInstance) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let cutoff = 32147;
    let compare_false_first = |x: bool, y: bool| x.cmp(&y); // false < true
    let branch_small = a.duration <= cutoff || b.duration <= cutoff;
    let both_ambient = a.ambient && b.ambient;
    if branch_small && !both_ambient {
        compare_false_first(a.ambient, b.ambient)
            .then_with(|| compare_false_first(a.is_infinite(), b.is_infinite()))
            .then_with(|| a.duration.cmp(&b.duration))
            .then_with(|| {
                a.effect_data()
                    .color
                    .cmp(&b.effect_data().color)
            })
    } else {
        compare_false_first(a.ambient, b.ambient)
            .then_with(|| a.effect_data().color.cmp(&b.effect_data().color))
            .then(Ordering::Equal)
    }
}

/// `MobEffectInstance` parse from the SNBT form used in `on_consume_effects`
/// (`Details` codec, `MobEffectInstance`). Keys: `id`,
/// `amplifier` (u8, default 0), `duration` (int, default 0), `ambient`,
/// `show_particles` (default true), `show_icon` (default `show_particles`),
/// `hidden_effect` (recursive Details — same fields minus `id`).
pub fn parse_instance(tag: &mc_nbt::Tag) -> Option<MobEffectInstance> {
    let c = tag.as_compound()?;
    let id_name = c.get_str("id")?;
    let effect = MobEffect::from_name(id_name)?;
    let mut inst = parse_details(c, effect.id)?;
    inst.hidden = parse_hidden(c.get("hidden_effect"), effect.id);
    Some(inst)
}

fn parse_details(c: &mc_nbt::Compound, effect_id: u16) -> Option<MobEffectInstance> {
    let amplifier = match c.get("amplifier") {
        // NBT's byte is signed; the effect codec uses the full unsigned range.
        Some(mc_nbt::Tag::Byte(b)) => i32::from(*b as u8),
        value => value.and_then(|t| t.as_f64()).unwrap_or(0.0) as i32,
    };
    let duration = c.get("duration").and_then(|t| t.as_f64()).unwrap_or(0.0) as i32;
    let ambient = c.get_bool("ambient").unwrap_or(false);
    // Older engine saves wrote the instance field name instead of the codec key.
    let show_particles = c.get_bool("show_particles").or_else(|| c.get_bool("visible")).unwrap_or(true);
    let show_icon = c
        .get("show_icon")
        .and_then(|t| t.as_f64().map(|v| v != 0.0).or_else(|| t.as_str().map(|s| s == "true")))
        .unwrap_or(show_particles);
    Some(MobEffectInstance {
        effect: effect_id,
        duration,
        amplifier: amplifier.clamp(MIN_AMPLIFIER, MAX_AMPLIFIER),
        ambient,
        visible: show_particles,
        show_icon,
        hidden: Vec::new(),
    })
}

fn parse_hidden(tag: Option<&mc_nbt::Tag>, effect_id: u16) -> Vec<Box<MobEffectInstance>> {
    match tag.and_then(|t| t.as_compound()) {
        None => Vec::new(),
        Some(c) => {
            let mut inner = parse_details(c, effect_id).unwrap_or(MobEffectInstance {
                effect: effect_id,
                duration: 0,
                amplifier: 0,
                ambient: false,
                visible: true,
                show_icon: true,
                hidden: Vec::new(),
            });
            inner.hidden = parse_hidden(c.get("hidden_effect"), effect_id);
            vec![Box::new(inner)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(name: &str, duration: i32, amplifier: i32) -> MobEffectInstance {
        MobEffectInstance::with_details(
            MobEffect::from_name(name).unwrap(),
            duration,
            amplifier,
            false,
            true,
            true,
        )
    }

    #[test]
    fn registry_ids_match_report() {
        // generated/reports/registries.json `minecraft:mob_effect` entries.
        assert_eq!(MobEffect::from_name("speed").unwrap().id, 0);
        assert_eq!(MobEffect::from_name("slowness").unwrap().id, 1);
        assert_eq!(MobEffect::from_name("haste").unwrap().id, 2);
        assert_eq!(MobEffect::from_name("mining_fatigue").unwrap().id, 3);
        assert_eq!(MobEffect::from_name("strength").unwrap().id, 4);
        assert_eq!(MobEffect::from_name("instant_health").unwrap().id, 5);
        assert_eq!(MobEffect::from_name("instant_damage").unwrap().id, 6);
        assert_eq!(MobEffect::from_name("jump_boost").unwrap().id, 7);
        assert_eq!(MobEffect::from_name("nausea").unwrap().id, 8);
        assert_eq!(MobEffect::from_name("regeneration").unwrap().id, 9);
        assert_eq!(MobEffect::from_name("resistance").unwrap().id, 10);
        assert_eq!(MobEffect::from_name("fire_resistance").unwrap().id, 11);
        assert_eq!(MobEffect::from_name("water_breathing").unwrap().id, 12);
        assert_eq!(MobEffect::from_name("invisibility").unwrap().id, 13);
        assert_eq!(MobEffect::from_name("blindness").unwrap().id, 14);
        assert_eq!(MobEffect::from_name("night_vision").unwrap().id, 15);
        assert_eq!(MobEffect::from_name("hunger").unwrap().id, 16);
        assert_eq!(MobEffect::from_name("weakness").unwrap().id, 17);
        assert_eq!(MobEffect::from_name("poison").unwrap().id, 18);
        assert_eq!(MobEffect::from_name("wither").unwrap().id, 19);
        assert_eq!(MobEffect::from_name("health_boost").unwrap().id, 20);
        assert_eq!(MobEffect::from_name("absorption").unwrap().id, 21);
        assert_eq!(MobEffect::from_name("saturation").unwrap().id, 22);
        assert_eq!(MobEffect::from_name("glowing").unwrap().id, 23);
        assert_eq!(MobEffect::from_name("levitation").unwrap().id, 24);
        assert_eq!(MobEffect::from_name("luck").unwrap().id, 25);
        assert_eq!(MobEffect::from_name("unluck").unwrap().id, 26);
        assert_eq!(MobEffect::from_name("slow_falling").unwrap().id, 27);
        assert_eq!(MobEffect::from_name("conduit_power").unwrap().id, 28);
        assert_eq!(MobEffect::from_name("dolphins_grace").unwrap().id, 29);
        assert_eq!(MobEffect::from_name("bad_omen").unwrap().id, 30);
        assert_eq!(MobEffect::from_name("hero_of_the_village").unwrap().id, 31);
        assert_eq!(MobEffect::from_name("darkness").unwrap().id, 32);
        assert_eq!(MobEffect::from_name("trial_omen").unwrap().id, 33);
        assert_eq!(MobEffect::from_name("raid_omen").unwrap().id, 34);
        assert_eq!(MobEffect::from_name("wind_charged").unwrap().id, 35);
        assert_eq!(MobEffect::from_name("weaving").unwrap().id, 36);
        assert_eq!(MobEffect::from_name("oozing").unwrap().id, 37);
        assert_eq!(MobEffect::from_name("infested").unwrap().id, 38);
        assert_eq!(MobEffect::from_name("breath_of_the_nautilus").unwrap().id, 39);
        assert_eq!(MobEffect::from_name("freezing").unwrap().id, 40);
    }

    #[test]
    fn intervals() {
        let regen = MobEffect::from_name("regeneration").unwrap();
        assert!(regen.should_apply_effect_tick_this_tick(50, 0));
        assert!(!regen.should_apply_effect_tick_this_tick(49, 0));
        assert!(regen.should_apply_effect_tick_this_tick(25, 1)); // 50>>1=25
        assert!(!regen.should_apply_effect_tick_this_tick(13, 1)); // 13 % 25 != 0
        assert!(regen.should_apply_effect_tick_this_tick(1, 6)); // 50>>6=0 -> every tick
        assert!(regen.should_apply_effect_tick_this_tick(13, 255)); // 50>>255=50>>31=0 -> every tick (extra_hp)
        let poison = MobEffect::from_name("poison").unwrap();
        assert!(poison.should_apply_effect_tick_this_tick(25, 0));
        assert!(!poison.should_apply_effect_tick_this_tick(24, 0));
        assert!(poison.should_apply_effect_tick_this_tick(1, 5)); // 25>>5=0
        let wither = MobEffect::from_name("wither").unwrap();
        assert!(wither.should_apply_effect_tick_this_tick(40, 0));
        assert!(wither.should_apply_effect_tick_this_tick(1, 6)); // 40>>6=0
        // Java masks the shift count to 5 bits: 50 >> 32 = 50 >> 0 = 50, and
        // 50 >> 255 = 50 >> 31 = 0 (no panic on the debug build).
        assert!(!regen.should_apply_effect_tick_this_tick(1, 32));
        assert!(regen.should_apply_effect_tick_this_tick(50, 32));
        assert!(regen.should_apply_effect_tick_this_tick(1, 255));
        assert!(poison.should_apply_effect_tick_this_tick(25, 32)); // 25>>(32&31)=25
        assert!(!poison.should_apply_effect_tick_this_tick(1, 32));
        let heal = MobEffect::from_name("instant_health").unwrap();
        assert!(heal.should_apply_effect_tick_this_tick(1, 0));
        assert!(!heal.should_apply_effect_tick_this_tick(0, 0));
    }

    #[test]
    fn infinite_regen_cadence_follows_entity_age() {
        // MobEffectInstance.tickServer (MobEffectInstance): an infinite
        // effect ticks on `target.tickCount`, the entity's own age, not the
        // server clock. Regeneration amp 0 applies at ages 0, 50, 100 whatever
        // the global tick is, and each applied tick heals 1.0 (`:Heal(1.0)`).
        let mut regen = inst("regeneration", -1, 0);
        let mut heals = Vec::new();
        for age in 0..=120 {
            let ctx = EffectTickCtx {
                entity_tick_count: age,
                health: 10.0,
                max_health: 20.0,
                absorption: 0.0,
                inverted_heal_and_harm: false,
                is_player: true,
                has_raid_omen_position: false,
                is_spectator: false,
            };
            let (outcome, _) = regen.tick_server(&ctx);
            if let TickOutcome::Applied(TickAction::Heal(n)) = outcome {
                assert_eq!(n, 1.0);
                heals.push(age);
            }
        }
        assert_eq!(heals, vec![0, 50, 100]);
        assert!(regen.is_infinite(), "the effect never expires");
    }

    #[test]
    fn heal_or_harm_amounts() {
        // HealOrHarmMobEffect: heal 4<<amp, damage 6<<amp.
        let ih = MobEffect::from_name("instant_health").unwrap();
        assert_eq!(
            apply_instantenous_effect(ih, 0, 1.0, false, true),
            InstantOutcome::Heal(4)
        );
        assert_eq!(
            apply_instantenous_effect(ih, 1, 1.0, false, true),
            InstantOutcome::Heal(8)
        );
        // Undead: instant_health harms.
        assert_eq!(
            apply_instantenous_effect(ih, 0, 1.0, true, true),
            InstantOutcome::DamageIndirect(6)
        );
        let id = MobEffect::from_name("instant_damage").unwrap();
        assert_eq!(
            apply_instantenous_effect(id, 0, 1.0, false, false),
            InstantOutcome::Damage(6)
        );
        assert_eq!(
            apply_instantenous_effect(id, 1, 0.5, false, true),
            InstantOutcome::DamageIndirect(6)
        );
        // Undead: instant_damage heals.
        assert_eq!(
            apply_instantenous_effect(id, 1, 1.0, true, false),
            InstantOutcome::Heal(8)
        );
        // Distance scaling: (int)(scale * (6<<amp) + 0.5) with scale=0.25.
        assert_eq!(
            apply_instantenous_effect(id, 0, 0.25, false, true),
            InstantOutcome::DamageIndirect(2)
        );
    }

    #[test]
    fn merge_rules() {
        // MobEffectInstance.update — amplifier wins, then duration.
        let mut a = inst("speed", 100, 0);
        let b = inst("speed", 50, 1); // higher amp, shorter -> downgrade current
        assert!(a.update(&b));
        assert_eq!(a.amplifier, 1);
        assert_eq!(a.duration, 50);
        assert_eq!(a.hidden.len(), 1);
        assert_eq!(a.hidden[0].amplifier, 0);
        assert_eq!(a.hidden[0].duration, 100);

        // Higher amp, longer: straight replace, no hidden.
        let mut a = inst("speed", 50, 0);
        let b = inst("speed", 100, 1);
        assert!(a.update(&b));
        assert_eq!(a.duration, 100);
        assert!(a.hidden.is_empty());

        // Same amp, longer: extend.
        let mut a = inst("speed", 50, 0);
        let b = inst("speed", 80, 0);
        assert!(a.update(&b));
        assert_eq!(a.duration, 80);
        assert!(a.hidden.is_empty());

        // Same amp, shorter: unchanged.
        let mut a = inst("speed", 100, 0);
        let b = inst("speed", 60, 0);
        assert!(!a.update(&b));
        assert_eq!(a.duration, 100);

        // Lower amp, longer: goes into hidden slot.
        let mut a = inst("speed", 50, 1);
        let b = inst("speed", 100, 0);
        assert!(!a.update(&b));
        assert_eq!(a.hidden.len(), 1);
        assert_eq!(a.hidden[0].amplifier, 0);
        assert_eq!(a.hidden[0].duration, 100);

        // Infinite takeover never counts as shorter.
        let mut a = inst("speed", 10, 0);
        let inf = inst("speed", -1, 0);
        assert!(a.update(&inf));
        assert_eq!(a.duration, -1);

        // Infinite current vs finite incoming: incoming is shorter — no change
        // unless amp is higher (then it replaces + pushes infinite to hidden).
        let mut a = inst("speed", -1, 0);
        let b = inst("speed", 100, 0);
        assert!(!a.update(&b));
        assert_eq!(a.duration, -1);
    }

    #[test]
    fn hidden_downgrade() {
        // Re-apply higher-amp shorter — current becomes hidden; when visible
        // expires, hidden resumes.
        let mut a = inst("speed", 100, 0);
        a.update(&inst("speed", 20, 1));
        let ctx = EffectTickCtx {
            entity_tick_count: 0,
            health: 20.0,
            max_health: 20.0,
            absorption: 0.0,
            inverted_heal_and_harm: false,
            is_player: true,
            has_raid_omen_position: false,
            is_spectator: false,
        };
        // Burn the visible 20 ticks (speed never applies on tick).
        for _ in 0..20 {
            a.tick_server(&ctx);
        }
        // After tick 20 duration hit 0 → downgrade to hidden amp0 dur80.
        assert_eq!(a.duration, 80);
        assert_eq!(a.amplifier, 0);
        assert!(a.hidden.is_empty());
    }

    #[test]
    fn downgrade_still_runs_the_tick_action() {
        // Instant Health II (duration 1) over a longer Instant Health I: the action applies on the downgrading tick,
        // and the instance stays on the hidden Instant Health I (`MobEffectInstance.tickServer`).
        let mut a = inst("instant_health", 1, 1);
        a.update(&inst("instant_health", 5, 0));
        let ctx = EffectTickCtx {
            entity_tick_count: 0,
            health: 10.0,
            max_health: 20.0,
            absorption: 0.0,
            inverted_heal_and_harm: false,
            is_player: true,
            has_raid_omen_position: false,
            is_spectator: false,
        };
        let (outcome, kept) = a.tick_server(&ctx);
        assert!(matches!(outcome, TickOutcome::Downgraded(Some(TickAction::Heal(_)))), "{outcome:?}");
        assert!(kept);
        assert_eq!(a.amplifier, 0);
        assert_eq!(a.duration, 4);
    }

    #[test]
    fn attribute_modifiers_scaled() {
        let speed = MobEffect::from_name("speed").unwrap();
        let mods: Vec<_> = speed.modifiers_for(1).collect();
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].0, "minecraft:movement_speed");
        assert_eq!(mods[0].1, "minecraft:effect.speed");
        assert!((mods[0].2 - 0.4000000059604645).abs() < 1e-9);
        assert_eq!(mods[0].3, AttributeOp::AddMultipliedTotal);

        let strength = MobEffect::from_name("strength").unwrap();
        let mods: Vec<_> = strength.modifiers_for(1).collect();
        assert_eq!(mods[0].2, 6.0);
        assert_eq!(mods[0].3, AttributeOp::AddValue);

        let weakness = MobEffect::from_name("weakness").unwrap();
        let mods: Vec<_> = weakness.modifiers_for(0).collect();
        assert_eq!(mods[0].2, -4.0);
    }

    #[test]
    fn resistance_scaling() {
        // Resistance V (amp 4): damage * 0; Resistance I: *0.8.
        assert_eq!(damage_after_resistance(10.0, Some(4), false), 0.0);
        assert_eq!(damage_after_resistance(10.0, Some(0), false), 8.0);
        assert_eq!(damage_after_resistance(10.0, Some(1), false), 6.0);
        assert_eq!(damage_after_resistance(10.0, None, false), 10.0);
        assert_eq!(damage_after_resistance(10.0, Some(4), true), 10.0);
    }

    #[test]
    fn absorption_start() {
        // AbsorptionMobEffect.onEffectStarted: max(current, 4*(amp+1)).
        assert_eq!(absorption_on_effect_started(0.0, 0), 4.0);
        assert_eq!(absorption_on_effect_started(0.0, 3), 16.0);
        assert_eq!(absorption_on_effect_started(20.0, 0), 20.0);
    }

    #[test]
    fn scaled_duration() {
        let i = inst("speed", 100, 0);
        let s = i.with_scaled_duration(0.25);
        assert_eq!(s.duration, 25);
        let inf = inst("speed", -1, 0).with_scaled_duration(0.5);
        assert_eq!(inf.duration, -1);
        // min 1
        assert_eq!(inst("speed", 3, 0).with_scaled_duration(0.1).duration, 1);
    }

    #[test]
    fn undead_tags() {
        let zombie = EntityType::from_name("minecraft:zombie").unwrap();
        let player = EntityType::from_name("minecraft:player").unwrap();
        assert!(is_inverted_heal_and_harm(zombie));
        assert!(!is_inverted_heal_and_harm(player));
        for name in ["regeneration", "poison", "freezing"] {
            let effect = inst(name, 60, 0);
            assert!(!can_be_affected(zombie, &effect), "{name}");
            assert!(can_be_affected(player, &effect), "{name}");
        }
    }

    #[test]
    fn parse_instance_snbt() {
        // ApplyStatusEffectsConsumeEffect payload from golden_apple components.
        let tag = mc_nbt::snbt::parse(
            r#"{id:"minecraft:regeneration",amplifier:1b,duration:100,show_icon:1b}"#,
        )
        .unwrap();
        let i = parse_instance(&tag).unwrap();
        assert_eq!(i.effect, 9);
        assert_eq!(i.amplifier, 1);
        assert_eq!(i.duration, 100);
        assert!(i.visible && i.show_icon);
    }

    /// `withScaledDuration` copies the details only (`new MobEffectInstance(this)`), so the scaled
    /// copy has no hidden chain while the source keeps its own (`MobEffectInstance`).
    #[test]
    fn scaled_duration_copy_drops_the_hidden_chain() {
        let mut outer = inst("minecraft:speed", 100, 1);
        outer.hidden = vec![Box::new(inst("minecraft:speed", 50, 0))];
        let scaled = outer.with_scaled_duration(0.5);
        assert_eq!(scaled.duration, 50);
        assert!(scaled.hidden.is_empty(), "the copy takes the details only");
        assert_eq!(outer.hidden.len(), 1, "the source keeps its chain");
    }

    /// `PotionContents.getColorOptional` (`PotionContents`): a lone visible effect keeps
    /// its own colour (weight cancels), invisible effects are skipped, and no weight means no colour.
    #[test]
    fn color_optional_weighs_visible_effects_only() {
        let speed = MobEffect::from_name("minecraft:speed").expect("speed");
        let shown = MobEffectInstance::with_details(speed, 100, 1, false, true, true);
        let hidden = MobEffectInstance::with_details(speed, 100, 5, false, false, false);
        assert_eq!(color_optional([&shown]), Some((0xFF00_0000u32 | (speed.color & 0xFF_FFFF)) as i32));
        assert_eq!(color_optional([&shown, &hidden]), color_optional([&shown]));
        assert_eq!(color_optional([&hidden]), None);
    }

    #[test]
    fn effect_map_maintains_sorted_order_mask_and_overflow_ids() {
        let mut map = EffectMap::new();
        assert!(map.is_empty());
        assert_eq!(map.len(), 0);
        assert!(!map.contains_key(&0));
        assert!(map.get(&100).is_none());

        // Insert out-of-order, including id >= 63 (overflow sentinel bit 63).
        let e18 = inst("minecraft:poison", 40, 0);
        let e0 = inst("minecraft:speed", 100, 1);
        let e99 = MobEffectInstance { effect: 99, ..inst("minecraft:glowing", 60, 0) };
        let e63 = MobEffectInstance { effect: 63, ..inst("minecraft:invisibility", 80, 0) };
        assert!(map.insert(18, e18).is_none());
        assert!(map.insert(99, e99).is_none());
        assert!(map.insert(0, e0).is_none());
        assert!(map.insert(63, e63).is_none());

        // Ascending key order matching BTreeMap.
        let keys: Vec<u16> = map.keys().copied().collect();
        assert_eq!(keys, vec![0, 18, 63, 99]);
        assert!(map.contains_key(&0));
        assert!(map.contains_key(&18));
        assert!(map.contains_key(&63));
        assert!(map.contains_key(&99));
        assert!(!map.contains_key(&1));
        assert!(!map.contains_key(&64));

        // Update existing key preserves order and returns previous.
        let prev = map.insert(18, inst("minecraft:poison", 200, 2)).unwrap();
        assert_eq!(prev.duration, 40);
        assert_eq!(map.get(&18).unwrap().duration, 200);
        assert_eq!(map.len(), 4);

        // Remove one overflow key while another remains: overflow lookup still works.
        assert!(map.remove(&63).is_some());
        assert!(!map.contains_key(&63));
        assert!(map.contains_key(&99));

        // Retain clears non-matching entries and updates bitmask cleanly.
        map.retain(|&id, _| id == 18);
        assert_eq!(map.len(), 1);
        assert!(!map.contains_key(&0));
        assert!(map.contains_key(&18));
        assert!(!map.contains_key(&99));

        map.clear();
        assert!(map.is_empty());
        assert!(!map.contains_key(&18));
    }
}
