//! Spear components — `net.minecraft.world.item.component.KineticWeapon`
//! (`KineticWeapon`), `PiercingWeapon`
//! (`PiercingWeapon`) and `AttackRange`
//! (`AttackRange`) — plus the pure predicates their consumers
//! run: `KineticWeapon.Condition.test` (`KineticWeapon`) and
//! `AttackRange`'s effective ranges (`AttackRange`).
//!
//! The 26.2 spear is two components:
//! - `minecraft:piercing_weapon` — the STAB attack
//!   (`ServerGamePacketListenerImpl`): a reach-limited ray
//!   that hits EVERY entity along it (`PiercingWeapon.attack`,
//!   `PiercingWeapon`), with optional knockback/dismount.
//! - `minecraft:kinetic_weapon` — the held-use charge
//!   (`Item` → `startUsingItem`; `ItemStack.onUseTick`,
//!   `ItemStack` → `KineticWeapon.damageEntities`,
//!   `KineticWeapon`): every using tick it re-runs the same
//!   reach ray and stabs any entity not stabbed within
//!   `contact_cooldown_ticks`, with damage/knockback/dismount gated by the
//!   attacker's speed along its look (`min_speed`) and the closing speed
//!   between the two (`min_relative_speed`), both scaled by a `0.2` mob
//!   factor (`KineticWeapon`).
//!
//! All spear items carry both (`crates/data/assets/items.json`): the wooden
//! spear's charge deals damage for 300 ticks at a 0.7 multiplier, iron 225
//! / 0.95, diamond 200 / 1.075, netherite 175 / 1.2.

use mc_nbt::{Compound, Tag};

/// One lazily-filled slot per item id for [`SpearComponents::for_item`]
/// (`Item::COUNT` entries; nearly all stay empty, only the seven spears and
/// any item a datapack adds components to parse).
fn item_cache() -> &'static [std::sync::OnceLock<SpearComponents>] {
    static CACHE: std::sync::OnceLock<Box<[std::sync::OnceLock<SpearComponents>]>> =
        std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| (0..mc_data::item::Item::count()).map(|_| std::sync::OnceLock::new()).collect())
}

// ---------------------------------------------------------------------------
// `minecraft:attack_range` (`AttackRange`)
// ---------------------------------------------------------------------------

/// `AttackRange` (`AttackRange`): every spear carries
/// `min_reach 2.0, max_reach 4.5, min_creative_reach 2.0,
/// max_creative_reach 6.5, hitbox_margin 0.125, mob_factor 0.5`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttackRange {
    pub min_reach: f32,
    pub max_reach: f32,
    pub min_creative_reach: f32,
    pub max_creative_reach: f32,
    pub hitbox_margin: f32,
    pub mob_factor: f32,
}

impl AttackRange {
    /// `AttackRange.CODEC` defaults (`AttackRange`).
    pub const DEFAULT: AttackRange = AttackRange {
        min_reach: 0.0,
        max_reach: 3.0,
        min_creative_reach: 0.0,
        max_creative_reach: 5.0,
        hitbox_margin: 0.3,
        mob_factor: 1.0,
    };

    /// `AttackRange.defaultFor(LivingEntity)` (`AttackRange`):
    /// the `entity_interaction_range` attribute, no margin bulge.
    pub fn default_for(interaction_range: f32) -> AttackRange {
        AttackRange {
            min_reach: 0.0,
            max_reach: interaction_range,
            min_creative_reach: 0.0,
            max_creative_reach: interaction_range,
            hitbox_margin: 0.0,
            mob_factor: 1.0,
        }
    }

    /// `AttackRange.effectiveMinRange` (`AttackRange`): creative
    /// players use the creative pair, mobs scale by `mob_factor`.
    pub fn effective_min_range(&self, is_player: bool, creative: bool) -> f32 {
        if is_player {
            if creative { self.min_creative_reach } else { self.min_reach }
        } else {
            self.min_reach * self.mob_factor
        }
    }

    /// `AttackRange.effectiveMaxRange` (`AttackRange`).
    pub fn effective_max_range(&self, is_player: bool, creative: bool) -> f32 {
        if is_player {
            if creative { self.max_creative_reach } else { self.max_reach }
        } else {
            self.max_reach * self.mob_factor
        }
    }

    /// `AttackRange.isInRange(attacker, boundingBox, extraBuffer)`
    /// (`AttackRange`): `min - margin - buffer <= d <= max +
    /// margin + buffer` over the box distance from the eye.
    pub fn is_in_range(&self, d: f64, is_player: bool, creative: bool, extra_buffer: f64) -> bool {
        let margin = f64::from(self.hitbox_margin);
        let min = f64::from(self.effective_min_range(is_player, creative)) - margin - extra_buffer;
        let max = f64::from(self.effective_max_range(is_player, creative)) + margin + extra_buffer;
        d >= min && d <= max
    }
}

/// Parse `minecraft:attack_range` (`AttackRange.CODEC`,
/// `AttackRange`). A malformed compound reads as the codec
/// defaults, as a codec failure never reaches a loaded item.
pub fn parse_attack_range(tag: &Tag) -> Option<AttackRange> {
    let c = tag.as_compound()?;
    let f = |k: &str, d: f32| c.get(k).and_then(Tag::as_f64).map(|v| v as f32).unwrap_or(d);
    Some(AttackRange {
        min_reach: f("min_reach", 0.0),
        max_reach: f("max_reach", 3.0),
        min_creative_reach: f("min_creative_reach", 0.0),
        max_creative_reach: f("max_creative_reach", 5.0),
        hitbox_margin: f("hitbox_margin", 0.3),
        mob_factor: f("mob_factor", 1.0),
    })
}

// ---------------------------------------------------------------------------
// `minecraft:piercing_weapon` (`PiercingWeapon`)
// ---------------------------------------------------------------------------

/// `PiercingWeapon` (`PiercingWeapon`): the STAB behaviour. All seven
/// spears carry only the two sounds (`deals_knockback` and `dismounts` keep
/// their codec defaults).
#[derive(Clone, Debug, PartialEq)]
pub struct PiercingWeapon {
    pub deals_knockback: bool,
    pub dismounts: bool,
    pub sound: Option<String>,
    pub hit_sound: Option<String>,
}

/// Parse `minecraft:piercing_weapon` (`PiercingWeapon.CODEC`,
/// `PiercingWeapon`).
pub fn parse_piercing_weapon(tag: &Tag) -> Option<PiercingWeapon> {
    let c = tag.as_compound()?;
    Some(PiercingWeapon {
        deals_knockback: c.get_bool("deals_knockback").unwrap_or(true),
        dismounts: c.get_bool("dismounts").unwrap_or(false),
        sound: c.get_str("sound").map(str::to_string),
        hit_sound: c.get_str("hit_sound").map(str::to_string),
    })
}

// ---------------------------------------------------------------------------
// `minecraft:kinetic_weapon` (`KineticWeapon`)
// ---------------------------------------------------------------------------

/// `KineticWeapon.Condition` (`KineticWeapon`): the three gates
/// a kinetic hit runs — the charge is young enough (`max_duration_ticks`),
/// the attacker closes along its look fast enough (`min_speed`), and the
/// closing speed against this target clears `min_relative_speed`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KineticCondition {
    pub max_duration_ticks: i32,
    pub min_speed: f32,
    pub min_relative_speed: f32,
}

impl KineticCondition {
    /// `Condition.test(ticksUsed, attackerSpeed, relativeSpeed, entityFactor)`
    /// (`KineticWeapon`). `ticksUsed` is measured AFTER the
    /// `delay_ticks` subtraction (`KineticWeapon`).
    pub fn test(
        &self,
        ticks_used: i32,
        attacker_speed: f64,
        relative_speed: f64,
        entity_factor: f64,
    ) -> bool {
        ticks_used <= self.max_duration_ticks
            && attacker_speed >= f64::from(self.min_speed) * entity_factor
            && relative_speed >= f64::from(self.min_relative_speed) * entity_factor
    }
}

/// `KineticWeapon` (`KineticWeapon`).
#[derive(Clone, Debug, PartialEq)]
pub struct KineticWeapon {
    pub contact_cooldown_ticks: i32,
    pub delay_ticks: i32,
    pub dismount_conditions: Option<KineticCondition>,
    pub knockback_conditions: Option<KineticCondition>,
    pub damage_conditions: Option<KineticCondition>,
    pub forward_movement: f32,
    pub damage_multiplier: f32,
    pub sound: Option<String>,
    pub hit_sound: Option<String>,
}

/// `KineticWeapon.HIT_FEEDBACK_TICKS` (`KineticWeapon`).
pub const HIT_FEEDBACK_TICKS: i64 = 10;

impl KineticWeapon {
    /// `KineticWeapon.computeDamageUseDuration`
    /// (`KineticWeapon`): `delay + damage.maxDuration`. The mob
    /// spear goals size their charge from this
    /// (`SpearAttack`, `SpearUseGoal`), and the charge
    /// itself stops hurting past it.
    pub fn compute_damage_use_duration(&self) -> i32 {
        self.delay_ticks + self.damage_conditions.map(|c| c.max_duration_ticks).unwrap_or(0)
    }

    /// `KineticWeapon.getMotion` (`KineticWeapon`): a passenger's
    /// speed is its root vehicle's, scaled ×20 to blocks/second.
    pub fn motion(known_speed_per_tick: [f64; 3]) -> [f64; 3] {
        [known_speed_per_tick[0] * 20.0, known_speed_per_tick[1] * 20.0, known_speed_per_tick[2] * 20.0]
    }

    /// The `actionFactor` of `KineticWeapon`: players 1.0, mobs 0.2.
    pub fn action_factor(is_player: bool) -> f64 {
        if is_player { 1.0 } else { 0.2 }
    }
}

/// Parse a `KineticWeapon.Condition` (`KineticWeapon`); the
/// `max_duration_ticks` field is required.
fn parse_condition(tag: &Tag) -> Option<KineticCondition> {
    let c = tag.as_compound()?;
    Some(KineticCondition {
        max_duration_ticks: c.get_int("max_duration_ticks")?,
        min_speed: c.get("min_speed").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
        min_relative_speed: c.get("min_relative_speed").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
    })
}

/// Parse `minecraft:kinetic_weapon` (`KineticWeapon.CODEC`,
/// `KineticWeapon`). Defaults: `contact_cooldown_ticks 10`,
/// `delay_ticks 0`, `forward_movement 0`, `damage_multiplier 1`.
pub fn parse_kinetic_weapon(tag: &Tag) -> Option<KineticWeapon> {
    let c = tag.as_compound()?;
    Some(KineticWeapon {
        contact_cooldown_ticks: c.get_int("contact_cooldown_ticks").unwrap_or(10),
        delay_ticks: c.get_int("delay_ticks").unwrap_or(0),
        dismount_conditions: c.get("dismount_conditions").and_then(parse_condition),
        knockback_conditions: c.get("knockback_conditions").and_then(parse_condition),
        damage_conditions: c.get("damage_conditions").and_then(parse_condition),
        forward_movement: c.get("forward_movement").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
        damage_multiplier: c.get("damage_multiplier").and_then(Tag::as_f64).unwrap_or(1.0) as f32,
        sound: c.get_str("sound").map(str::to_string),
        hit_sound: c.get_str("hit_sound").map(str::to_string),
    })
}

// ---------------------------------------------------------------------------
// `minecraft:attack_animation` (`SwingAnimation`)
// ---------------------------------------------------------------------------

/// `SwingAnimationType` (`SwingAnimationType`): the wire id the
/// swing packet carries. Unknown ids decode as `NONE` (`ByIdMap.continuous`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SwingAnimationType {
    None = 0,
    Whack = 1,
    Stab = 2,
}

/// `SwingAnimation` (`SwingAnimation`): the item's `attack_animation`
/// component. `ItemStack.getAttackAnimation` (`ItemStack`)
/// falls back to [`AttackAnimation::DEFAULT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttackAnimation {
    pub kind: SwingAnimationType,
    pub duration: i32,
}

impl AttackAnimation {
    /// `SwingAnimation.DEFAULT` (`SwingAnimation`): WHACK for 6 ticks.
    pub const DEFAULT: AttackAnimation =
        AttackAnimation { kind: SwingAnimationType::Whack, duration: 6 };
}

/// `SwingAnimation.CODEC` (`SwingAnimation`): `type` and
/// `duration` both optional, defaulting to `DEFAULT`.
pub fn parse_attack_animation(tag: &Tag) -> Option<AttackAnimation> {
    let c = tag.as_compound()?;
    let kind = match c.get_str("type") {
        Some("none") => SwingAnimationType::None,
        Some("stab") => SwingAnimationType::Stab,
        _ => SwingAnimationType::Whack,
    };
    Some(AttackAnimation {
        kind,
        duration: c.get_int("duration").unwrap_or(AttackAnimation::DEFAULT.duration),
    })
}

// ---------------------------------------------------------------------------
// Effective-stack views (item defaults merged with the stack patch)
// ---------------------------------------------------------------------------

/// The three components a spear's behaviour reads, resolved for one stack.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpearComponents {
    pub kinetic: Option<KineticWeapon>,
    pub piercing: Option<PiercingWeapon>,
    pub attack_range: Option<AttackRange>,
    pub attack_animation: Option<AttackAnimation>,
}

impl SpearComponents {
    /// Vanilla `stack.has(DataComponents.KINETIC_WEAPON)` gates
    /// (`Item`, `Item`, `Item`).
    pub fn is_kinetic(&self) -> bool {
        self.kinetic.is_some()
    }

    /// `stack.get(DataComponents.PIERCING_WEAPON) != null`
    /// (`ServerGamePacketListenerImpl`).
    pub fn is_piercing(&self) -> bool {
        self.piercing.is_some()
    }

    /// `LivingEntity.getAttackRangeWith(stack)` (`LivingEntity`):
    /// the component when present, else `AttackRange.defaultFor`.
    pub fn range_with(&self, interaction_range: f32) -> AttackRange {
        self.attack_range.unwrap_or_else(|| AttackRange::default_for(interaction_range))
    }

    /// `ItemStack.getAttackAnimation()` (`ItemStack`): the
    /// component when present, else `SwingAnimation.DEFAULT`.
    pub fn attack_animation(&self) -> AttackAnimation {
        self.attack_animation.unwrap_or(AttackAnimation::DEFAULT)
    }

    /// Resolve from an item's default component SNBT plus the stack's own
    /// patch (the patch wins per key, both share the component names).
    pub fn resolve(defaults: Option<&Compound>, patch: Option<&Compound>) -> SpearComponents {
        let find = |name: &str| -> Option<&Tag> {
            patch
                .and_then(|p| p.get(name))
                .or_else(|| defaults.and_then(|d| d.get(name)))
        };
        SpearComponents {
            kinetic: find("minecraft:kinetic_weapon").and_then(parse_kinetic_weapon),
            piercing: find("minecraft:piercing_weapon").and_then(parse_piercing_weapon),
            attack_range: find("minecraft:attack_range").and_then(parse_attack_range),
            attack_animation: find("minecraft:attack_animation").and_then(parse_attack_animation),
        }
    }

    /// Resolve straight from an item's default component SNBT
    /// (`Item::components_snbt`), memoised per item.
    ///
    /// The mob spear goals and `MeleeAttack`'s non-melee gate ask this every
    /// AI tick for every spear-holding mob, and the item's default component
    /// list is a ~1.6 KB SNBT blob for a spear, so the parse runs once per
    /// item id instead of once per query.
    /// Returns a process-lifetime reference: no per-call allocation, which
    /// matters because the AI reads it per mob per tick.
    pub fn for_item(item: mc_data::item::Item) -> &'static SpearComponents {
        static EMPTY: SpearComponents = SpearComponents {
            kinetic: None,
            piercing: None,
            attack_range: None,
            attack_animation: None,
        };
        let Some(slot) = item_cache().get(item.0 as usize) else {
            return &EMPTY;
        };
        slot.get_or_init(|| Self::parse_item(item))
    }

    /// The uncached parse [`SpearComponents::for_item`] memoises.
    fn parse_item(item: mc_data::item::Item) -> SpearComponents {
        let Some(snbt) = item.components_snbt() else { return SpearComponents::default() };
        let Ok(Tag::Compound(patch)) = mc_nbt::snbt::parse(snbt) else {
            return SpearComponents::default();
        };
        SpearComponents::resolve(Some(&patch), None)
    }
}

// ---------------------------------------------------------------------------
// `minimum_attack_charge` (`Player.cannotAttackWithItem`)
// ---------------------------------------------------------------------------

/// `Player.cannotAttackWithItem(stack, tolerance)`
/// (`Player`): a weapon declaring `minimum_attack_charge`
/// refuses a swing taken before that fraction of the attack cooldown has
/// elapsed. Every spear carries `1.0`, so STAB needs a fully charged swing
/// (`ServerGamePacketListenerImpl`) and the attack packet's
/// tolerance is 5 ticks.
pub fn cannot_attack_with_item(
    min_charge: f32,
    attack_strength_ticks: i32,
    tolerance: i32,
    attack_strength_delay: f32,
) -> bool {
    if min_charge <= 0.0 {
        return false;
    }
    let optimistic = (attack_strength_ticks + tolerance) as f32 / attack_strength_delay;
    optimistic < min_charge
}

/// `Player.getCurrentItemAttackStrengthDelay`
/// (`Player`): `20 / attack_speed`.
pub fn attack_strength_delay(attack_speed: f64) -> f32 {
    (1.0 / attack_speed * 20.0) as f32
}

/// `Item.getUseDuration` (`Item`): a `kinetic_weapon` (or
/// `blocks_attacks`) stack uses forever (72000); everything else defers to
/// the consumable path.
pub const KINETIC_USE_DURATION: i32 = 72000;

/// The `use_duration` of a kinetic-weapon stack, with a stack-level
/// `use_duration` override first.
pub fn kinetic_use_duration(use_duration_override: Option<i32>) -> i32 {
    use_duration_override.unwrap_or(KINETIC_USE_DURATION)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compound(snbt: &str) -> Compound {
        match mc_nbt::snbt::parse(snbt) {
            Ok(Tag::Compound(c)) => c,
            other => panic!("bad snbt: {other:?}"),
        }
    }

    /// The vanilla `iron_spear` components (`items.json`): both components
    /// parse with the values the data carries.
    #[test]
    fn iron_spear_components_round_trip() {
        let c = compound(
            r#"{"minecraft:kinetic_weapon":{damage_conditions:{max_duration_ticks:225,min_relative_speed:4.6f},damage_multiplier:0.95f,delay_ticks:12,dismount_conditions:{max_duration_ticks:50,min_speed:11.0f},forward_movement:0.38f,hit_sound:"minecraft:item.spear.hit",knockback_conditions:{max_duration_ticks:135,min_speed:5.1f},sound:"minecraft:item.spear.use"},"minecraft:piercing_weapon":{hit_sound:"minecraft:item.spear.hit",sound:"minecraft:item.spear.attack"},"minecraft:attack_range":{hitbox_margin:0.125f,max_creative_reach:6.5f,max_reach:4.5f,min_creative_reach:2.0f,min_reach:2.0f,mob_factor:0.5f}}"#,
        );
        let s = SpearComponents::resolve(Some(&c), None);
        let k = s.kinetic.as_ref().expect("kinetic_weapon");
        assert_eq!(k.contact_cooldown_ticks, 10, "codec default");
        assert_eq!(k.delay_ticks, 12);
        assert_eq!(k.damage_multiplier, 0.95);
        assert_eq!(k.forward_movement, 0.38);
        assert_eq!(k.compute_damage_use_duration(), 237, "delay 12 + damage 225");
        let d = k.damage_conditions.expect("damage_conditions");
        assert_eq!(d.max_duration_ticks, 225);
        assert_eq!(d.min_relative_speed, 4.6);
        assert_eq!(d.min_speed, 0.0, "absent min_speed defaults to 0");
        assert_eq!(k.knockback_conditions.expect("knockback").max_duration_ticks, 135);
        assert_eq!(k.knockback_conditions.expect("knockback").min_speed, 5.1);
        assert_eq!(k.dismount_conditions.expect("dismount").min_speed, 11.0);
        let p = s.piercing.as_ref().expect("piercing_weapon");
        assert!(p.deals_knockback, "codec default true");
        assert!(!p.dismounts, "codec default false");
        assert_eq!(p.sound.as_deref(), Some("minecraft:item.spear.attack"));
        let r = s.attack_range.expect("attack_range");
        assert_eq!(r.max_reach, 4.5);
        assert_eq!(r.hitbox_margin, 0.125);
        assert_eq!(r.mob_factor, 0.5);
    }

    /// `AttackRange.effectiveMinRange`/`effectiveMaxRange`
    /// (`AttackRange`): the mob factor halves a spear's reach
    /// for non-players; creative players use the creative pair.
    #[test]
    fn attack_range_effective_bounds() {
        let r = AttackRange { min_reach: 2.0, max_reach: 4.5, min_creative_reach: 2.0, max_creative_reach: 6.5, hitbox_margin: 0.125, mob_factor: 0.5 };
        assert_eq!(r.effective_min_range(true, false), 2.0);
        assert_eq!(r.effective_max_range(true, false), 4.5);
        assert_eq!(r.effective_max_range(true, true), 6.5);
        assert_eq!(r.effective_min_range(false, false), 1.0);
        assert_eq!(r.effective_max_range(false, false), 2.25);
        // `isInRange` folds the margin in on both sides
        // (`AttackRange`).
        assert!(r.is_in_range(4.6, true, false, 0.0), "4.5 + 0.125 margin");
        assert!(!r.is_in_range(4.7, true, false, 0.0));
        assert!(r.is_in_range(1.88, true, false, 0.0), "2.0 - 0.125 margin");
        assert!(!r.is_in_range(1.8, true, false, 0.0));
    }

    /// `Condition.test` (`KineticWeapon`): duration, attacker
    /// speed and relative speed, each speed term scaled by `entityFactor`.
    #[test]
    fn kinetic_condition_test() {
        let c = KineticCondition { max_duration_ticks: 100, min_speed: 5.0, min_relative_speed: 4.6 };
        assert!(c.test(100, 5.0, 4.6, 1.0), "inclusive bounds");
        assert!(!c.test(101, 5.0, 4.6, 1.0), "past max_duration_ticks");
        assert!(!c.test(50, 4.99, 9.0, 1.0), "attacker too slow");
        assert!(!c.test(50, 9.0, 4.59, 1.0), "not closing fast enough");
        // Mobs run `actionFactor = 0.2` (`KineticWeapon`).
        assert!(c.test(50, 1.0, 0.92, 0.2));
        assert!(!c.test(50, 0.99, 0.92, 0.2));
        assert!(!c.test(50, 1.0, 0.91, 0.2));
    }

    /// `Player.cannotAttackWithItem` (`Player`): a `1.0`
    /// minimum charge (every spear) needs a full ticker within tolerance.
    #[test]
    fn minimum_attack_charge_gate() {
        // diamond spear attack_speed 3.0476... → delay ≈ 6.5625 ticks
        let delay = attack_strength_delay(3.0476189);
        assert!((delay - 6.5625).abs() < 1e-3, "delay {delay}");
        assert!(cannot_attack_with_item(1.0, 0, 5, delay), "0 + 5 ticks is short");
        assert!(cannot_attack_with_item(1.0, 1, 5, delay));
        assert!(!cannot_attack_with_item(1.0, 2, 5, delay), "2 + 5 ticks passes");
        assert!(!cannot_attack_with_item(0.0, 0, 0, delay), "no component, no gate");
    }

    /// `KineticWeapon.motion` scales the stored per-tick known speed by 20
    /// (`KineticWeapon`) and `action_factor` is 1.0/0.2
    /// (`KineticWeapon`).
    #[test]
    fn motion_and_action_factor() {
        assert_eq!(KineticWeapon::motion([0.5, 0.0, -0.25]), [10.0, 0.0, -5.0]);
        assert_eq!(KineticWeapon::action_factor(true), 1.0);
        assert_eq!(KineticWeapon::action_factor(false), 0.2);
    }

    /// The patch wins per component key over the item defaults
    /// (`DataComponentPatch` merge), so a `minecraft:kinetic_weapon` in the
    /// stack overrides the item's.
    #[test]
    fn patch_overrides_defaults() {
        let defaults = compound(r#"{"minecraft:kinetic_weapon":{damage_conditions:{max_duration_ticks:100}}}"#);
        let patch = compound(r#"{"minecraft:kinetic_weapon":{damage_conditions:{max_duration_ticks:7},delay_ticks:3}}"#);
        let s = SpearComponents::resolve(Some(&defaults), Some(&patch));
        let k = s.kinetic.expect("kinetic");
        assert_eq!(k.damage_conditions.unwrap().max_duration_ticks, 7);
        assert_eq!(k.delay_ticks, 3);
        assert_eq!(s.piercing, None);
    }
}
