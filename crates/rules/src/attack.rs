//! Attack pipeline — port of `Player.attack` (`Player`) plus
//! `canCriticalAttack` (1030-1039), `isSweepAttack` (1041-1051),
//! `doSweepAttack` (1144-1167), `causeExtraKnockback` (1120-1137),
//! `getAttackStrengthScale`/`getCurrentItemAttackStrengthDelay`
//! (1789-1804), `LivingEntity.getKnockback` (1511-1516),
//! `MaceItem.getAttackDamageBonus`/`canSmashAttack` (`MaceItem`),
//! and the `weapon`/`attribute_modifiers` component bits it touches.
//!
//! Everything is `f32`/`f64` matching vanilla's float/double usage; the
//! damage path in `LivingEntity.hurtServer` is f32.
//!
//! The caller (beichen-server) provides:
//! - attribute values (attack_damage, attack_speed, sweeping_damage_ratio,
//!   attack_knockback, knockback_resistance),
//! - enchantment components of the attacker's weapon,
//! - target/victim entity queries (type + fall-flying + fall_distance),
//! - weapon item id + components SNBT (for `Weapon`/`attribute_modifiers` /
//!   `getItemBlockingWith` eligibility, `item_damage_per_attack`,
//!   `disable_blocking_for_seconds`),
//! - attacker state (on_ground, sprinting, fall_distance, in_water, climbing,
//!   blindness/mobility restriction, passenger),
//! - RNG for thorns/post_attack random_chance rolls.

use mc_nbt::Compound;

use crate::damage::{self, DamageSource, WeaponInfo};
use crate::enchant::{self, DamageQuery, Enchantments, EntityQuery, Rand};

/// `Mth.clamp` f32.
#[inline]
pub fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    damage::clamp(v, lo, hi)
}

// ---------------------------------------------------------------------------
// Inputs / outputs
// ---------------------------------------------------------------------------

/// Attacker-side state `Player.attack` reads.
#[derive(Clone, Copy, Debug)]
pub struct AttackerInput {
    /// `getAttributeValue(Attributes.ATTACK_DAMAGE)` — base damage.
    pub attack_damage: f32,
    /// `getAttributeValue(Attributes.ATTACK_SPEED)`.
    pub attack_speed: f64,
    /// `getAttributeValue(Attributes.SWEEPING_DAMAGE_RATIO)`.
    pub sweeping_damage_ratio: f32,
    /// `getAttributeValue(Attributes.ATTACK_KNOCKBACK)` — vanilla reads it in
    /// `getKnockback`; enchant `knockback` then modifies it.
    pub attack_knockback: f32,
    /// `attackStrengthTicker` — ticks since last swing start.
    pub attack_strength_ticks: i32,
    /// `isSprinting()`.
    pub sprinting: bool,
    /// `onGround()`.
    pub on_ground: bool,
    /// `onClimbable()` — ladder/vine check.
    pub on_climbable: bool,
    /// `isInWater()` — for crit.
    pub in_water: bool,
    /// `isMobilityRestricted()` — `hasEffect(BLINDNESS)` (`Player`).
    pub blinded: bool,
    /// `isPassenger()`.
    pub passenger: bool,
    /// `fallDistance`.
    pub fall_distance: f64,
    /// `isFallFlying()` (elytra) — used by `MaceItem.canSmashAttack`.
    pub fall_flying: bool,
    /// `isAutoSpinAttack()` (riptide spin) — uses `autoSpinAttackDmg`/`autoSpinAttackItemStack`.
    pub auto_spin_attack: bool,
    /// `autoSpinAttackDmg` (the precomputed spin damage).
    pub auto_spin_attack_dmg: f32,
    /// `getDeltaMovement()` — attacker velocity (for the sprint-knockback
    /// `multiply(0.6,1,0.6)` penalty).
    pub velocity: (f64, f64, f64),
    /// `getYRot()` in degrees (for `causeExtraKnockback` direction).
    pub yaw_deg: f32,
    /// `getKnownMovement()` — last-tick horizontal velocity squared
    /// (used by `isSweepAttack`'s speed check).
    pub known_movement_sq: f64,
    /// `getSpeed()` = `getAttributeValue(MOVEMENT_SPEED)` — used by
    /// `isSweepAttack`'s max-speed check.
    pub movement_speed: f64,
    /// `getUsedItemHand().asEquipmentSlot()` of the item currently being
    /// used (for `getSecondsToDisableBlocking`'s `== activeItem` check);
    /// `None` when not using an item.
    pub active_item_slot: Option<crate::attributes::EquipmentSlot>,
    /// Whether the weapon item is the active item (for
    /// `getSecondsToDisableBlocking`'s `weaponItem == this.getActiveItem()`).
    pub weapon_is_active: bool,
}

#[derive(Clone, Debug)]
pub struct VictimInput<'a> {
    /// `EntityQuery` view of the victim (entity type id/name for smite/bane,
    /// `is_player` for difficulty scaling, `is_fall_flying`, `fall_distance`).
    pub query: EntityQuery<'a>,
    /// `entity instanceof LivingEntity` — gate for crit/knockback-vs-push.
    pub is_living: bool,
    /// `victim.getHealth()` pre-hit (for `damageStatsAndHearts` delta).
    pub health: f32,
    /// `victim.getDeltaMovement()` (for `causeExtraKnockback`'s ServerPlayer
    /// motion-packet path: `entity.hurtMarked` → resend old motion).
    pub velocity: (f64, f64, f64),
    /// Victim attributes the hurt pipeline needs.
    pub armor_value: f32,
    pub armor_toughness: f32,
    pub knockback_resistance: f32,
    /// `getAbsorptionAmount()`.
    pub absorption: f32,
    /// `hasEffect(RESISTANCE) → amplifier`, `None` when absent.
    pub resistance_amplifier: Option<i32>,
    /// `isDeadOrDying`.
    pub dead: bool,
    /// `isInvulnerableTo(level, source)` — creative/spectator/out-of-world
    /// handled by the caller.
    pub invulnerable: bool,
    /// `hasEffect(FIRE_RESISTANCE)` — the `is_fire` early-out.
    pub fire_resistance: bool,
    /// `isSleeping` (woke by hit — output only).
    pub sleeping: bool,
    /// `isUsingItem` + `useElapsed` ticks for shield blocking.
    pub is_using_item: bool,
    pub block_elapsed_ticks: i32,
    /// `getItemBlockingWith().get(BLOCKS_ATTACKS)` decoded.
    pub blocks_attacks: Option<damage::BlocksAttacks>,
    /// `victim.getItemBlockingWith()` has `WEAPON` → `getSecondsToDisableBlocking`.
    /// When the victim is blocking with a shield the attacker's weapon's
    /// `disableBlockingForSeconds` applies; pass the *attacker's* weapon info.
    pub weapon_is_active: bool,
    /// Victim's `hurtMarked` flag → `causeExtraKnockback` resends motion.
    pub hurt_marked: bool,
    /// Victim's position for the shield-block angle.
    pub position: (f64, f64, f64),
    /// `getYHeadRot()` for the shield-block angle.
    pub yaw_deg: f32,
    /// `directEntity.distanceToSqr(victim)` — squared attacker↔victim
    /// distance.
    ///
    /// Paper `LivingEntity` #28: the shield-disable
    /// (`Player.blockUsingItem` → `BlocksAttacks.disable`) only runs when
    /// [`damage::shield_disable_in_range`] accepts this value — a finite
    /// distance must be `<= Mth.square(200.0)`
    /// (`damage::SHIELD_DISABLE_MAX_DIST_SQ`). A non-finite value
    /// (`f64::INFINITY`, the caller's vanilla/no-distance default) means
    /// "no gate".
    pub victim_attacker_dist_sq: f64,
}

/// Weapon-side data for the attack.
#[derive(Clone, Copy, Debug)]
pub struct WeaponInput<'a> {
    /// Components compound of the weapon ItemStack.
    pub components: Option<&'a Compound>,
    /// `Weapon` component (parsed). `None` when absent.
    pub weapon: Option<WeaponInfo>,
    /// Item name/id for `Item.getAttackDamageBonus`/`isAutoSpinAttack` paths —
    /// for our mace case it's `minecraft:mace`.
    pub item_name: Option<&'a str>,
    /// Item registry id (for tag checks: `swords` in `isSweepAttack`).
    pub item_id: Option<u32>,
    /// `has(DataComponents.WEAPON)` — whether to run `itemAttackInteraction`'s
    /// `hurtEnemy`/`postHurtEnemy` durability path (`ItemStack.hurtEnemy`
    /// checks `has(WEAPON)`).
    pub has_weapon_component: bool,
}

/// Result of a successful `Player.attack`.
#[derive(Clone, Debug)]
pub struct AttackResult {
    /// `wasHurt` — whether the target took damage at all.
    pub hit: bool,
    /// Pre-enchant base damage (`attribute value * baseDamageScaleFactor`).
    pub base_damage: f32,
    /// Enchantment-scaled bonus (`magicBoost = scale * (enchanted - base_damage)`).
    pub magic_boost: f32,
    /// Final damage dealt to the target (`baseDamage + magicBoost + bonuses`, post crit multiplier).
    pub total_damage: f32,
    /// `fullStrengthAttack` (attackStrengthScale > 0.9).
    pub full_strength: bool,
    /// `criticalAttack` — `fullStrength && canCriticalAttack` (×1.5).
    pub critical: bool,
    /// `knockbackAttack` — sprint + full strength → `+0.5` knockback + knockback sound.
    pub knockback_attack: bool,
    /// `sweepAttack` — `fullStrength && !crit && !knockback && onGround && speed < 2.5*moveSpeed && sword`.
    pub sweep: bool,
    /// Sweep damage to each bystander (full `getEnchantedDamage` on the sweep base).
    pub sweep_damage: f32,
    /// The knockback amount passed to `causeExtraKnockback` (enchant knockback/2 + sprint 0.5 when knockbackAttack).
    pub knockback_amount: f32,
    /// Attack strength scale (`getAttackStrengthScale(0.5)`).
    pub attack_strength: f32,
    /// Shield-disable ticks the attacker may apply to a blocking victim
    /// (`seconds_to_disable_blocking` × `disable_cooldown_scale`).
    /// 0 when the victim isn't blocking or the weapon doesn't disable.
    pub shield_disable_ticks: i32,
    /// Durability damage to apply to the weapon (`item_damage_per_attack` on `hurtEnemy` + `postHurtEnemy` when target was hit).
    pub weapon_durability_damage: i32,
    /// `EnchantmentHelper.doPostAttackEffectsWithItemSource` outcomes —
    /// fire_aspect ignite ticks, thorns damage, etc. Each entry is a
    /// `(enchanted → affected → outcome)` triple already resolved.
    pub post_attack: Vec<enchant::PostAttackOutcome>,
}

/// `Player.getCurrentItemAttackStrengthDelay` (`Player`) —
/// `1/attackSpeed * 20`.
pub fn attack_strength_delay(attack_speed: f64) -> f32 {
    (1.0 / attack_speed * 20.0) as f32
}

/// `Player.getAttackStrengthScale(0.5)` (`Player`).
/// `attackStrengthTicker` = ticks since `resetAttackStrengthTicker` (each
/// swing start); the `0.5` is the partial-tick interpolation.
pub fn attack_strength_scale(attack_strength_ticks: i32, attack_speed: f64) -> f32 {
    clamp(
        (attack_strength_ticks as f32 + 0.5) / attack_strength_delay(attack_speed),
        0.0,
        1.0,
    )
}

/// `Player.baseDamageScaleFactor` (`Player`):
/// `0.2 + strength²·0.8`.
pub fn base_damage_scale(attack_strength: f32) -> f32 {
    0.2 + attack_strength * attack_strength * 0.8
}

/// `Player.canCriticalAttack` (`Player`):
/// `fallDistance > 0 && !onGround && !onClimbable && !inWater &&
/// !isMobilityRestricted && !isPassenger && target instanceof LivingEntity
/// && !isSprinting`.
pub fn can_critical_attack(attacker: &AttackerInput, victim_is_living: bool) -> bool {
    attacker.fall_distance > 0.0
        && !attacker.on_ground
        && !attacker.on_climbable
        && !attacker.in_water
        && !attacker.blinded
        && !attacker.passenger
        && victim_is_living
        && !attacker.sprinting
}

/// `Player.isSweepAttack` (`Player`):
/// `fullStrength && !crit && !knockback && onGround &&
/// knownMovement.horizontalDistanceSqr < (speed*2.5)² && item is #swords`.
/// `item_is_sword` is supplied by the caller (item id in `minecraft:swords`
/// tag).
pub fn is_sweep_attack(
    attacker: &AttackerInput,
    full_strength: bool,
    crit: bool,
    knockback: bool,
    item_is_sword: bool,
) -> bool {
    if !(full_strength && !crit && !knockback && attacker.on_ground) {
        return false;
    }
    let max_speed = attacker.movement_speed * 2.5;
    if attacker.known_movement_sq >= max_speed * max_speed {
        return false;
    }
    item_is_sword
}

/// `LivingEntity.getKnockback` (`LivingEntity`) —
/// `attack_knockback` attribute + enchant `knockback` field, divided by 2.
/// `weapon` is the attacker's weapon components.
pub fn get_knockback(
    reg: &Enchantments,
    attacker: &AttackerInput,
    weapon_components: Option<&Compound>,
    victim: EntityQuery,
    damage_source: DamageQuery,
) -> f32 {
    let mut kb = attacker.attack_knockback;
    if let Some(components) = weapon_components {
        kb = enchant::modify_knockback(reg, components, victim, damage_source, kb);
    }
    kb / 2.0
}

/// `Player.causeExtraKnockback` (`Player`): applies knockback
/// velocity to the target and reduces attacker momentum by 0.6 horizontal.
/// `victim_pos`/`attacker_yaw_deg` supply direction. Returns the new
/// `(attacker_vel, victim_vel)` — the caller writes them back.
pub fn cause_extra_knockback(
    knockback_amount: f32,
    attacker_yaw_deg: f32,
    attacker_vel: (f64, f64, f64),
    victim: &mut VictimInput,
    victim_knockback_resistance: f32,
    victim_on_ground: bool,
    rand: &mut dyn Rand,
) -> (f64, f64, f64, f64, f64, f64) {
    let (mut ax, ay, mut az) = (attacker_vel.0, attacker_vel.1, attacker_vel.2);
    let mut vv = victim.velocity;
    if knockback_amount > 0.0 {
        // `LivingEntity`: `Mth.sin(getYRot() * 0.017453292F)`, a float product, then the table.
        let rad = attacker_yaw_deg * 0.017_453_292_f32;
        let sin = f64::from(crate::mth::sin(f64::from(rad)));
        let cos = f64::from(crate::mth::cos(f64::from(rad)));
        if victim.is_living {
            vv = damage::knockback_velocity(
                knockback_amount,
                sin, // vanilla: Mth.sin(yRot*deg→rad) → x component is `sin`
                -cos, // vanilla: `-Mth.cos(yRot*deg→rad)` → z component is `-cos`
                victim_knockback_resistance as f64,
                victim_on_ground,
                vv,
                rand,
            );
        } else {
            // `entity.push(-sin*kb, 0.1, cos*kb)` — non-living targets.
            vv.0 += -sin * knockback_amount as f64;
            vv.1 += 0.1;
            vv.2 += cos * knockback_amount as f64;
        }
        ax *= 0.6;
        az *= 0.6;
        // `setSprinting(false)` — flag for the caller.
    }
    (ax, ay, az, vv.0, vv.1, vv.2)
}

/// `MaceItem.canSmashAttack` (`MaceItem`):
/// `fallDistance > 1.5 && !isFallFlying`.
pub fn can_smash_attack(attacker: &AttackerInput) -> bool {
    attacker.fall_distance > 1.5 && !attacker.fall_flying
}

/// `MaceItem.getAttackDamageBonus` (`MaceItem`).
/// `fall_distance` is the attacker's; `smash_damage_per_fallen_block`
/// (density) comes from the weapon's enchantment component.
/// Returns the *bonus* over the mace's base damage — vanilla returns this
/// value to be added to `baseDamage` inside `Player.attack`.
pub fn mace_attack_bonus(
    reg: &Enchantments,
    weapon_components: Option<&Compound>,
    attacker: &AttackerInput,
    victim: EntityQuery,
    damage_source: DamageQuery,
) -> f32 {
    if !can_smash_attack(attacker) {
        return 0.0;
    }
    let fall = attacker.fall_distance;
    let smash = match weapon_components {
        Some(c) => enchant::modify_fall_based_damage(reg, c, victim, damage_source, 0.0),
        None => 0.0,
    };
    mace_bonus_total(fall, smash)
}

/// The arithmetic of `MaceItem.getAttackDamageBonus` (`MaceItem`) after the
/// `canSmashAttack` gate: `(float)(damage + modifyFallBasedDamage(...) * fallDistance)`. The
/// fall curve and the density term are doubles in Java (the float density widens before the
/// multiply), so the sum is taken in double and cast to float once.
pub fn mace_bonus_total(fall_distance: f64, smash_per_fallen_block: f32) -> f32 {
    (crate::projectile::mace_fall_damage_bonus(fall_distance)
        + smash_per_fallen_block as f64 * fall_distance) as f32
}

/// `Item.getAttackDamageBonus` default is 0; the mace overrides.
/// Callers dispatch on `item_name == "minecraft:mace"`.
pub fn item_attack_damage_bonus(
    reg: &Enchantments,
    weapon: &WeaponInput,
    attacker: &AttackerInput,
    victim: EntityQuery,
    damage_source: DamageQuery,
) -> f32 {
    match weapon.item_name {
        Some("minecraft:mace") => {
            mace_attack_bonus(reg, weapon.components, attacker, victim, damage_source)
        }
        _ => 0.0,
    }
}

/// The full `Player.attack` (`Player`) as a pure function.
/// `hurt_output` is the result of `damage::hurt` evaluated on the victim
/// (damage after armor/magic/absorption); pass it from the caller after
/// computing it with the same `DamageSource`.
///
/// This computes every number `Player.attack` derives — the caller applies
/// the returned `post_attack` outcomes, durability damage, shield-disable,
/// knockback, sweep damage, and writes back `attack_strength_ticks`,
/// `sprinting`, `last_hurt`, `damage_cooldown_time` as directed by
/// `AttackResult`/`HurtResult`.
pub fn player_attack(
    attacker: &AttackerInput,
    victim: &VictimInput,
    weapon: &WeaponInput,
    source: &DamageSource,
    // The enchanted-damage pass needs the victim's entity query + source view.
    enchant_registry: &Enchantments,
    rand: &mut dyn Rand,
) -> AttackResult {
    let mut r = AttackResult {
        hit: false,
        base_damage: 0.0,
        magic_boost: 0.0,
        total_damage: 0.0,
        full_strength: false,
        critical: false,
        knockback_attack: false,
        sweep: false,
        sweep_damage: 0.0,
        knockback_amount: 0.0,
        attack_strength: 0.0,
        shield_disable_ticks: 0,
        weapon_durability_damage: 0,
        post_attack: Vec::new(),
    };

    // `cannotAttack` — vanilla checks `isAttackable`/`skipAttackInteraction`;
    // the caller gates on `entity.isAttackable()`.
    let attack_strength = attack_strength_scale(attacker.attack_strength_ticks, attacker.attack_speed);
    r.attack_strength = attack_strength;

    // `baseDamage` — `getAttributeValue(ATTACK_DAMAGE)` or the
    // auto-spin-attack precomputed damage (`autoSpinAttackDmg`).
    let mut base_damage = if attacker.auto_spin_attack {
        attacker.auto_spin_attack_dmg
    } else {
        attacker.attack_damage
    };
    let weapon_components = weapon.components;
    let dmg_query = source.query();
    // `getEnchantedDamage` → `EnchantmentHelper.modifyDamage` on the weapon's
    // enchantments (`ServerPlayer.getEnchantedDamage` line 2205-2207).
    let enchanted_damage = match weapon_components {
        Some(c) => enchant::modify_damage(enchant_registry, c, victim.query, dmg_query, base_damage, rand),
        None => base_damage,
    };
    let magic_boost = attack_strength * (enchanted_damage - base_damage);
    // `attackVisualEffects(…, magicBoost)` (`Player`) reads it back for the magic crit.
    r.magic_boost = magic_boost;
    base_damage *= base_damage_scale(attack_strength);

    if base_damage > 0.0 || magic_boost > 0.0 {
        let full_strength = attack_strength > 0.9;
        r.full_strength = full_strength;
        // `knockbackAttack` — sprint + full strength.
        let knockback_attack = attacker.sprinting && full_strength;
        r.knockback_attack = knockback_attack;
        // `getAttackDamageBonus` — mace smash.
        base_damage += item_attack_damage_bonus(enchant_registry, weapon, attacker, victim.query, dmg_query);
        let critical = full_strength && can_critical_attack(attacker, victim.is_living);
        r.critical = critical;
        if critical {
            base_damage *= 1.5;
        }
        let total_damage = base_damage + magic_boost;
        r.total_damage = total_damage;
        // `isSweepAttack` — needs `item in #swords`; caller resolves.
        let item_is_sword = weapon
            .item_id
            .is_some_and(|id| mc_data::tags::item_contains("swords", id as u16));
        r.sweep = is_sweep_attack(attacker, full_strength, critical, knockback_attack, item_is_sword);

        // The actual hurt pipeline must run for the hit to register; the
        // caller evaluates `damage::hurt` with the same source/damage and
        // passes the `HurtResult` back in (or treats `wasHurt = dealt > 0`).
        // For attack bookkeeping we assume the hit lands (vanilla only
        // skips knockback/sweep when `wasHurt` is false).
        r.hit = true;

        // `getKnockback` (`LivingEntity`).
        let mut kb = get_knockback(enchant_registry, attacker, weapon_components, victim.query, dmg_query);
        if knockback_attack {
            kb += 0.5;
        }
        r.knockback_amount = kb;

        // `doSweepAttack` (`Player`): each nearby living target
        // takes `1 + sweeping_damage_ratio * baseDamage` scaled by
        // `attackStrength`, then knockback 0.4 in attacker's facing direction.
        if r.sweep {
            let sweep_base = 1.0 + attacker.sweeping_damage_ratio * base_damage;
            let enchanted_sweep = match weapon_components {
                Some(c) => enchant::modify_damage(enchant_registry, c, victim.query, dmg_query, sweep_base, rand),
                None => sweep_base,
            };
            r.sweep_damage = enchanted_sweep * attack_strength;
        }

        // `itemAttackInteraction` → `postHurtEnemy` — weapon durability cost.
        if weapon.has_weapon_component {
            if let Some(w) = weapon.weapon {
                r.weapon_durability_damage = w.item_damage_per_attack;
            }
        }

        // `blockUsingItem` → shield disable (`Player`):
        // only when the victim was blocking with a `BlocksAttacks` item.
        // Paper `LivingEntity` #28 also requires the direct entity
        // to be within `Mth.square(200.0)` of the victim.
        if victim.is_using_item
            && victim.blocks_attacks.is_some()
            && attacker.weapon_is_active
            && damage::shield_disable_in_range(victim.victim_attacker_dist_sq)
        {
            let seconds = weapon
                .weapon
                .map(|w| w.disable_blocking_for_seconds)
                .unwrap_or(0.0);
            if seconds > 0.0 {
                if let Some(ba) = &victim.blocks_attacks {
                    r.shield_disable_ticks = damage::disable_blocking_ticks(ba, seconds);
                }
            }
        }

        // `doPostAttackEffectsWithItemSource` — fire aspect and the other weapon-side `post_attack` effects. The victim's
        // armour (thorns) is walked when the hit lands, against the armour as it is then (`enchant::victim_post_attack_effects`).
        r.post_attack = enchant::post_attack_effects(enchant_registry, weapon_components, victim.query, dmg_query, rand);
    }

    r
}

/// `Player.attack` end-to-end helper: computes the hurt output itself by
/// forwarding to `damage::hurt` with a caller-built `HurtInput` filled with
/// victim-side data. `victim_input` is only needed for the pre-hurt
/// context (armor value, toughness, resistance, blocking state); the
/// `health`/`absorption`/`dead`/`invulnerable` fields belong to the same
/// victim `HurtInput` — pass them via `hurt_input`.
///
/// Returns `(attack_result, hurt_result)` so the caller can apply health
/// drain + knockback + post-attack effects + weapon durability + shield
/// cooldown in one place.
pub fn player_attack_full(
    attacker: &AttackerInput,
    victim: &mut VictimInput,
    weapon: &WeaponInput,
    source: &DamageSource,
    hurt_input: &mut damage::HurtInput,
    enchant_registry: &Enchantments,
    rand: &mut dyn Rand,
) -> (AttackResult, damage::HurtResult) {
    let mut attack = player_attack(attacker, victim, weapon, source, enchant_registry, rand);
    // Difficulty scaling is a player-only thing; mob path passes Normal.
    let total = attack.total_damage;
    let dmg = if victim.is_living && victim.query.is_player {
        damage::scale_player_damage(total, source, hurt_input.difficulty)
    } else {
        total
    };
    hurt_input.damage = dmg;
    let hurt = damage::hurt(hurt_input);
    attack.hit = hurt.success;
    (attack, hurt)
}

// ---------------------------------------------------------------------------
// Small helpers used by Player internals
// ---------------------------------------------------------------------------

/// `ItemStack.postHurtEnemy` (`ItemStack`) — the
/// `weapon.itemDamagePerAttack` durability cost after a successful hit.
/// `hurtEnemy` handles the tool/material part; `postHurtEnemy` the weapon part.
pub fn weapon_durability_cost(weapon: Option<WeaponInfo>) -> i32 {
    weapon.map(|w| w.item_damage_per_attack).unwrap_or(0)
}

/// `BlocksAttacks.hurtBlockingItem` — durability damage to the shield from a
/// blocked hit. `dealtDamage` = the damage that hit (post `resolveBlockedDamage`).
/// Returns `itemDamage.apply(dealt)` (default `floor(base + factor·d)`,
/// vanilla shield's default is threshold=1, base=0, factor=1 → `floor(d)`).
pub fn shield_durability_cost(ba: &damage::BlocksAttacks, dealt: f32) -> i32 {
    ba.item_damage.apply(dealt)
}

/// `Player.getSecondsToDisableBlocking` end-to-end:
/// `weapon.disableBlockingForSeconds` when `weaponItem == activeItem`.
/// Vanilla's `disable` additionally multiplies by the victim's
/// `blocks_attacks.disable_cooldown_scale` — `disable_blocking_ticks` does
/// that; this returns the raw `seconds` for the caller.
pub fn seconds_to_disable_blocking(weapon: Option<WeaponInfo>, is_active: bool) -> f32 {
    damage::seconds_to_disable_blocking(weapon, is_active)
}

/// The `itemDamage.apply` default when the item has `blocks_attacks` but no
/// `item_damage` key (`ItemDamageFunction.DEFAULT` = `threshold=1, base=0,
/// factor=1`).
pub const DEFAULT_ITEM_DAMAGE: damage::ItemDamageFunction = damage::ItemDamageFunction {
    threshold: 1.0,
    base: 0.0,
    factor: 1.0,
};

/// `Attributes.DEFAULT_ATTACK_SPEED` (4.0).
pub const DEFAULT_ATTACK_SPEED: f64 = 4.0;

#[cfg(test)]
mod tests {
    use super::*;

    /// `MaceItem.getAttackDamageBonus` (`MaceItem`): the curve and the density term are
    /// summed in double and cast once. Pins the formula; the f64/f32 split only differs in the last bit.
    #[test]
    fn mace_bonus_total_sums_in_double_then_casts() {
        // 2.5 blocks is in the first band (4 * d up to 3 blocks).
        let fall = 2.5_f64;
        let smash = 0.5_f32;
        assert_eq!(mace_bonus_total(fall, smash), (4.0 * fall + smash as f64 * fall) as f32);
        // Above 3 blocks the curve is 12 + 2(d-3): 3.3 blocks with 0.5/block density is 12.6 + 1.65.
        assert_eq!(mace_bonus_total(3.3, smash), (12.0 + 2.0 * (3.3 - 3.0) + smash as f64 * 3.3) as f32);
        // Curve bands: 12 + 2(d-3) above 3 blocks, 22 + (d-8) above 8 blocks.
        assert_eq!(mace_bonus_total(5.0, 0.0), 16.0);
        assert_eq!(mace_bonus_total(10.0, 0.0), 24.0);
    }
}
