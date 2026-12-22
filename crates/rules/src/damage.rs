//! Damage pipeline — port of `LivingEntity.hurtServer` +
//! `Player.hurtServer` + `CombatRules` + `BlocksAttacks`/`Weapon` components,
//! as pure functions over plain data.
//!
//! Sources: `vanilla-reference`
//! (hurtServer 1155-1281, applyItemBlocking 1283-1320, blockUsingItem
//! 1353-1359, getDamageAfterArmorAbsorb 1870-1877, getDamageAfterMagicAbsorb
//! 1879-1920, actuallyHurt 1922-1941, knockback 1612-1635),
//! `vanilla-reference`
//! (hurtServer 678-709, blockUsingItem 711-720, hurtArmor 737-745),
//! `vanilla-reference,DamageScaling,
//! DamageSource,DamageType} Java`,
//! `vanilla-reference,Weapon} Java`.
//!
//! Damage-type tags resolve through `mc_data::tags` on the
//! `minecraft:damage_type` synced registry (`synced::entry_id` → index;
//! tag tables use those indices).

use mc_data::{synced, tags};
use mc_nbt::{Compound, Tag};

use crate::attributes::EquipmentSlot;
use crate::enchant::{self, DamageQuery, Enchantments, EntityQuery, Rand};

/// `Mth.clamp` float (`Mth`).
#[inline]
pub fn clamp(v: f32, min: f32, max: f32) -> f32 {
    if v.is_nan() {
        return f32::NAN;
    }
    if v < min {
        min
    } else {
        v.min(max)
    }
}

// ---------------------------------------------------------------------------
// Damage types
// ---------------------------------------------------------------------------

/// `DamageScaling` (`DamageScaling`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DamageScaling {
    /// `never` — no difficulty scaling.
    #[default]
    Never,
    /// `when_caused_by_living_non_player` — scales only when
    /// `causingEntity instanceof LivingEntity && !(causingEntity instanceof Player)`
    /// (`DamageSource.scalesWithDifficulty` line ~95).
    WhenCausedByLivingNonPlayer,
    /// `always`.
    Always,
}

/// Decoded `minecraft:damage_type` synced-registry payload
/// (`DamageType.DIRECT_CODEC`): `message_id`, `scaling`, `exhaustion`,
/// `effects`, `death_message_type`. Tag membership is consulted lazily via
/// `is(tag_name)`.
#[derive(Clone, Debug, Default)]
pub struct DamageType {
    /// Synced-registry index (`entry_id` in `minecraft:damage_type`).
    pub id: u16,
    /// e.g. `minecraft:player_attack`.
    pub name: &'static str,
    /// `message_id` field — `player` etc. (used in death messages).
    pub msg_id: String,
    pub scaling: DamageScaling,
    /// `getFoodExhaustion()` (`DamageSource.getFoodExhaustion`).
    pub exhaustion: f32,
    /// `effects` field (`DamageEffects`: `hurt|thorns|drowning|burning|
    /// poking|freezing`; only the name is kept — the engine picks sounds).
    pub effects: String,
    /// `death_message_type` (`DeathMessageType`: `default`,
    /// `fall_variants`, `intentional_game_design`) — `CombatTracker
    /// .getDeathMessage` switches on it.
    pub death_message_type: DeathMessageType,
}

/// `DeathMessageType` (`DamageType.DeathMessageType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DeathMessageType {
    #[default]
    Default,
    FallVariants,
    IntentionalGameDesign,
}

/// Lazily-parsed `minecraft:damage_type` registry.
static DAMAGE_TYPES: std::sync::LazyLock<Vec<DamageType>> = std::sync::LazyLock::new(|| {
    let reg = synced::ALL
        .iter()
        .find(|r| r.name == "minecraft:damage_type")
        .expect("minecraft:damage_type missing from synced registries");
    reg.entries
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut t = DamageType {
                id: i as u16,
                name,
                msg_id: String::new(),
                scaling: DamageScaling::Never,
                exhaustion: 0.0,
                effects: "hurt".to_string(),
                death_message_type: DeathMessageType::Default,
            };
            if let Ok(Tag::Compound(c)) = mc_nbt::snbt::parse(reg.data[i]) {
                if let Some(m) = c.get_str("message_id") {
                    t.msg_id = m.to_string();
                }
                t.scaling = match c.get_str("scaling") {
                    Some("when_caused_by_living_non_player") => {
                        DamageScaling::WhenCausedByLivingNonPlayer
                    }
                    Some("always") => DamageScaling::Always,
                    _ => DamageScaling::Never,
                };
                if let Some(e) = c.get("exhaustion").and_then(Tag::as_f64) {
                    t.exhaustion = e as f32;
                }
                if let Some(e) = c.get_str("effects") {
                    t.effects = e.to_string();
                }
                t.death_message_type = match c.get_str("death_message_type") {
                    Some("fall_variants") => DeathMessageType::FallVariants,
                    Some("intentional_game_design") => DeathMessageType::IntentionalGameDesign,
                    _ => DeathMessageType::Default,
                };
            }
            t
        })
        .collect()
});

/// `minecraft:damage_type` synced registry, decoded once.
pub fn damage_types() -> &'static [DamageType] {
    &DAMAGE_TYPES
}

/// `damage_type(name)` → decoded def (index into `minecraft:damage_type`).
pub fn damage_type(name: &str) -> Option<DamageType> {
    let id = synced::entry_id("minecraft:damage_type", name)
        .or_else(|| synced::entry_id("minecraft:damage_type", &format!("minecraft:{name}")))?;
    damage_types().get(id as usize).cloned()
}

/// `DamageTypeHolder.is(tag)` — tag lookup on `minecraft:damage_type`.
pub fn damage_type_is(tag_name: &str, damage_type_id: u16) -> bool {
    tags::contains("minecraft:damage_type", tag_name, damage_type_id)
}

impl DamageType {
    /// `DamageSource.is(TagKey<DamageType>)`.
    #[inline]
    pub fn is(&self, tag_name: &str) -> bool {
        damage_type_is(tag_name, self.id)
    }
    /// `DamageSource.is(ResourceKey)` — exact type name match.
    #[inline]
    pub fn is_type(&self, name: &str) -> bool {
        self.name == name || strip_ns(self.name) == strip_ns(name)
    }
}

fn strip_ns(s: &str) -> &str {
    s.strip_prefix("minecraft:").unwrap_or(s)
}


// ---------------------------------------------------------------------------
// DamageSource model
// ---------------------------------------------------------------------------

/// `DamageSource` (`DamageSource`) — what the pipeline needs.
///
/// `Default` is the "no source" shape the port's own tests build a partial
/// source from (`ty` and the entity fields are always set explicitly).
#[derive(Clone, Debug, Default)]
pub struct DamageSource<'a> {
    /// The damage type (from `damage_types()`/`damage_type(name)`).
    pub ty: DamageType,
    /// `source.getEntity()` — causing entity (`causingEntity` field).
    pub causing: Option<EntityQuery<'a>>,
    /// `source.getDirectEntity()` — direct entity (`directEntity`).
    pub direct: Option<EntityQuery<'a>>,
    /// `source.getDirectEntity().getType()` — the direct entity's registry
    /// name, when the caller knows it without building a full
    /// [`EntityQuery`] (the blast paths carry only the source eid). `None`
    /// when the caller has no entity-typed damager.
    pub direct_type_name: Option<&'static str>,
    /// `DamageSource.sourcePositionRaw()` (`DamageSource`): the explicit
    /// position the damage was built with, sent in `ClientboundDamageEventPacket`.
    /// `None` for `playerAttack`/`mobAttack` (`DamageSources`).
    pub source_position: Option<(f64, f64, f64)>,
    /// `source.getDirectEntity().position()` — the fallback of
    /// [`DamageSource::effective_source_position`]; never sent on the wire.
    pub direct_position: Option<(f64, f64, f64)>,
    /// `source.isDirect()` — `causingEntity == directEntity`. When `None`,
    /// derived as `causing == direct` pointer-equality; here we take the
    /// caller's boolean directly (both refs may be Some but distinct).
    pub is_direct: Option<bool>,
    /// `source.getWeaponItem()` — the weapon's components compound for
    /// `modifyArmorEffectiveness`/breach (`EnchantmentHelper` reads it).
    pub weapon_components: Option<&'a Compound>,
    /// `directEntity.getWeaponItem()` item name (for `getWeaponItem() != null`
    /// check — vanilla uses item presence as the condition, not the damage
    /// source itself).
    pub direct_has_weapon: bool,
    /// `source.getDirectEntity() instanceof AbstractArrow` with
    /// `pierceLevel > 0` (`BlocksAttacks.applyItemBlocking` line 1295).
    pub direct_is_piercing_arrow: bool,
    /// `source.getDirectEntity() instanceof Projectile` — the projectile's
    /// HORIZONTAL delta movement (`Projectile
    /// .calculateHorizontalHurtKnockbackDirection`, `Projectile`).
    /// `LivingEntity.hurtServer` uses it as the hurt-knockback
    /// direction (negated, then re-normalized by `knockback`); `None` falls
    /// back to the source position delta.
    pub direct_projectile_velocity: Option<(f64, f64)>,
    /// `causing instanceof LivingEntity && !(causing instanceof Player)`
    /// — needed for `scalesWithDifficulty` (WHEN_CAUSED_BY_LIVING_NON_PLAYER).
    pub causing_is_living_non_player: bool,
    /// `source.getEntity() instanceof ServerPlayer` (for stats / death msg).
    /// `source.getEntity() instanceof ServerPlayer` (for stats / death msg).
    pub causing_is_player: bool,
    /// The direct entity's network id when the caller built the
    /// source from a live projectile (`source.getDirectEntity()`
    /// resolved to the fireball/arrow/trident eid). `None` for
    /// melee/environment sources — the scenario damage seam
    /// (`GameMode::on_entity_damage`) passes it through so a
    /// scenario can key per-projectile state on it.
    pub direct_eid: Option<i32>,
    /// `LootContextParams.ORIGIN` of the damage context
    /// (`Enchantment.damageContext`, `Enchantment`: the
    /// VICTIM's position) — the world weather/sky state the weapon's
    /// post-attack conditions read (channeling needs a thunderstorm).
    /// `None` when the caller has no world view; those predicates then
    /// fail closed.
    pub location: Option<enchant::LocationQuery>,
}

impl<'a> DamageSource<'a> {
    /// `DamageSource.isDirect()` — `causingEntity == directEntity`
    /// (`DamageSource`).
    pub fn is_direct(&self) -> bool {
        match self.is_direct {
            Some(v) => v,
            None => self.causing.is_some() && self.causing == self.direct,
        }
    }

    /// `DamageSource.getSourcePosition()` (`DamageSource`): the raw
    /// `damageSourcePosition` when set, else the direct entity's position. The
    /// wire packet carries only `source_position` (`sourcePositionRaw()`).
    pub fn effective_source_position(&self) -> Option<(f64, f64, f64)> {
        self.source_position.or(self.direct_position)
    }

    /// `scalesWithDifficulty()` (`DamageSource`).
    pub fn scales_with_difficulty(&self) -> bool {
        match self.ty.scaling {
            DamageScaling::Never => false,
            DamageScaling::Always => true,
            DamageScaling::WhenCausedByLivingNonPlayer => self.causing_is_living_non_player,
        }
    }

    /// Tag check — `source.is(tag)` on the `damage_type` registry.
    #[inline]
    pub fn is(&self, tag_name: &str) -> bool {
        self.ty.is(tag_name)
    }

    /// `ItemStack.canBeHurtBy` (`ItemStack`): a
    /// `minecraft:damage_resistant` default component whose `types` tag
    /// matches this source makes the stack immune. Fire-resistant items
    /// (`Item.Properties.fireResistant`, `Item`) bind
    /// `#minecraft:is_fire`; nether-star / netherite-block bind
    /// `#minecraft:is_explosion` (`Items`).
    pub fn item_can_be_hurt_by(&self, item: mc_data::item::Item) -> bool {
        let Some(snbt) = item.components_snbt() else {
            return true;
        };
        if !snbt.contains("damage_resistant") {
            return true;
        }
        if snbt.contains("is_fire") && self.is("is_fire") {
            return false;
        }
        if snbt.contains("is_explosion") && self.is("is_explosion") {
            return false;
        }
        true
    }

    /// The `DamageSourcePredicate` view used by the enchant evaluator.
    pub fn query(&self) -> DamageQuery<'a> {
        DamageQuery {
            damage_type_id: Some(self.ty.id as u32),
            is_direct: Some(self.is_direct()),
            direct_entity: self.direct,
            attacker: self.causing,
            location: self.location,
        }
    }
}

// ---------------------------------------------------------------------------
// Shield blocking — BlocksAttacks component
// ---------------------------------------------------------------------------

/// Decoded `minecraft:blocks_attacks` component (`BlocksAttacks`).
#[derive(Clone, Debug)]
pub struct BlocksAttacks {
    /// `block_delay_seconds` (default 0).
    pub block_delay_seconds: f32,
    /// `disable_cooldown_scale` (default 1).
    pub disable_cooldown_scale: f32,
    /// `damage_reductions` list (`DamageReduction` records).
    pub damage_reductions: Vec<DamageReduction>,
    /// `item_damage` function.
    pub item_damage: ItemDamageFunction,
    /// `bypassed_by` damage-type tag name (e.g. `minecraft:bypasses_shield`).
    pub bypassed_by_tag: Option<String>,
    /// `block_sound` / `disabled_sound` — names only, engine picks the sound.
    pub block_sound: Option<String>,
    pub disable_sound: Option<String>,
}

/// `BlocksAttacks.DamageReduction` (`BlocksAttacks` record).
#[derive(Clone, Debug)]
pub struct DamageReduction {
    /// `horizontal_blocking_angle` degrees (default 90).
    pub horizontal_blocking_angle: f32,
    /// `type` — damage-type holder-set restriction, e.g.
    /// `#minecraft:burn_from_stepping` or an explicit id.
    pub type_tag: Option<String>,
    /// `base` — flat damage blocked before `factor` scaling.
    pub base: f32,
    /// `factor` — fraction of dealt damage blocked.
    pub factor: f32,
}

/// `BlocksAttacks.ItemDamageFunction` (`threshold, base, factor`).
#[derive(Clone, Copy, Debug)]
pub struct ItemDamageFunction {
    pub threshold: f32,
    pub base: f32,
    pub factor: f32,
}

impl ItemDamageFunction {
    /// `ItemDamageFunction.apply` — `damage < threshold ? 0 : floor(base +
    /// factor*damage)`.
    pub fn apply(&self, dealt_damage: f32) -> i32 {
        if dealt_damage < self.threshold {
            0
        } else {
            (self.base + self.factor * dealt_damage).floor() as i32
        }
    }
}

/// Parse the `blocks_attacks` component SNBT. `damage_reductions` defaults
/// to one `{horizontal_blocking_angle: 90, base: 0, factor: 1}` per vanilla
/// codec default (line ~36-38).
pub fn parse_blocks_attacks(tag: &Tag) -> Option<BlocksAttacks> {
    let c = tag.as_compound()?;
    let damage_reductions = match c.get_list("damage_reductions") {
        Some(list) => {
            let mut v = Vec::with_capacity(list.len());
            for e in list.iter() {
                let Some(rc) = e.as_compound() else { continue };
                v.push(DamageReduction {
                    horizontal_blocking_angle: rc
                        .get("horizontal_blocking_angle")
                        .and_then(Tag::as_f64)
                        .unwrap_or(90.0) as f32,
                    type_tag: rc.get_str("type").map(String::from),
                    base: rc.get("base").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
                    factor: rc.get("factor").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
                });
            }
            v
        }
        None => vec![DamageReduction {
            horizontal_blocking_angle: 90.0,
            type_tag: None,
            base: 0.0,
            factor: 1.0,
        }],
    };
    let item_damage = c
        .get_compound("item_damage")
        .map(|id| ItemDamageFunction {
            threshold: id.get("threshold").and_then(Tag::as_f64).unwrap_or(1.0) as f32,
            base: id.get("base").and_then(Tag::as_f64).unwrap_or(0.0) as f32,
            factor: id.get("factor").and_then(Tag::as_f64).unwrap_or(1.0) as f32,
        })
        .unwrap_or(ItemDamageFunction {
            threshold: 1.0,
            base: 0.0,
            factor: 1.0,
        });
    Some(BlocksAttacks {
        block_delay_seconds: c
            .get("block_delay_seconds")
            .and_then(Tag::as_f64)
            .unwrap_or(0.0) as f32,
        disable_cooldown_scale: c
            .get("disable_cooldown_scale")
            .and_then(Tag::as_f64)
            .unwrap_or(1.0) as f32,
        damage_reductions,
        item_damage,
        bypassed_by_tag: c.get_str("bypassed_by").map(String::from),
        block_sound: c.get_str("block_sound").map(String::from),
        disable_sound: c.get_str("disabled_sound").map(String::from),
    })
}

/// `BlocksAttacks.blockDelayTicks` — `Math.round(blockDelaySeconds*20)`.
pub fn block_delay_ticks(ba: &BlocksAttacks) -> i32 {
    (ba.block_delay_seconds * 20.0).round() as i32
}

/// `DamageReduction.resolve` (`BlocksAttacks` inner record): angle check
/// `angle > 0.017453292*horizontalBlockingAngle` → 0; then `clamp(base +
/// factor*dealt, 0, dealt)` subject to `type` HolderSet containing the
/// source type. `type` here is either `"minecraft:x"` or `"#tag"`.
fn damage_reduction_resolve(
    r: &DamageReduction,
    source: &DamageSource,
    dealt_damage: f32,
    angle: f64,
) -> f32 {
    // `0.017453292F * this.horizontalBlockingAngle` is a float product (`BlocksAttacks`),
    // widened to double for the comparison. `Mth.DEG_TO_RAD` is the float `0.017453292F` (`Mth`).
    let limit = (0.017_453_292_f32 * r.horizontal_blocking_angle) as f64;
    if angle > limit {
        return 0.0;
    }
    if let Some(t) = &r.type_tag {
        let in_set = if let Some(tag) = t.strip_prefix('#') {
            source.is(tag)
        } else {
            source.ty.is_type(t)
        };
        if !in_set {
            return 0.0;
        }
    }
    // `base`/`factor` are plain `Codec.FLOAT` in `BlocksAttacks`:
    // vanilla accepts NaN/Inf from a creative stack. Keep the sum finite.
    crate::mth::clamp_finite(r.base + r.factor * dealt_damage, 0.0, dealt_damage)
}

/// Paper `LivingEntity` #28 (`applyItemBlocking`): the shield is
/// only disabled when the direct entity is within `Mth.square(200.0)` — 200
/// blocks, i.e. `40000.0` squared — of the victim.
pub const SHIELD_DISABLE_MAX_DIST_SQ: f64 = 40000.0;

/// The Paper #28 range gate. A non-finite `dist_sq` (the default
/// `f64::INFINITY`, or a NaN position) means the caller has no distance
/// information — treat it as vanilla (no gate); otherwise require
/// `<= Mth.square(200.0)`.
#[inline]
pub fn shield_disable_in_range(dist_sq: f64) -> bool {
    !dist_sq.is_finite() || dist_sq <= SHIELD_DISABLE_MAX_DIST_SQ
}

/// `BlocksAttacks.resolveBlockedDamage` — sum of each reduction, clamped to
/// `[0, dealtDamage]`.
pub fn resolve_blocked_damage(
    ba: &BlocksAttacks,
    source: &DamageSource,
    dealt_damage: f32,
    angle: f64,
) -> f32 {
    let mut blocked = 0.0f32;
    for r in &ba.damage_reductions {
        blocked += damage_reduction_resolve(r, source, dealt_damage, angle);
    }
    crate::mth::clamp_finite(blocked, 0.0, dealt_damage)
}

/// `BlocksAttacks.disable` → `disableBlockingForTicks(base_seconds)`.
/// `seconds = base * disableCooldownScale; seconds>0 ? round(seconds*20) : 0`
/// (`BlocksAttacks` `disableBlockingForTicks`).
pub fn disable_blocking_ticks(ba: &BlocksAttacks, base_seconds: f32) -> i32 {
    let seconds = base_seconds * ba.disable_cooldown_scale;
    if seconds > 0.0 {
        (seconds * 20.0).round() as i32
    } else {
        0
    }
}

/// `LivingEntity.getItemBlockingWith` logic (LivingEntity):
/// the blocking item is the used item iff it has `blocks_attacks` and
/// `useElapsed >= blockDelayTicks`.
///
/// `use_elapsed_ticks` = `itemUseDuration - useItemRemaining` (caller
/// supplies — vanilla reads `useItem.getItem().getUseDuration(stack) -
/// useItemRemaining`).
/// `bypassed` = source's damage type is in the `bypassed_by` tag.
/// `piercing_arrow` = `directEntity instanceof AbstractArrow &&
/// pierceLevel>0` (line 1295-1297).
pub fn is_blocking(
    using: bool,
    block_elapsed_ticks: i32,
    ba: Option<&BlocksAttacks>,
    source: &DamageSource,
) -> bool {
    if !using {
        return false;
    }
    let Some(ba) = ba else { return false };
    // `bypassed_by` is a `#tag` holder set (`BlocksAttacks.bypassedBy`); `source.is` takes the bare tag name.
    if let Some(tag) = &ba.bypassed_by_tag {
        if source.is(tag.strip_prefix('#').unwrap_or(tag)) {
            return false;
        }
    }
    if source.direct_is_piercing_arrow {
        return false;
    }
    block_elapsed_ticks >= block_delay_ticks(ba)
}

/// `LivingEntity.applyItemBlocking` angle (LivingEntity): the horizontal unit vector from the victim to
/// the source (`Vec3.normalize`, ZERO below 1e-5, so a coincident source gives `acos(0)`), against
/// `calculateViewVector(0, yHeadRot)` (Entity) read through `Mth`'s sine table. The dot product may
/// exceed 1 by rounding; `acos` then gives NaN, which vanilla compares as "within the reduction angle".
pub fn blocking_angle(victim_x: f64, victim_z: f64, victim_yaw_deg: f32, source_x: f64, source_z: f64) -> f64 {
    // calculateViewVector(0, yRot): realYRot = -yRot * 0.017453292F; xCos = Mth.cos(0) = 1.0F and xSin = 0, so the
    // view is (ySin, 0, yCos). The float overloads `Mth.sin(float)`/`cos(float)` index the sine table by
    // rounding the float product to the nearest step (see `crate::mth::sin_f32`); widening into the
    // truncating double overloads diverges from the 26.4 oracle (92/250 block angles).
    let real_y_rot = -victim_yaw_deg * 0.017_453_292_f32;
    let view_x = f64::from(crate::mth::sin_f32(real_y_rot));
    let view_z = f64::from(crate::mth::cos_f32(real_y_rot));
    let dx = source_x - victim_x;
    let dz = source_z - victim_z;
    let dist = (dx * dx + dz * dz).sqrt();
    let (nx, nz) = if dist < 9.999_999_747_378_752e-6 { (0.0, 0.0) } else { (dx / dist, dz / dist) };
    (nx * view_x + nz * view_z).acos()
}

// ---------------------------------------------------------------------------
// hurt pipeline
// ---------------------------------------------------------------------------

/// `Difficulty` (`net.minecraft.world.Difficulty`) — only the fields the
/// scaling branch reads (`Player.hurtServer` lines 694-706).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Difficulty {
    Peaceful,
    Easy,
    #[default]
    Normal,
    Hard,
}

/// Per-entity equip-slot view the pipeline needs.
#[derive(Clone, Copy, Debug)]
pub struct ArmorPiece<'a> {
    pub slot: EquipmentSlot,
    /// Non-empty item; pass `None`/`None` for empty slots.
    pub components: Option<&'a Compound>,
    /// `itemStack.isDamageableItem()` (has `minecraft:max_damage` > 0).
    pub is_damageable: bool,
    /// `itemStack.canBeHurtBy(source)` — `damage_resistant` predicate.
    /// Pass `true` when unsure; the pipeline applies it.
    pub can_be_hurt: bool,
    /// `equippable.damageOnHurt` — `true` on armor-equippable pieces.
    pub equippable_damage_on_hurt: bool,
}

impl<'a> ArmorPiece<'a> {
    pub const fn empty(slot: EquipmentSlot) -> Self {
        ArmorPiece {
            slot,
            components: None,
            is_damageable: false,
            can_be_hurt: true,
            equippable_damage_on_hurt: false,
        }
    }
}

/// `Weapon` component fields (mace / swords etc. — `Weapon`).
#[derive(Clone, Copy, Debug, Default)]
pub struct WeaponInfo {
    /// `itemDamagePerAttack` (default 1 when `WEAPON` component present).
    pub item_damage_per_attack: i32,
    /// `disableBlockingForSeconds` (0 default; 5.0 on axes).
    pub disable_blocking_for_seconds: f32,
    /// `this.getWeaponItem().has(DataComponents.WEAPON)`.
    pub has_component: bool,
}

/// Decoded `minecraft:weapon` component.
pub fn parse_weapon(tag: &Tag) -> Option<WeaponInfo> {
    let c = tag.as_compound()?;
    Some(WeaponInfo {
        item_damage_per_attack: c.get("item_damage_per_attack").and_then(Tag::as_f64).unwrap_or(1.0) as i32,
        disable_blocking_for_seconds: c
            .get("disable_blocking_for_seconds")
            .and_then(Tag::as_f64)
            .unwrap_or(0.0) as f32,
        has_component: true,
    })
}

/// `getSecondsToDisableBlocking` (`LivingEntity`):
/// `weapon != null && weaponItem == activeItem` — pass `is_active` computed
/// from `attacker.getActiveItem() == attacker.getWeaponItem()`.
pub fn seconds_to_disable_blocking(weapon: Option<WeaponInfo>, is_active: bool) -> f32 {
    match weapon {
        Some(w) if is_active => w.disable_blocking_for_seconds,
        _ => 0.0,
    }
}

/// Full input to `hurt`.
pub struct HurtInput<'a> {
    /// Raw incoming damage (before shield/armor/etc.).
    pub damage: f32,
    /// Damage source view.
    pub source: DamageSource<'a>,
    /// Victim's `isInvulnerableTo(level, source)` — creative-mode / spectator
    /// / `out_of_world` checks done by the caller.
    pub invulnerable: bool,
    /// `isDeadOrDying`.
    pub dead: bool,
    /// `hasEffect(FIRE_RESISTANCE)` — used by the `is_fire` early-out.
    pub fire_resistance: bool,
    /// `isSleeping` — only causes a wake-up; returned for the engine.
    pub sleeping: bool,
    /// `LivingEntity.damageCooldownTime` (`LivingEntity`) — ticks until the hurt window reopens.
    pub damage_cooldown_time: i32,
    /// `LivingEntity.lastHurt` — damage of the last successful hit.
    pub last_hurt: f32,
    /// Armor attribute value + toughness (`getArmorValue` is `floor(attr)`).
    pub armor: f32,
    pub armor_toughness: f32,
    /// `getAbsorptionAmount`.
    pub absorption: f32,
    /// `hasEffect(RESISTANCE) → Some(amplifier)` else `None`.
    pub resistance_amplifier: Option<i32>,
    /// `is(EntityTypeTags.FREEZE_HURTS_EXTRA_TYPES)` — freeze ×5 branch.
    pub freeze_hurts_extra: bool,
    /// Helmet slot not empty (for `DAMAGES_HELMET` ×0.75 + `hurtHelmet`).
    pub helmet_present: bool,
    /// `isUsingItem` + elapsed ticks (`blockElapsed` arg of `is_blocking`).
    pub is_using_item: bool,
    pub block_elapsed_ticks: i32,
    /// `getUseItem()` `blocks_attacks` component (parsed by caller).
    pub blocks_attacks: Option<BlocksAttacks>,
    /// Equipment pieces whose armor applies (`getItemBySlot(ARMOR_SLOTS)`),
    /// with their components for enchantment evaluation. Order matters —
    /// vanilla iterates `EquipmentSlot.VALUES` (mainhand, offhand, feet,
    /// legs, chest, head, body). Pass `ArmorPiece::empty` for empty slots.
    pub armor_pieces: &'a [ArmorPiece<'a>],
    /// `damageSource.getEntity() == this` — `Witch.getDamageAfterMagicAbsorb`
    /// zeroes self-inflicted damage (`Witch`).
    pub self_inflicted: bool,
    /// `source.is(DamageTypeTags.WITCH_RESISTANT_TO)` on a witch — the
    /// `{magic, indirect_magic, sonic_boom, thorns}` set
    /// (`DamageTypeTagsProvider`) takes `×0.15`.
    pub witch_resistant: bool,
    /// The weapon's `components` for `modifyArmorEffectiveness` (breach).
    /// `None` if the direct entity has no weapon item.
    pub attacker_weapon_components: Option<&'a Compound>,
    /// Victim's position (used for knockback direction vs
    /// `source.source_position`/`direct` position).
    pub victim_pos: (f64, f64, f64),
    /// `source.getDirectEntity().distanceToSqr(victim)` — squared distance
    /// between the attacking direct entity and the victim.
    ///
    /// Paper `LivingEntity` #28: the shield is only disabled when
    /// [`shield_disable_in_range`] accepts this value — a finite distance
    /// must be `<= Mth.square(200.0)` (`SHIELD_DISABLE_MAX_DIST_SQ`).
    /// `f64::INFINITY` (non-finite) means "no distance information" and skips
    /// the gate (vanilla behavior; the caller reads the knob and fills the
    /// real distance on Paper).
    pub victim_attacker_dist_sq: f64,
    /// Victim's `yHeadRot` for blocking angle.
    pub victim_yaw_deg: f32,
    /// Difficulty for `Player.hurtServer` scaling (leave `Normal` on mobs).
    pub difficulty: Difficulty,
    /// `victim instanceof Player` — enables difficulty scaling + shield stat.
    pub is_player: bool,
    /// `isInvulnerableTo` is already applied; `isCreativePlayer` for stats.
    pub source_is_creative_player: bool,
    /// Enchantment level cache — the enchant registry (built once).
    pub enchantments: &'a Enchantments,
    /// RNG for `random_chance`/`remove_binomial`/`thorns` rolls.
    pub rand: &'a mut dyn Rand,
    /// Purpur `limit-armor` (`CombatRules`): vanilla/Paper cap
    /// the absorb formula at 20. `false` uses `f32::MAX`.
    pub armor_absorb_max: f32,
}

/// Outcome of `hurt`.
#[derive(Clone, Copy, Debug)]
pub struct HurtResult {
    /// Whether the hurt registered (`hurtServer` return value).
    pub success: bool,
    /// `tookFullDamage` — true when the hit bypassed the invulnerability
    /// window (not a partial top-up).
    pub took_full_damage: bool,
    /// Damage after every reduction that actually reached health
    /// (`dmg` in `actuallyHurt` after absorption).
    pub dealt: f32,
    /// Damage before armor/magic/absorption (post shield/difficulty).
    pub after_shield: f32,
    /// Damage absorbed by absorption hearts.
    pub absorbed: f32,
    /// Damage blocked by the shield (`damageBlocked`).
    pub blocked: f32,
    /// `blocked` flag for stats/animation (`blocked && damage > 0` etc.).
    pub was_blocked: bool,
    /// Whether to apply the `markHurt`/`hurtDuration`/`hurtTime` side effects.
    pub mark_hurt: bool,
    /// Whether to apply `knockback` to the victim (post-hit 0.4 knockback).
    pub apply_knockback: bool,
    /// `fullyBlocked = blocked && damage <= 0.0F` (LivingEntity in
    /// 26.3). A fully blocked hit skips `dealDefaultKnockback` (1250-1251) and
    /// the `blockedByItem` knockback (LivingEntity).
    pub fully_blocked: bool,
    /// Knockback direction vector `(xd, zd)` for `knockback(0.4, xd, zd)`.
    /// `None` when the source had no resolvable position.
    pub knockback_dir: Option<(f64, f64)>,
    /// `blockUsingItem` should run (`damageBlocked>0 && !is_projectile &&
    /// directEntity instanceof LivingEntity`) — i.e., axe-disable may fire.
    pub shield_disarmed_check: bool,
    /// Whether `broadcastDamageEvent`/`onBlocked` should fire (for sound).
    /// `true` = the block path (blocks_attacks.onBlocked), `false` = hurt.
    pub blocked_sound: bool,
    /// Whether the entity died (`isDeadOrDying` after `actuallyHurt`).
    /// Caller applies `die()`/totem.
    pub dead: bool,
    /// `hurtHelmet` should run (`DAMAGES_HELMET && helmet_present`).
    pub hurt_helmet: bool,
    /// Equipment-slot durability damage to apply per slot (player armor).
    /// `Vec` of `(EquipmentSlot, durabilityDamage)` — only for slots with
    /// a damageable, `equippable.damageOnHurt`, `canBeHurt` piece.
    /// `durabilityDamage = max(1, floor(damage/4))` (doHurtEquipment line 1858).
    pub armor_damage: [(EquipmentSlot, i32); 4],
    /// Number of `armor_damage` entries actually populated.
    pub armor_damage_len: usize,
    /// Whether `damageCooldownTime`/`lastHurt` were updated (engine writes back).
    pub last_hurt_written: f32,
    pub damage_cooldown_time_written: i32,
    /// `freeze` multiplier applied (for stats/debug).
    pub freeze_applied: bool,
    /// `bypasses_cooldown` source inside the invuln window.
    pub bypassed_cooldown: bool,
    /// `source.is(NO_KNOCKBACK)` — caller skips knockback when true.
    pub no_knockback: bool,
    /// The hurt reached the point where vanilla runs
    /// `resolveMobResponsibleForDamage`/`resolvePlayerResponsibleForDamage`
    /// (LivingEntity — after the invulnerability-window
    /// partial-damage rule; false when a hit was swallowed by the window
    /// or an earlier early-out). Callers record `lastHurtByPlayer` here.
    pub resolve_responsible: bool,
}

/// `hurtServer`/`actuallyHurt`/`getDamageAfterArmorAbsorb`/
/// `getDamageAfterMagicAbsorb` as one pure function.
///
/// Returns `HurtResult`; all mutation is described by the fields.
/// Caller supplies the RNG for `random_chance`/thorns.
pub fn hurt(input: &mut HurtInput) -> HurtResult {
    let mut out = HurtResult {
        success: false,
        took_full_damage: false,
        dealt: 0.0,
        after_shield: 0.0,
        absorbed: 0.0,
        blocked: 0.0,
        was_blocked: false,
        mark_hurt: false,
        apply_knockback: false,
        fully_blocked: false,
        knockback_dir: None,
        shield_disarmed_check: false,
        blocked_sound: false,
        dead: input.dead,
        hurt_helmet: false,
        armor_damage: [(EquipmentSlot::Mainhand, 0); 4],
        armor_damage_len: 0,
        last_hurt_written: input.last_hurt,
        damage_cooldown_time_written: input.damage_cooldown_time,
        freeze_applied: false,
        bypassed_cooldown: false,
        no_knockback: input.source.is("no_knockback"),
        resolve_responsible: false,
    };
    let source = input.source.clone();
    // `LivingEntity.hurtServer` opens with `isInvulnerableTo` (`LivingEntity`):
    // the caller's `isInvulnerableToBase` or a worn `damage_immunity`, checked before
    // `isDeadOrDying`.
    if input.invulnerable || damage_immune(input, &source) || input.dead {
        return out;
    }
    // `source.is(IS_FIRE) && hasEffect(FIRE_RESISTANCE)` → return false.
    if source.is("is_fire") && input.fire_resistance {
        return out;
    }
    let mut damage = input.damage.max(0.0);

    // --- shield blocking (LivingEntity) ---------------------
    let source_pos = source.effective_source_position();
    let damage_blocked = if is_blocking(
        input.is_using_item,
        input.block_elapsed_ticks,
        input.blocks_attacks.as_ref(),
        &source,
    ) {
        // `applyItemBlocking` computes the angle only for a blocking item (LivingEntity); with no
        // source position vanilla uses the float PI.
        let angle = match source_pos {
            Some((sx, _sy, sz)) => blocking_angle(input.victim_pos.0, input.victim_pos.2, input.victim_yaw_deg, sx, sz),
            None => std::f64::consts::PI as f32 as f64,
        };
        resolve_blocked_damage(input.blocks_attacks.as_ref().unwrap(), &source, damage, angle)
    } else {
        0.0
    };
    damage -= damage_blocked;
    out.blocked = damage_blocked;
    out.was_blocked = damage_blocked > 0.0;
    out.blocked_sound = out.was_blocked;
    out.shield_disarmed_check = damage_blocked > 0.0
        && !source.is("is_projectile")
        && source.direct.is_some_and(|e| e.entity_type_name.is_some() || e.entity_type_id.is_some())
        // Paper `LivingEntity` #28 — "Fix shield disable
        // inconsistency & Check distance in entity interactions": the direct
        // entity must be within `Mth.square(200.0)` (200 blocks, i.e. 40000.0
        // squared) of the victim. Callers that do not model the distance pass
        // `f64::INFINITY` (vanilla behavior).
        && shield_disable_in_range(input.victim_attacker_dist_sq);
    // `source.is(FREEZING) && is(FREEZE_HURTS_EXTRA_TYPES)` → damage *= 5.
    if source.is("is_freezing") && input.freeze_hurts_extra {
        damage *= 5.0;
        out.freeze_applied = true;
    }
    // `DAMAGES_HELMET` → hurtHelmet + 25% damage reduction.
    if source.is("damages_helmet") && input.helmet_present {
        out.hurt_helmet = true;
        damage *= 0.75;
    }
    if damage.is_nan() || damage.is_infinite() {
        damage = f32::MAX;
    }
    out.after_shield = damage;

    // --- invulnerability window / partial-damage rule ------------------------
    let bypass_cooldown = source.is("bypasses_cooldown");
    out.bypassed_cooldown = bypass_cooldown;
    if input.damage_cooldown_time > 10 && !bypass_cooldown {
        if damage <= input.last_hurt {
            return out;
        }
        out.took_full_damage = false;
        out.last_hurt_written = damage;
        // `actuallyHurt` with `damage - lastHurt`:
        apply_actual_hurt(input, damage - input.last_hurt, &source, &mut out);
    } else {
        out.took_full_damage = true;
        out.last_hurt_written = damage;
        out.damage_cooldown_time_written = 20;
        apply_actual_hurt(input, damage, &source, &mut out);
    }
    // `resolveMobResponsibleForDamage`/`resolvePlayerResponsibleForDamage`
    // run for every hurt that survived the window (partial damage too).
    out.resolve_responsible = true;
    out.mark_hurt = out.took_full_damage
        && !source.is("no_impact")
        && (!out.was_blocked || damage > 0.0);
    out.fully_blocked = out.was_blocked && damage <= 0.0;
    out.apply_knockback = out.took_full_damage && !out.no_knockback && !out.fully_blocked;
    // Knockback direction: projectile → `calculateHorizontalHurtKnockbackDirection`,
    // else `source.getSourcePosition() - victim.pos`. For our purposes a
    // projectile's direction ≈ its velocity horizontal (caller supplies the
    // projectile's own position as source_position); we return `(dx, dz)`.
    if out.apply_knockback {
        // `knockback()` normalizes (xd,0,zd) before scaling by the power —
        // emit the unit direction so callers' `* power` matches vanilla.
        out.knockback_dir = if let Some((vx, vz)) = source.direct_projectile_velocity {
            // Projectile: vanilla negates the projectile's velocity
            // (`xd = -vx`, `zd = -vz`) and `knockback` re-normalizes, so the
            // push is ALONG the flight (the arrow hit point is nearly on top
            // of the victim — a position delta is degenerate there).
            let len = (vx * vx + vz * vz).sqrt();
            if len > 1e-6 { Some((-vx / len, -vz / len)) } else { Some((0.0, 0.0)) }
        } else {
            source_pos.and_then(|(sx, _sy, sz)| {
                let (dx, dz) = (sx - input.victim_pos.0, sz - input.victim_pos.2);
                let len = (dx * dx + dz * dz).sqrt();
                // Near-zero direction → zero push (vanilla's `knockback`
                // rerolls a random direction; zero is the deterministic
                // analogue).
                if len > 1e-6 { Some((dx / len, dz / len)) } else { Some((0.0, 0.0)) }
            })
        };
    }
    out.dead = input.dead; // engine checks resulting health: dies = oldHealth - dealt <= 0
    out.success = !out.was_blocked || damage > 0.0;
    out
}

/// `Player.hurtServer` difficulty scaling (`Player`) — called
/// before `super.hurtServer`; damage is rewritten when the source scales.
pub fn scale_player_damage(damage: f32, source: &DamageSource, difficulty: Difficulty) -> f32 {
    if !source.scales_with_difficulty() {
        return damage;
    }
    match difficulty {
        Difficulty::Peaceful => 0.0,
        Difficulty::Easy => damage.min(damage / 2.0 + 1.0),
        Difficulty::Hard => damage * 3.0 / 2.0,
        Difficulty::Normal => damage,
    }
}

/// `getDamageAfterArmorAbsorb` + `getDamageAfterMagicAbsorb` +
/// `actuallyHurt` body (`LivingEntity`).
fn apply_actual_hurt(input: &mut HurtInput, mut dmg: f32, source: &DamageSource, out: &mut HurtResult) {
    // Armor (`LivingEntity` + `CombatRules.getDamageAfterAbsorb`
    // `CombatRules`). `hurtArmor` runs before the reduction.
    if !source.is("bypasses_armor") {
        hurt_armor(input, dmg, source, out);
        dmg = get_damage_after_absorb(input, dmg, source);
    }
    // Magic (`LivingEntity`).
    dmg = get_damage_after_magic_absorb(input, dmg, source);
    // Absorption (`actuallyHurt` line 1926-1928).
    let original = dmg;
    dmg = (dmg - input.absorption).max(0.0);
    out.absorbed = original - dmg;
    input.absorption = (input.absorption - out.absorbed).max(0.0);
    out.dealt = dmg;
}

/// `hurtArmor` for players (`Player` → `doHurtEquipment`
/// `LivingEntity`): each equipped armor slot takes
/// `max(1, floor(damage/4))` durability damage when the piece is damageable.
fn hurt_armor(input: &mut HurtInput, dmg: f32, _source: &DamageSource, out: &mut HurtResult) {
    if dmg <= 0.0 {
        return;
    }
    let durability_damage = (dmg / 4.0).floor().max(1.0) as i32;
    for piece in input.armor_pieces {
        if !piece.equippable_damage_on_hurt
            || !piece.is_damageable
            || !piece.can_be_hurt
            || !piece.slot.is_armor()
        {
            continue;
        }
        if out.armor_damage_len < out.armor_damage.len() {
            out.armor_damage[out.armor_damage_len] = (piece.slot, durability_damage);
            out.armor_damage_len += 1;
        }
    }
}

/// `CombatRules.getDamageAfterAbsorb` (`CombatRules`).
fn get_damage_after_absorb(input: &mut HurtInput, damage: f32, source: &DamageSource) -> f32 {
    let total_armor = input.armor.floor(); // getArmorValue → floor(attr)
    let armor_toughness = input.armor_toughness;
    let toughness = 2.0 + armor_toughness / 4.0;
    let real_armor = clamp(total_armor - damage / toughness, total_armor * 0.2, input.armor_absorb_max);
    let armor_fraction = real_armor / 25.0;
    let modified = if input.attacker_weapon_components.is_some() || source.direct_has_weapon {
        // `weaponItem != null && victim.level() instanceof ServerLevel` —
        // server-side always.
        let wpn = input.attacker_weapon_components.or(source.weapon_components);
        match wpn {
            Some(components) => clamp(
                enchant::modify_armor_effectiveness(
                    input.enchantments,
                    components,
                    EntityQuery {
                        is_player: input.is_player,
                        ..EntityQuery::default()
                    },
                    source.query(),
                    armor_fraction,
                ),
                0.0,
                1.0,
            ),
            None => armor_fraction,
        }
    } else {
        armor_fraction
    };
    damage * (1.0 - modified)
}

/// `getDamageAfterMagicAbsorb` (`LivingEntity` +
/// `CombatRules.getDamageAfterMagicAbsorb`).
fn get_damage_after_magic_absorb(
    input: &mut HurtInput,
    damage: f32,
    source: &DamageSource,
) -> f32 {
    // `Witch.getDamageAfterMagicAbsorb` (`Witch`) wraps the
    // `LivingEntity` pass: self-inflicted damage is zeroed and the
    // `#witch_resistant_to` damage types are scaled by `0.15`.
    let mut damage = damage;
    if input.self_inflicted {
        damage = 0.0;
    }
    if input.witch_resistant {
        damage *= 0.15;
    }
    if source.is("bypasses_effects") {
        return damage;
    }
    if let Some(amplifier) = input.resistance_amplifier {
        if !source.is("bypasses_resistance") {
            let absorb_value = (amplifier + 1) * 5;
            let absorb = 25 - absorb_value;
            let v = damage * absorb as f32;
            damage = (v / 25.0).max(0.0);
        }
    }
    if damage <= 0.0 {
        return 0.0;
    }
    if source.is("bypasses_enchantments") {
        return damage;
    }
    // `EnchantmentHelper.getDamageProtection` — sums `damage_protection`
    // across all matching-slot pieces.
    let victim = victim_query(input);
    let ep = enchantment_protection(input, victim, source);
    if ep > 0.0 {
        damage = combat_rules_magic_absorb(damage, ep, input.armor_absorb_max);
    }
    damage
}

/// `EnchantmentHelper.getDamageProtection` — walks `armor_pieces` and calls
/// `get_damage_protection` per piece, passing the piece's components as the
/// "enchanted item" context (all matching-slot enchants on every piece).
fn enchantment_protection(input: &mut HurtInput, victim: EntityQuery, source: &DamageSource) -> f32 {
    // Borrow the pieces as slot+components pairs.
    let mut total = 0.0f32;
    for piece in input.armor_pieces {
        let Some(components) = piece.components else { continue };
        // EnchantmentHelper.getDamageProtection runs over every equipment
        // slot, not just armor slots; pass any piece with enchantments.
        total += enchant::get_damage_protection(
            input.enchantments,
            &[(piece.slot, components)],
            victim,
            source.query(),
            &mut *input.rand,
        );
    }
    total
}

/// The victim view the enchantment evaluator gets from `hurt`: the player flag only, the rest
/// default (the same view `damage_protection` uses).
fn victim_query(input: &HurtInput) -> EntityQuery<'static> {
    EntityQuery { is_player: input.is_player, ..Default::default() }
}

/// `EnchantmentHelper.isImmuneToDamage` (`EnchantmentHelper`), the enchantment
/// half of `LivingEntity.isInvulnerableTo` (`LivingEntity`): a worn piece whose
/// `damage_immunity` effect matches this source makes the victim invulnerable.
fn damage_immune(input: &mut HurtInput, source: &DamageSource) -> bool {
    let victim = victim_query(input);
    for piece in input.armor_pieces {
        let Some(components) = piece.components else { continue };
        if enchant::is_immune_to_damage(input.enchantments, &[(piece.slot, components)], victim, source.query(), &mut *input.rand) {
            return true;
        }
    }
    false
}

/// `CombatRules.getDamageAfterMagicAbsorb` (`CombatRules`).
pub fn combat_rules_magic_absorb(damage: f32, total_magic_armor: f32, armor_absorb_max: f32) -> f32 {
    let real_armor = clamp(total_magic_armor, 0.0, armor_absorb_max);
    damage * (1.0 - real_armor / 25.0)
}

/// `knockback(power, xd, zd)` velocity update (`LivingEntity`).
/// `delta` is the entity's current velocity. Returns the new velocity.
/// `random` is `this.random` — used only when `(xd,zd)` is near-zero to pick
/// a random direction.
pub fn knockback_velocity(
    power: f32,
    xd: f64,
    zd: f64,
    knockback_resistance: f64,
    on_ground: bool,
    current_vel: (f64, f64, f64),
    rand: &mut dyn Rand,
) -> (f64, f64, f64) {
    let mut power = power as f64;
    power *= 1.0 - knockback_resistance;
    if power <= 0.0 {
        return current_vel;
    }
    let (mut xd, mut zd) = (xd, zd);
    while xd * xd + zd * zd < 9.999999747378752e-6 {
        // vanilla uses `random.nextDouble()`; our `Rand` is float-based —
        // compose two float draws.
        xd = (f64::from(rand.next_float()) - f64::from(rand.next_float())) * 0.01;
        zd = (f64::from(rand.next_float()) - f64::from(rand.next_float())) * 0.01;
    }
    let len = (xd * xd + zd * zd).sqrt();
    let delta_x = (xd / len) * power;
    let delta_z = (zd / len) * power;
    (
        current_vel.0 / 2.0 - delta_x,
        if on_ground {
            (current_vel.1 / 2.0 + power).min(0.4)
        } else {
            current_vel.1
        },
        current_vel.2 / 2.0 - delta_z,
    )
}

#[cfg(test)]
mod tests {
    use super::blocking_angle;

    /// The oracle compares `(float) angle` bits (`VanillaCombatOracle`).
    fn angle_bits(yaw: f32, sx: f64, sz: f64) -> u32 {
        (blocking_angle(0.5, 0.5, yaw, sx, sz) as f32).to_bits()
    }

    /// `VanillaCombatOracle` `block` cases (seed 2060869065098049205): the
    /// oracle angle bits below are reproducible only with the float
    /// overloads' nearest-step indexing — truncating the widened double
    /// products diverges on yaw 45 / 12.5 / 179.5 (92 of 250 cases).
    #[test]
    fn blocking_angle_matches_oracle_angles() {
        assert_eq!(angle_bits(45.0, 2.431852, -0.017638), 0x4027_8d36);
        assert_eq!(angle_bits(179.5, -1.240711, -0.484847), 0x3f86_0aa3);
        assert_eq!(angle_bits(12.5, 1.85118, -0.974555), 0x4027_8dea);
        assert_eq!(angle_bits(-30.0, 0.5, -1.5), 0x4027_8dbc);
        assert_eq!(angle_bits(270.0, -0.5, -1.232051), 0x4006_0a92);
        assert_eq!(angle_bits(359.25, 2.218813, -0.522586), 0x4006_09d6);
        assert_eq!(angle_bits(90.0, -1.5, 0.5), 0x0000_0000);
        // Coincident source: the zero vector normalizes to zero, `acos(0)`.
        assert_eq!(angle_bits(0.0, 0.5, 0.5), 0x3fc9_0fdb);
    }

    /// A dead-ahead source at yaw 359.25 rounds the dot product above 1;
    /// `acos` is NaN (the oracle prints `nan`, and NaN compares as within
    /// the reduction angle in `damage_reduction_resolve`).
    #[test]
    fn blocking_angle_is_nan_when_dot_overshoots() {
        assert!(blocking_angle(0.5, 0.5, 359.25, 0.526179, 2.499829).is_nan());
    }

    /// The float overloads round the product to the nearest table step:
    /// yaw 12.5 / 179.5 land one step below truncation (indices 63260 /
    /// 32859, not 63261 / 32860), yaw 45 lands exactly on 57344.
    #[test]
    fn float_trig_rounds_to_nearest_table_step() {
        let deg = 0.017_453_292_f32;
        assert_eq!(crate::mth::sin_f32(-12.5 * deg).to_bits(), 0xbe5d_ad40);
        assert_eq!(crate::mth::sin_f32(-179.5 * deg).to_bits(), 0xbc0e_f0cf);
        assert_eq!(crate::mth::cos_f32(-179.5 * deg).to_bits(), 0xbf7f_fd81);
        assert_eq!(crate::mth::sin_f32(-45.0 * deg).to_bits(), 0xbf35_04f3);
        assert_eq!(crate::mth::cos_f32(-45.0 * deg).to_bits(), 0x3f35_04f3);
    }
}
