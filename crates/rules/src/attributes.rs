//! Attributes: `AttributeInstance`/`AttributeMap` semantics ported from
//! `net.minecraft.world.entity.ai.attributes.{Attributes,AttributeInstance,
//! RangedAttribute,AttributeModifier}` plus item `attribute_modifiers`
//! component application (`net.minecraft.world.item.component.
//! ItemAttributeModifiers`) and the enchantment-driven `attributes` effect
//! component (`EnchantmentAttributeEffect`).
//!
//! All values are `f64` (vanilla uses `double`).

use mc_nbt::{Compound, Tag};

use crate::enchant;

/// One registered vanilla attribute definition
/// (`Attributes` — name, default, [min, max] sanitize range).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttributeDef {
    /// Registry name, e.g. `minecraft:max_health`.
    pub name: &'static str,
    /// `Attribute.getDefaultValue()`.
    pub default: f64,
    /// `RangedAttribute.getMinValue()`.
    pub min: f64,
    /// `RangedAttribute.getMaxValue()`.
    pub max: f64,
    /// `Attribute.isClientSyncable()` (`Attribute`) — the
    /// `.setSyncable(true)` each entry of `Attributes` carries. Only these
    /// instances ever reach a client: `AttributeMap.onAttributeModified` filters
    /// the dirty set on it (`AttributeMap`) and
    /// `getSyncableAttributes` filters the pairing list (`AttributeMap`).
    /// A per-attribute property here, as in vanilla — never a name list at the
    /// packet layer.
    pub syncable: bool,
    /// Position in [`ALL`], assigned by `defs!`. [`AttributeMap`] keys its slot table on it, so a definition
    /// must come from `ALL` (or a `defs!` constant), never a hand-built literal.
    pub index: usize,
}

/// `RangedAttribute.sanitizeValue` (`RangedAttribute`):
/// NaN → min, otherwise `Mth.clamp(value, min, max)`.
///
/// `Mth.clamp(double, double, double)` (`Mth`) is
/// `value < min ? min : Math.min(value, max)`: it never panics on an inverted
/// or NaN bound. Rust's `f64::clamp` does panic there (`min > max`, NaN
/// bound), and a Spigot cap reaches this function unvalidated — Spigot writes
/// the config value straight onto the `RangedAttribute` maximum
/// (`SpigotConfig.attributeMaxes`, `SpigotConfig`), so a
/// `settings.attribute.maxHealth.max` of `.nan` or `0` used to panic the tick
/// thread inside `AttributeInstance::calculate_value` (reached from `value_now`). A maximum that is not `>= min`
/// is unusable as an upper bound, so it applies none (vanilla's
/// `Math.min(value, NaN)` propagates NaN into the attribute instead; a NaN
/// health is strictly worse than an uncapped one and the loader warns about
/// the value — `beichen_paper::settings::validate_knobs`).
#[inline]
pub fn sanitize(def: &AttributeDef, value: f64) -> f64 {
    if value.is_nan() {
        return def.min;
    }
    if value < def.min {
        return def.min;
    }
    if !(def.max >= def.min) {
        return value;
    }
    value.min(def.max)
}

/// Spigot attribute-cap overrides — `Attributes` #0/#1/#2
/// (`org.spigotmc.SpigotConfig.{attackDamage,maxAbsorption,maxHealth,movementSpeed}`).
/// Spigot replaces the hardcoded maxima of `ATTACK_DAMAGE` (2048.0),
/// `MAX_ABSORPTION` (2048.0), `MAX_HEALTH` (1024.0) and `MOVEMENT_SPEED`
/// (1024.0) with the config values. The `defs!` table below keeps the vanilla
/// constants as `AttributeLimits::VANILLA`; a map built with the knob values
/// clamps those four attributes to the configured maximum instead
/// (`AttributeMap::set_limits`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AttributeLimits {
    /// Spigot `settings.attribute.attack-damage` (`SpigotConfig.attackDamage`).
    pub attack_damage: f64,
    /// Spigot `settings.attribute.max-absorption` (`SpigotConfig.maxAbsorption`).
    pub max_absorption: f64,
    /// Spigot `settings.attribute.max-health` (`SpigotConfig.maxHealth`).
    pub max_health: f64,
    /// Spigot `settings.attribute.movement-speed` (`SpigotConfig.movementSpeed`).
    pub movement_speed: f64,
}

impl AttributeLimits {
    /// Vanilla hardcoded maxima — the `Attributes`
    /// values carried by the `defs!` table. Also the Spigot/Paper defaults.
    pub const VANILLA: Self = Self {
        attack_damage: 2048.0,
        max_absorption: 2048.0,
        max_health: 1024.0,
        movement_speed: 1024.0,
    };

    /// The Spigot-capped maximum for `def`; `None` for attributes Spigot
    /// leaves alone (they keep `AttributeDef::max`).
    pub fn max_for(&self, def: &AttributeDef) -> Option<f64> {
        match def.name {
            "minecraft:attack_damage" => Some(self.attack_damage),
            "minecraft:max_absorption" => Some(self.max_absorption),
            "minecraft:max_health" => Some(self.max_health),
            "minecraft:movement_speed" => Some(self.movement_speed),
            _ => None,
        }
    }
}

impl Default for AttributeLimits {
    /// Vanilla maxima — a map built without a knob set keeps today's numbers.
    fn default() -> Self {
        Self::VANILLA
    }
}

// Order matches `BuiltInRegistries.ATTRIBUTE` insertion order in
// `Attributes`. Not protocol-visible, but stable and total.
macro_rules! defs {
    ($($const_name:ident : $name:literal, $default:expr, $min:expr, $max:expr, $syncable:literal;)*) => {
        /// All vanilla attributes in registry order (`Attributes`).
        pub const ALL: &[AttributeDef] = &[$( $const_name ),*];
        defs!(@consts 0usize; $($const_name : $name, $default, $min, $max, $syncable;)*);
    };
    // Each definition takes the next registry index, so `ALL[i].index == i`.
    (@consts $index:expr; ) => {};
    (@consts $index:expr; $const_name:ident : $name:literal, $default:expr, $min:expr, $max:expr, $syncable:literal; $($rest:tt)*) => {
        pub const $const_name: AttributeDef = AttributeDef {
            name: concat!("minecraft:", $name), default: $default, min: $min, max: $max,
            syncable: $syncable, index: $index,
        };
        defs!(@consts $index + 1; $($rest)*);
    };
}

defs! {
    // The trailing `true`/`false` is `Attribute.isClientSyncable()`
    // (`Attributes`, the `.setSyncable(true)` on each register call). The
    // eight without it are attack_damage, attack_knockback,
    // follow_range, knockback_resistance, spawn_reinforcements,
    // tempt_range, waypoint_transmit_range and
    // waypoint_receive_range — a client is never told about them.
    //
    // 26.2 additions (`Attributes`: air_drag_modifier,
    // below_name_distance, bounciness, friction_modifier,
    // name_tag_distance) — all syncable.
    AIR_DRAG_MODIFIER: "air_drag_modifier", 1.0, 0.0, 2048.0, true;
    ARMOR: "armor", 0.0, 0.0, 30.0, true;
    ARMOR_TOUGHNESS: "armor_toughness", 0.0, 0.0, 20.0, true;
    ATTACK_DAMAGE: "attack_damage", 2.0, 0.0, 2048.0, false;
    ATTACK_KNOCKBACK: "attack_knockback", 0.0, 0.0, 5.0, false;
    ATTACK_SPEED: "attack_speed", 4.0, 0.0, 1024.0, true;
    BELOW_NAME_DISTANCE: "below_name_distance", 10.0, 0.0, 512.0, true;
    BLOCK_BREAK_SPEED: "block_break_speed", 1.0, 0.0, 1024.0, true;
    BLOCK_INTERACTION_RANGE: "block_interaction_range", 4.5, 0.0, 64.0, true;
    BOUNCINESS: "bounciness", 0.0, 0.0, 1.0, true;
    BURNING_TIME: "burning_time", 1.0, 0.0, 1024.0, true;
    CAMERA_DISTANCE: "camera_distance", 4.0, 0.0, 32.0, true;
    EXPLOSION_KNOCKBACK_RESISTANCE: "explosion_knockback_resistance", 0.0, 0.0, 1.0, true;
    ENTITY_INTERACTION_RANGE: "entity_interaction_range", 3.0, 0.0, 64.0, true;
    FALL_DAMAGE_MULTIPLIER: "fall_damage_multiplier", 1.0, 0.0, 100.0, true;
    FLYING_SPEED: "flying_speed", 0.4, 0.0, 1024.0, true;
    FOLLOW_RANGE: "follow_range", 32.0, 0.0, 2048.0, false;
    FRICTION_MODIFIER: "friction_modifier", 1.0, 0.0, 2048.0, true;
    GRAVITY: "gravity", 0.08, -1.0, 1.0, true;
    JUMP_STRENGTH: "jump_strength", 0.41999998688697815, 0.0, 32.0, true;
    // 26.2 widened the minimum 0.0 -> -2.0 (`Attributes`):
    // negative values now AMPLIFY knockback (`power *= 1.0 - resistance`,
    // `LivingEntity.knockback`, LivingEntity).
    KNOCKBACK_RESISTANCE: "knockback_resistance", 0.0, -2.0, 1.0, false;
    LUCK: "luck", 0.0, -1024.0, 1024.0, true;
    MAX_ABSORPTION: "max_absorption", 0.0, 0.0, 2048.0, true;
    MAX_HEALTH: "max_health", 20.0, 1.0, 1024.0, true;
    MINING_EFFICIENCY: "mining_efficiency", 0.0, 0.0, 1024.0, true;
    MOVEMENT_EFFICIENCY: "movement_efficiency", 0.0, 0.0, 1.0, true;
    MOVEMENT_SPEED: "movement_speed", 0.7, 0.0, 1024.0, true;
    NAME_TAG_DISTANCE: "name_tag_distance", 64.0, 0.0, 512.0, true;
    OXYGEN_BONUS: "oxygen_bonus", 0.0, 0.0, 1024.0, true;
    SAFE_FALL_DISTANCE: "safe_fall_distance", 3.0, -1024.0, 1024.0, true;
    SCALE: "scale", 1.0, 0.0625, 16.0, true;
    SNEAKING_SPEED: "sneaking_speed", 0.3, 0.0, 1.0, true;
    SPAWN_REINFORCEMENTS_CHANCE: "spawn_reinforcements", 0.0, 0.0, 1.0, false;
    STEP_HEIGHT: "step_height", 0.6, 0.0, 10.0, true;
    SUBMERGED_MINING_SPEED: "submerged_mining_speed", 0.2, 0.0, 20.0, true;
    SWEEPING_DAMAGE_RATIO: "sweeping_damage_ratio", 0.0, 0.0, 1.0, true;
    TEMPT_RANGE: "tempt_range", 10.0, 0.0, 2048.0, false;
    WATER_MOVEMENT_EFFICIENCY: "water_movement_efficiency", 0.0, 0.0, 1.0, true;
    WAYPOINT_TRANSMIT_RANGE: "waypoint_transmit_range", 0.0, 0.0, 6.0e7, false;
    WAYPOINT_RECEIVE_RANGE: "waypoint_receive_range", 0.0, 0.0, 6.0e7, false;
}

/// The registry prefix every [`ALL`] name carries.
const REGISTRY_PREFIX: &str = "minecraft:";

/// Number of registry entries; sizes the per-map [`AttributeMap::slots`].
const REGISTRY_LEN: usize = ALL.len();

/// "No entry" marker in [`NAME_TABLE`] and [`AttributeMap::slots`].
const ABSENT: u8 = u8::MAX;

/// Open-addressing size of [`NAME_TABLE`]: a power of two, checked to exceed the registry.
const NAME_SLOTS: usize = 128;

/// FNV-1a over `bytes[start..]`. Const, so the table is built at compile time.
const fn name_hash(bytes: &[u8], start: usize) -> usize {
    let mut h: u32 = 0x811c_9dc5;
    let mut i = start;
    while i < bytes.len() {
        h ^= bytes[i] as u32;
        h = h.wrapping_mul(0x0100_0193);
        i += 1;
    }
    h as usize
}

const fn build_name_table() -> [u8; NAME_SLOTS] {
    assert!(REGISTRY_LEN < NAME_SLOTS, "NAME_SLOTS must exceed the registry");
    let mut table = [ABSENT; NAME_SLOTS];
    let mut i = 0;
    while i < REGISTRY_LEN {
        // The bare name: the prefix is skipped, as lookups strip it.
        let mut h = name_hash(ALL[i].name.as_bytes(), REGISTRY_PREFIX.len()) & (NAME_SLOTS - 1);
        while table[h] != ABSENT {
            h = (h + 1) & (NAME_SLOTS - 1);
        }
        table[h] = i as u8;
        i += 1;
    }
    table
}

/// Bare-name hash → [`ALL`] index, probed linearly. Built at compile time.
static NAME_TABLE: [u8; NAME_SLOTS] = build_name_table();

/// `d.name == name || d.name.strip_prefix("minecraft:") == Some(name)` for a
/// `name` already stripped of the prefix. The length test comes first, so the
/// prefixed compare only runs when the stored name is exactly `name` plus the
/// prefix.
#[inline]
fn def_name_is(def_name: &str, name: &str) -> bool {
    def_name == name
        || (def_name.len() == name.len() + REGISTRY_PREFIX.len()
            && def_name.starts_with(REGISTRY_PREFIX)
            && def_name[REGISTRY_PREFIX.len()..] == *name)
}

/// [`ALL`] index of the attribute named `name`, with or without the `minecraft:`
/// prefix. One hash and a short probe, not a scan of the registry.
pub fn index_by_name(name: &str) -> Option<usize> {
    let name = name.strip_prefix(REGISTRY_PREFIX).unwrap_or(name);
    let mut h = name_hash(name.as_bytes(), 0) & (NAME_SLOTS - 1);
    loop {
        let slot = NAME_TABLE[h];
        if slot == ABSENT {
            return None;
        }
        if def_name_is(ALL[slot as usize].name, name) {
            return Some(slot as usize);
        }
        h = (h + 1) & (NAME_SLOTS - 1);
    }
}

/// Look up an attribute definition by registry name
/// (`BuiltInRegistries.ATTRIBUTE` by name).
pub fn by_name(name: &str) -> Option<&'static AttributeDef> {
    index_by_name(name).map(|i| &ALL[i])
}

/// `AttributeModifier.Operation` (`AttributeModifier`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ModifierOp {
    /// `add_value` — added to the base.
    AddValue,
    /// `add_multiplied_base` — `result += base * amount` (scaled by the
    /// summed base, applied together after all add_value).
    AddMultipliedBase,
    /// `add_multiplied_total` — `result *= 1 + amount` (each applied
    /// multiplicatively after the previous two phases).
    AddMultipliedTotal,
}

impl ModifierOp {
    /// Serialized name (`AttributeModifier.Operation.getSerializedName`).
    pub const fn name(self) -> &'static str {
        match self {
            ModifierOp::AddValue => "add_value",
            ModifierOp::AddMultipliedBase => "add_multiplied_base",
            ModifierOp::AddMultipliedTotal => "add_multiplied_total",
        }
    }

    /// From serialized name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "add_value" => Some(ModifierOp::AddValue),
            "add_multiplied_base" => Some(ModifierOp::AddMultipliedBase),
            "add_multiplied_total" => Some(ModifierOp::AddMultipliedTotal),
            _ => None,
        }
    }
}

/// Vanilla `AttributeModifier` — id + amount + operation
/// (`AttributeModifier`).
#[derive(Clone, Debug, PartialEq)]
pub struct AttributeModifier {
    /// Modifier id, e.g. `minecraft:base_attack_damage` or
    /// `minecraft:enchantment.fire_protection/boots`.
    pub id: String,
    /// Signed amount.
    pub amount: f64,
    pub operation: ModifierOp,
}

/// `AttributeInstance` (`AttributeInstance`). Vanilla keeps three
/// parallel maps keyed on modifier id; we keep a single ordered map plus the
/// permanent-modifier flag, and compute in the same operation order
/// (`calculateValue` at lines 147-165).
#[derive(Clone, Debug)]
pub struct AttributeInstance {
    pub def: &'static AttributeDef,
    base_value: f64,
    /// `AttributeSupplier.getBaseValue` — the entity type's base value from its
    /// `createAttributes`, snapshotted once by [`AttributeMap::mark_supplier_bases`]
    /// at the end of that construction. `/attribute base reset` restores it
    /// (`AttributeMap.resetBaseValue`, AttributeMap).
    supplier_base: f64,
    /// `modifierById` — insertion order retained (`Object2ObjectArrayMap`).
    modifiers: Vec<(String, AttributeModifier, bool /* permanent */)>,
    /// Eagerly maintained sanitized value, refreshed on every value-changing
    /// write so hot-path `&self` reads (`value_now`) are a single `f64` load
    /// with zero `OnceLock` atomic overhead.
    cached_value: f64,
    /// Purpur `clamp-attributes` (`RangedAttribute`): vanilla
    /// `sanitizeValue` clamps to `[min, max]`. `false` skips the range clamp
    /// (NaN still maps to min).
    clamp: bool,
    /// Spigot attribute cap (`Attributes` #0-#2): replaces
    /// `def.max` as the upper `sanitizeValue` bound. `None` = vanilla maximum.
    max_override: Option<f64>,
    /// `AttributeMap.attributes` membership: vanilla's map only holds an
    /// instance once `getInstance` created it (`AttributeMap`), and
    /// `getSyncableAttributes` — the pairing list
    /// (`ServerEntity.sendPairingData`, `ServerEntity`) — is
    /// exactly that set filtered on `isClientSyncable`. The port's map is
    /// dense (every living/player attribute exists from construction), so the
    /// membership vanilla gets from the map has to be a flag.
    materialized: bool,
    /// `AttributeMap.attributesToSync` membership (`AttributeMap`):
    /// every `AttributeInstance.setDirty` — a base write, a modifier add/remove,
    /// or the `replaceFrom` a materialization performs — puts the instance in
    /// the dirty set, which `ServerEntity.sendDirtyEntityData` drains on send
    /// (`ServerEntity`).
    pending: bool,
    /// `AttributeMap.attributesToUpdate` membership (`AttributeMap`): the same `setDirty` puts the
    /// instance here too, whether or not it is client-syncable. `LivingEntity.refreshDirtyAttributes` drains it
    /// (`LivingEntity`) and calls `onAttributeUpdated`, which the waypoint hooks use.
    pending_update: bool,
}

impl AttributeInstance {
    pub fn new(def: &'static AttributeDef) -> Self {
        AttributeInstance {
            def,
            base_value: def.default,
            supplier_base: def.default,
            modifiers: Vec::new(),
            cached_value: sanitize(def, def.default),
            clamp: true,
            max_override: None,
            materialized: false,
            pending: false,
            pending_update: false,
        }
    }

    /// `AttributeMap.getInstance`'s creation half: `AttributeSupplier.createInstance`
    /// builds the instance and `replaceFrom` calls `setDirty`
    /// (`AttributeSupplier`, `AttributeInstance`), so a
    /// materialized instance joins both `attributesToSync` and `attributesToUpdate`
    /// (`AttributeMap`). A no-op once the instance exists (`computeIfAbsent`
    /// returns it untouched).
    pub fn materialize(&mut self) {
        if !self.materialized {
            self.set_dirty();
        }
    }

    /// `AttributeMap.attributes` membership — what pairing reports.
    pub fn is_materialized(&self) -> bool {
        self.materialized
    }

    /// `AttributeMap.attributesToSync` membership.
    pub fn is_pending_sync(&self) -> bool {
        self.pending
    }

    /// `ServerEntity.sendDirtyEntityData`'s `attributes.clear()`
    /// (`ServerEntity`).
    pub fn clear_pending_sync(&mut self) {
        self.pending = false;
    }

    /// Put an already-materialized instance back into `attributesToSync` — the
    /// `setDirty` a respawn's `assignBaseValues` produces
    /// (`AttributeMap`).
    pub fn mark_pending_sync(&mut self) {
        if self.materialized {
            self.pending = true;
        }
    }

    /// `AttributeInstance.setDirty` (`AttributeInstance`) after the
    /// value cache has been invalidated: the instance becomes materialized (a
    /// write proves vanilla's map holds it) and joins the dirty set.
    fn set_dirty(&mut self) {
        self.materialized = true;
        self.pending = true;
        self.pending_update = true;
    }

    /// `getBaseValue`.
    pub fn base_value(&self) -> f64 {
        self.base_value
    }

    /// `AttributeSupplier.getBaseValue`: the base the entity type's `createAttributes` set,
    /// captured by [`AttributeMap::mark_supplier_bases`].
    pub fn supplier_base(&self) -> f64 {
        self.supplier_base
    }

    /// `setBaseValue` (`AttributeInstance`): a changed base calls
    /// `setDirty`; writing the value already there does not. The write itself
    /// proves the instance exists, which in vanilla means `getInstance`
    /// materialized it, so it is materialized either way.
    pub fn set_base_value(&mut self, value: f64) {
        self.materialize();
        if value != self.base_value {
            self.base_value = value;
            self.refresh_cached();
            self.set_dirty();
        }
    }

    /// `hasModifier`.
    pub fn has_modifier(&self, id: &str) -> bool {
        self.modifiers.iter().any(|(mid, _, _)| mid == id)
    }

    /// `getModifier`.
    pub fn get_modifier(&self, id: &str) -> Option<&AttributeModifier> {
        self.modifiers.iter().find(|(mid, _, _)| mid == id).map(|(_, m, _)| m)
    }

    /// `addModifier` — throws in vanilla if the id exists; returns `false`
    /// instead of panicking.
    pub fn add_transient_modifier(&mut self, modifier: AttributeModifier) -> bool {
        if self.has_modifier(&modifier.id) {
            return false;
        }
        self.modifiers.push((modifier.id.clone(), modifier, false));
        self.refresh_cached();
        self.set_dirty();
        true
    }

    /// `addOrUpdateTransientModifier` — replaces by id.
    pub fn add_or_update_transient_modifier(&mut self, modifier: AttributeModifier) {
        if let Some(entry) = self.modifiers.iter_mut().find(|(mid, _, _)| mid == &modifier.id) {
            if entry.1 != modifier {
                entry.1 = modifier;
                self.refresh_cached();
                self.set_dirty();
            }
        } else {
            self.modifiers.push((modifier.id.clone(), modifier, false));
            self.refresh_cached();
            self.set_dirty();
        }
    }

    /// `addPermanentModifier`.
    pub fn add_permanent_modifier(&mut self, modifier: AttributeModifier) -> bool {
        if self.has_modifier(&modifier.id) {
            return false;
        }
        self.modifiers.push((modifier.id.clone(), modifier, true));
        self.refresh_cached();
        self.set_dirty();
        true
    }

    /// `addOrReplacePermanentModifier`.
    pub fn add_or_replace_permanent_modifier(&mut self, modifier: AttributeModifier) {
        self.remove_modifier(&modifier.id);
        self.add_permanent_modifier(modifier);
    }

    /// `removeModifier(id)` — also clears permanent status.
    pub fn remove_modifier(&mut self, id: &str) -> bool {
        if let Some(pos) = self.modifiers.iter().position(|(mid, _, _)| mid == id) {
            self.modifiers.remove(pos);
            self.refresh_cached();
            self.set_dirty();
            true
        } else {
            false
        }
    }

    /// `removeModifiers` — removes every modifier.
    pub fn remove_all_modifiers(&mut self) {
        if !self.modifiers.is_empty() {
            self.modifiers.clear();
            self.refresh_cached();
            self.set_dirty();
        }
    }

    /// `restoreFrom` always copies base values. The caller chooses whether
    /// to copy permanent modifiers; transient modifiers never carry over.
    pub fn strip_respawn_modifiers(&mut self, keep_permanent: bool) {
        let before = self.modifiers.len();
        self.modifiers.retain(|(_, _, permanent)| keep_permanent && *permanent);
        if self.modifiers.len() != before {
            self.refresh_cached();
            self.set_dirty();
        }
    }

    /// Iterate all active modifiers (transient + permanent), insertion order.
    pub fn modifiers(&self) -> impl Iterator<Item = &AttributeModifier> {
        self.modifiers.iter().map(|(_, m, _)| m)
    }

    /// Every modifier with its permanence flag — what the live-map reconcile
    /// (`health::reconcile_attributes`) walks to find the TRANSIENT ones the
    /// entity's current state no longer implies.
    pub fn modifiers_with_permanence(&self) -> impl Iterator<Item = (&AttributeModifier, bool)> {
        self.modifiers.iter().map(|(_, m, permanent)| (m, *permanent))
    }

    /// The permanent modifiers (`getPermanentModifiers`), insertion order. They survive a
    /// rebuild of the entity's attribute map (`/attribute … modifier add`).
    pub fn permanent_modifiers(&self) -> impl Iterator<Item = &AttributeModifier> {
        self.modifiers.iter().filter(|(_, _, permanent)| *permanent).map(|(_, m, _)| m)
    }

    /// `getValue` — cached `calculateValue`.
    #[inline(always)]
    pub fn value(&mut self) -> f64 {
        self.cached_value
    }

    /// `getValue` through a shared borrow: single `f64` load from the eagerly
    /// maintained cache (zero atomic / `OnceLock` overhead).
    #[inline(always)]
    pub fn value_now(&self) -> f64 {
        self.cached_value
    }

    #[inline]
    fn refresh_cached(&mut self) {
        self.cached_value = self.calculate_value();
    }

    /// `calculateValue` (lines 147-165): base += Σ add_value;
    /// result = base + Σ base·amount (add_multiplied_base);
    /// result *= Π (1+amount) (add_multiplied_total); then sanitize.
    fn calculate_value(&self) -> f64 {
        let result = if self.modifiers.is_empty() {
            self.base_value
        } else {
            let mut base = self.base_value;
            for (_, m, _) in self
                .modifiers
                .iter()
                .filter(|(_, m, _)| m.operation == ModifierOp::AddValue)
            {
                base += m.amount;
            }
            let mut result = base;
            for (_, m, _) in self
                .modifiers
                .iter()
                .filter(|(_, m, _)| m.operation == ModifierOp::AddMultipliedBase)
            {
                result += base * m.amount;
            }
            for (_, m, _) in self
                .modifiers
                .iter()
                .filter(|(_, m, _)| m.operation == ModifierOp::AddMultipliedTotal)
            {
                result *= 1.0 + m.amount;
            }
            result
        };
        if self.clamp {
            sanitize(&self.effective_def(), result)
        } else if result.is_nan() {
            self.def.min
        } else {
            result
        }
    }

    /// The definition this instance sanitizes against: `def` with the Spigot
    /// cap substituted for `max` when one is set (`Attributes`
    /// #0-#2).
    fn effective_def(&self) -> AttributeDef {
        match self.max_override {
            Some(max) => AttributeDef { max, ..*self.def },
            None => *self.def,
        }
    }

    /// Spigot `settings.attribute.*` cap (`Attributes` #0-#2):
    /// replace the `RangedAttribute` maximum `sanitizeValue` clamps against.
    /// The four Spigot-capped attributes carry a config value because Spigot
    /// passes it straight into the `RangedAttribute` constructor.
    pub fn set_max_override(&mut self, max: f64) {
        if self.max_override.unwrap_or(self.def.max) != max {
            self.max_override = Some(max);
            self.refresh_cached();
        }
    }

    /// Current `clamp-attributes` setting (`true` = vanilla/Paper range clamp).
    #[inline]
    pub fn clamp(&self) -> bool {
        self.clamp
    }

    /// Purpur `clamp-attributes`: when `false`, skip `RangedAttribute.sanitizeValue`
    /// range clamp (`RangedAttribute`).
    pub fn set_clamp(&mut self, clamp: bool) {
        if self.clamp != clamp {
            self.clamp = clamp;
            self.refresh_cached();
        }
    }
}

/// Shared read-only default `AttributeInstance` for every attribute in [`ALL`],
/// allowing sparse [`AttributeMap`]s to serve `get(name)` for unmodified
/// supplier attributes with zero per-mob heap allocation.
static DEFAULT_INSTANCES: std::sync::LazyLock<Box<[AttributeInstance]>> =
    std::sync::LazyLock::new(|| ALL.iter().map(|def| AttributeInstance::new(def)).collect());

/// Precomputed bitmask of attributes registered by [`AttributeMap::living`].
const LIVING_DECLARED_MASK: u64 = (1u64 << MAX_HEALTH.index)
    | (1u64 << KNOCKBACK_RESISTANCE.index)
    | (1u64 << MOVEMENT_SPEED.index)
    | (1u64 << ARMOR.index)
    | (1u64 << ARMOR_TOUGHNESS.index)
    | (1u64 << MAX_ABSORPTION.index)
    | (1u64 << STEP_HEIGHT.index)
    | (1u64 << SCALE.index)
    | (1u64 << GRAVITY.index)
    | (1u64 << SAFE_FALL_DISTANCE.index)
    | (1u64 << FALL_DAMAGE_MULTIPLIER.index)
    | (1u64 << JUMP_STRENGTH.index)
    | (1u64 << ENTITY_INTERACTION_RANGE.index)
    | (1u64 << OXYGEN_BONUS.index)
    | (1u64 << BURNING_TIME.index)
    | (1u64 << EXPLOSION_KNOCKBACK_RESISTANCE.index)
    | (1u64 << WATER_MOVEMENT_EFFICIENCY.index)
    | (1u64 << MOVEMENT_EFFICIENCY.index)
    | (1u64 << BOUNCINESS.index)
    | (1u64 << AIR_DRAG_MODIFIER.index)
    | (1u64 << FRICTION_MODIFIER.index)
    | (1u64 << NAME_TAG_DISTANCE.index)
    | (1u64 << BELOW_NAME_DISTANCE.index);

/// `AttributeMap` (`AttributeMap`) — a map from `AttributeDef` to
/// `AttributeInstance`, with all-player/all-living builders.
///
/// Unmodified default supplier attributes live only in `declared_mask` (zero
/// heap allocation for `AttributeMap::living()`), and are materialized lazily
/// into `instances` on first override/modifier/materialization.
#[derive(Clone, Debug)]
pub struct AttributeMap {
    /// Sparse insertion-ordered instances (overridden, modified, or materialized).
    instances: Vec<AttributeInstance>,
    /// Registry index → position in `instances`, or [`ABSENT`]. A lookup by attribute is one index, not a scan
    /// over the map's entries.
    slots: [u8; REGISTRY_LEN],
    /// Bitmask of registry indices declared on this entity type's supplier.
    declared_mask: u64,
    /// Bitmask of registry indices materialized (`inst.materialized == true`).
    materialized_mask: u64,
    /// Bitmask of registry indices restored from a save file
    /// ([`AttributeMap::restore_persisted`]). Vanilla's map holds an instance
    /// for every packed entry it loaded, so its next pack writes them all
    /// back; the port's load deliberately does not materialize (the sync set
    /// comes from the join tick), so this mask is how the save half tells a
    /// restored entry — even one still at its supplier default, like a
    /// player's `armor` 0.0 — from a supplier entry that was never touched.
    persisted_mask: u64,
    /// Conservative superset bitmask of registry indices that may have `inst.pending == true`.
    pending_sync_mask: u64,
    /// Conservative superset bitmask of registry indices that may have `inst.pending_update == true`.
    pending_update_mask: u64,
    /// Spigot attribute caps in effect (`Attributes` #0-#2):
    /// instances created through this map stamp the capped maximum and
    /// [`AttributeMap::set_limits`] re-stamps existing ones. `VANILLA` keeps
    /// the hardcoded `defs!` maxima.
    pub limits: AttributeLimits,
}

impl AttributeMap {
    /// An empty map with vanilla limits. Entries come from [`AttributeMap::push_instance`].
    fn empty() -> Self {
        const { assert!(REGISTRY_LEN <= 64, "declared_mask requires REGISTRY_LEN <= 64") };
        AttributeMap {
            instances: Vec::new(),
            slots: [ABSENT; REGISTRY_LEN],
            declared_mask: 0,
            materialized_mask: 0,
            persisted_mask: 0,
            pending_sync_mask: 0,
            pending_update_mask: 0,
            limits: AttributeLimits::VANILLA,
        }
    }

    /// Append `inst`, whose definition must not be in the map yet; returns its position.
    fn push_instance(&mut self, inst: AttributeInstance) -> usize {
        let pos = self.instances.len();
        debug_assert!(pos < ABSENT as usize, "more instances than registry entries");
        let bit = 1u64 << inst.def.index;
        self.declared_mask |= bit;
        if inst.materialized {
            self.materialized_mask |= bit;
        }
        if inst.pending {
            self.pending_sync_mask |= bit;
        }
        if inst.pending_update {
            self.pending_update_mask |= bit;
        }
        self.slots[inst.def.index] = pos as u8;
        self.instances.push(inst);
        pos
    }

    #[inline]
    fn is_declared(&self, index: usize) -> bool {
        (self.declared_mask & (1u64 << index)) != 0
    }

    /// Position in `instances` of the entry for registry index `index`.
    #[inline]
    fn slot(&self, index: usize) -> Option<usize> {
        match self.slots[index] {
            ABSENT => None,
            pos => Some(pos as usize),
        }
    }

    /// Position of the entry named `name` (the `minecraft:` prefix is optional).
    #[inline]
    fn slot_of_name(&self, name: &str) -> Option<usize> {
        index_by_name(name).and_then(|i| self.slot(i))
    }

    /// The map's instances in vanilla order: `AttributeMap.attributes` as the packets walk it.
    pub fn instances(&self) -> &[AttributeInstance] {
        &self.instances
    }

    /// Mutable access to each instance's state. Instances cannot be added, removed or reordered through it.
    pub fn instances_mut(&mut self) -> &mut [AttributeInstance] {
        // Callers may mutate any instance's dirty/materialized flags directly.
        self.pending_sync_mask = self.declared_mask;
        self.pending_update_mask = self.declared_mask;
        &mut self.instances
    }

    /// `createLivingAttributes` (`LivingEntity`): the base set
    /// every LivingEntity gets, all at their registry defaults. The 26.2
    /// additions land (BOUNCINESS, AIR_DRAG_MODIFIER,
    /// FRICTION_MODIFIER, NAME_TAG_DISTANCE, BELOW_NAME_DISTANCE).
    pub fn living() -> Self {
        let mut map = AttributeMap::empty();
        map.declared_mask = LIVING_DECLARED_MASK;
        map
    }

    /// [`AttributeMap::living`] with the Spigot attribute caps applied
    /// (`Attributes` #0-#2).
    pub fn living_with_limits(limits: AttributeLimits) -> Self {
        let mut map = Self::living();
        map.set_limits(limits);
        map
    }

    /// `Player.createAttributes` (`Player`): dense living template plus the
    /// player-specific entries, preserving vanilla's exact `Attributes` order
    /// for player pairing/save packets (only players use this; mobs use the
    /// zero-allocation sparse [`AttributeMap::living`]).
    pub fn player() -> Self {
        let mut map = AttributeMap::empty();
        for def in [
            &MAX_HEALTH,
            &KNOCKBACK_RESISTANCE,
            &MOVEMENT_SPEED,
            &ARMOR,
            &ARMOR_TOUGHNESS,
            &MAX_ABSORPTION,
            &STEP_HEIGHT,
            &SCALE,
            &GRAVITY,
            &SAFE_FALL_DISTANCE,
            &FALL_DAMAGE_MULTIPLIER,
            &JUMP_STRENGTH,
            &ENTITY_INTERACTION_RANGE,
            &OXYGEN_BONUS,
            &BURNING_TIME,
            &EXPLOSION_KNOCKBACK_RESISTANCE,
            &WATER_MOVEMENT_EFFICIENCY,
            &MOVEMENT_EFFICIENCY,
            &BOUNCINESS,
            &AIR_DRAG_MODIFIER,
            &FRICTION_MODIFIER,
            &NAME_TAG_DISTANCE,
            &BELOW_NAME_DISTANCE,
        ] {
            map.push_instance(AttributeInstance::new(def));
        }
        map.mark_supplier_bases();
        map.supplier_add(&ATTACK_DAMAGE, 1.0);
        map.supplier_add(&MOVEMENT_SPEED, 0.10000000149011612);
        map.supplier_add(&ATTACK_SPEED, ATTACK_SPEED.default);
        map.supplier_add(&LUCK, LUCK.default);
        map.supplier_add(&BLOCK_INTERACTION_RANGE, BLOCK_INTERACTION_RANGE.default);
        map.supplier_add(&BLOCK_BREAK_SPEED, BLOCK_BREAK_SPEED.default);
        map.supplier_add(&SUBMERGED_MINING_SPEED, SUBMERGED_MINING_SPEED.default);
        map.supplier_add(&SNEAKING_SPEED, SNEAKING_SPEED.default);
        map.supplier_add(&MINING_EFFICIENCY, MINING_EFFICIENCY.default);
        map.supplier_add(&SWEEPING_DAMAGE_RATIO, SWEEPING_DAMAGE_RATIO.default);
        map.supplier_add(&WAYPOINT_TRANSMIT_RANGE, 6.0e7);
        map.supplier_add(&WAYPOINT_RECEIVE_RANGE, 6.0e7);
        map.mark_supplier_bases();
        map
    }

    /// [`AttributeMap::player`] with the Spigot attribute caps applied
    /// (`Attributes` #0-#2).
    pub fn player_with_limits(limits: AttributeLimits) -> Self {
        let mut map = Self::player();
        map.set_limits(limits);
        map
    }

    /// Spigot `Settings.attribute.*` caps (`Attributes` #0-#2):
    /// the four Spigot-capped attributes clamp to `limits` from now on, both
    /// for existing instances and for ones [`AttributeMap::ensure`] adds
    /// later. Attributes Spigot leaves alone keep their vanilla
    /// `RangedAttribute` maximum.
    pub fn set_limits(&mut self, limits: AttributeLimits) {
        self.limits = limits;
        for inst in &mut self.instances {
            if let Some(max) = limits.max_for(inst.def) {
                inst.set_max_override(max);
            }
        }
        // Materialize any declared default attribute whose Spigot cap is below its default.
        let mut mask = self.declared_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if self.slots[idx] == ABSENT {
                let def = &ALL[idx];
                if let Some(max) = limits.max_for(def) {
                    let mut inst = AttributeInstance::new(def);
                    inst.set_max_override(max);
                    self.push_instance(inst);
                }
            }
        }
    }

    /// `getInstance`/`createAttribute` — fetch or create at registry default.
    /// Creation is vanilla's `computeIfAbsent` + `AttributeSupplier.createInstance`
    /// (`AttributeMap`, `AttributeSupplier`), so a created
    /// instance is materialized and dirty; an existing one is returned untouched.
    pub fn ensure(&mut self, def: &'static AttributeDef) -> &mut AttributeInstance {
        let pos = match self.slot(def.index) {
            Some(pos) => pos,
            None => {
                let mut inst = AttributeInstance::new(def);
                if let Some(max) = self.limits.max_for(def) {
                    inst.set_max_override(max);
                }
                inst.materialize();
                self.push_instance(inst)
            }
        };
        let bit = 1u64 << def.index;
        self.pending_sync_mask |= bit;
        self.pending_update_mask |= bit;
        &mut self.instances[pos]
    }

    /// `AttributeSupplier.Builder.add` (`AttributeSupplier`): one entry of
    /// the entity type's TEMPLATE. It creates the instance when the map lacks it
    /// and never marks it materialized or dirty — a template entry only reaches a
    /// live instance through `createInstance`, which materializes it then.
    pub fn supplier_add(&mut self, def: &'static AttributeDef, base: f64) -> &mut AttributeInstance {
        let pos = match self.slot(def.index) {
            Some(pos) => pos,
            None => {
                let mut inst = AttributeInstance::new(def);
                if let Some(max) = self.limits.max_for(def) {
                    inst.set_max_override(max);
                }
                self.push_instance(inst)
            }
        };
        let inst = &mut self.instances[pos];
        inst.base_value = base;
        inst.supplier_base = base;
        inst.refresh_cached();
        inst
    }

    /// `AttributeMap.setOnAttributeModified`'s read-path half: `getAttribute(...)`
    /// (`LivingEntity`) materializes without writing. `false` when the
    /// map has no such entry (a dense port map always has it for a declared one).
    pub fn materialize(&mut self, name: &str) -> bool {
        let Some(idx) = index_by_name(name) else {
            return false;
        };
        self.materialize_index(idx)
    }

    /// Definition-addressed [`AttributeMap::materialize`] (zero name-hash lookup).
    #[inline]
    pub fn materialize_of(&mut self, def: &'static AttributeDef) -> bool {
        self.materialize_index(def.index)
    }

    /// Whether every registry index bit in `mask` is already materialized.
    #[inline]
    pub fn is_all_materialized(&self, mask: u64) -> bool {
        (self.materialized_mask & mask) == mask
    }

    /// Whether `def` was restored from a save file ([`AttributeMap::restore_persisted`]):
    /// its entry belongs in the next pack even while it stays unmaterialized
    /// (not synced, not dirty — the file alone does not put an instance in
    /// vanilla's sync set, the join tick does).
    #[inline]
    pub fn is_persisted(&self, def: &AttributeDef) -> bool {
        (self.persisted_mask & (1u64 << def.index)) != 0
    }

    fn materialize_index(&mut self, idx: usize) -> bool {
        let bit = 1u64 << idx;
        if (self.materialized_mask & bit) != 0 {
            return true;
        }
        let pos = match self.slot(idx) {
            Some(pos) => pos,
            None if self.is_declared(idx) => {
                let def = &ALL[idx];
                let mut inst = AttributeInstance::new(def);
                if let Some(max) = self.limits.max_for(def) {
                    inst.set_max_override(max);
                }
                self.push_instance(inst)
            }
            None => return false,
        };
        let inst = &mut self.instances[pos];
        if !inst.materialized {
            inst.materialize();
            self.pending_sync_mask |= bit;
            self.pending_update_mask |= bit;
        }
        self.materialized_mask |= bit;
        true
    }

    /// `AttributeMap.getSyncableAttributes` (`AttributeMap`): the
    /// materialized client-syncable instances, which is what
    /// `ServerEntity.sendPairingData` sends (`ServerEntity`). Registry
    /// order (`instances` is built in `Attributes` order).
    pub fn syncable_instances(&self) -> impl Iterator<Item = &AttributeInstance> {
        self.instances.iter().filter(|i| i.def.syncable && i.materialized)
    }

    /// `AttributeMap.getAttributesToUpdate` + the `clear()` that `LivingEntity.refreshDirtyAttributes` runs
    /// (`LivingEntity`): every instance modified since the last call, syncable or not, in registry order.
    pub fn take_pending_update(&mut self) -> Vec<&'static str> {
        if self.pending_update_mask == 0 {
            return Vec::new();
        }
        let mask = self.pending_update_mask;
        self.pending_update_mask = 0;
        if mask.is_power_of_two() {
            let idx = mask.trailing_zeros() as usize;
            if let Some(pos) = self.slot(idx) {
                let inst = &mut self.instances[pos];
                if inst.pending_update {
                    inst.pending_update = false;
                    return vec![inst.def.name];
                }
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        for inst in self.instances.iter_mut() {
            if inst.pending_update {
                inst.pending_update = false;
                out.push(inst.def.name);
            }
        }
        out
    }

    /// `AttributeMap.getAttributesToSync` + the `clear()` that follows every send
    /// (`ServerEntity.sendDirtyEntityData`, `ServerEntity`): the
    /// client-syncable instances modified since the last call, drained here.
    pub fn take_pending_sync(&mut self) -> Vec<&'static str> {
        if self.pending_sync_mask == 0 {
            return Vec::new();
        }
        let mask = self.pending_sync_mask;
        self.pending_sync_mask = 0;
        if mask.is_power_of_two() {
            let idx = mask.trailing_zeros() as usize;
            if let Some(pos) = self.slot(idx) {
                let inst = &mut self.instances[pos];
                if inst.pending {
                    inst.clear_pending_sync();
                    if inst.def.syncable {
                        return vec![inst.def.name];
                    }
                }
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        for inst in self.instances.iter_mut() {
            if !inst.pending {
                continue;
            }
            inst.clear_pending_sync();
            if inst.def.syncable {
                out.push(inst.def.name);
            }
        }
        out
    }

    /// `attributesToSync` non-empty, without draining it — the per-tick `sendChanges` pass
    /// tests it before paying for a packet (`ServerEntity.sendDirtyEntityData`,
    /// `ServerEntity`).
    #[inline]
    pub fn has_pending_sync(&self) -> bool {
        let mut mask = self.pending_sync_mask;
        if mask == 0 {
            return false;
        }
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if let Some(pos) = self.slot(idx)
                && self.instances[pos].pending
            {
                return true;
            }
        }
        false
    }

    /// `attributes.clear()` for the sends that ship the whole syncable set (Paper
    /// `PlayerList.sendAllPlayerInfo`): nothing stays pending after it.
    pub fn clear_pending_sync(&mut self) {
        if self.pending_sync_mask == 0 {
            return;
        }
        self.pending_sync_mask = 0;
        for inst in self.instances.iter_mut() {
            inst.clear_pending_sync();
        }
    }

    /// `AttributeMap.assignBaseValues` (`AttributeMap`) as the map that
    /// outlives our respawn sees it: the old player's `attributes` set becomes the
    /// new player's, every one of them created through `getInstance` and
    /// `replaceFrom` → `setDirty` (`AttributeInstance`), so the whole
    /// materialized set is sent on the next dirty sync. Bases/kept modifiers are
    /// already in place here; this marks them.
    pub fn mark_respawn_dirty(&mut self) {
        for inst in self.instances.iter_mut() {
            if inst.materialized {
                inst.mark_pending_sync();
                self.pending_sync_mask |= 1u64 << inst.def.index;
            }
        }
    }

    /// Materialize any persisted syncable attribute whose base differs from its
    /// supplier default or that carries permanent modifiers (for example a saved
    /// `minecraft:max_health` of `40.0`). Keeps untouched/default persisted
    /// entries unmaterialized so join traffic for default players is unchanged.
    /// Returns `true` when at least one non-default syncable persisted attribute
    /// is present.
    pub fn materialize_non_default_syncable(&mut self) -> bool {
        let mut any = false;
        let mut mask = self.persisted_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let Some(pos) = self.slot(idx) else { continue };
            let inst = &mut self.instances[pos];
            if !inst.def.syncable {
                continue;
            }
            let non_default = inst.base_value != inst.supplier_base
                || inst.permanent_modifiers().next().is_some();
            if non_default {
                if !inst.materialized {
                    inst.materialize();
                    let bit = 1u64 << idx;
                    self.materialized_mask |= bit;
                    self.pending_sync_mask |= bit;
                    self.pending_update_mask |= bit;
                }
                any = true;
            }
        }
        any
    }

    /// Re-apply a persisted entry (`LivingEntity.addAdditionalSaveData` stores
    /// `getAttributes().pack()`, `LivingEntity`) to a FRESH map. Vanilla
    /// builds a new `AttributeMap` per `ServerPlayer`, so a loaded base and its
    /// permanent modifiers come from the file while the materialized/dirty sets
    /// still come from the join tick — hence the non-marking writes.
    pub fn restore_persisted(&mut self, name: &str, base: f64, modifiers: &[AttributeModifier]) -> bool {
        let limits = self.limits;
        let Some(def) = by_name(name) else { return false };
        self.persisted_mask |= 1u64 << def.index;
        let pos = match self.slot(def.index) {
            Some(pos) => pos,
            None => {
                let mut inst = AttributeInstance::new(def);
                if let Some(max) = limits.max_for(def) {
                    inst.set_max_override(max);
                }
                self.push_instance(inst)
            }
        };
        let inst = &mut self.instances[pos];
        inst.base_value = base;
        for m in modifiers {
            if inst.has_modifier(&m.id) {
                continue;
            }
            inst.modifiers.push((m.id.clone(), m.clone(), true));
        }
        inst.refresh_cached();
        true
    }

    /// Fetch an existing instance by attribute name (returns the shared
    /// default instance for unmodified declared supplier attributes).
    pub fn get(&self, name: &str) -> Option<&AttributeInstance> {
        let idx = index_by_name(name)?;
        match self.slot(idx) {
            Some(pos) => Some(&self.instances[pos]),
            None if self.is_declared(idx) => Some(&DEFAULT_INSTANCES[idx]),
            None => None,
        }
    }

    /// Fetch an existing instance by static definition (O(1) slot lookup, zero
    /// string hashing, never mutates dirty masks).
    #[inline]
    pub fn get_of(&self, def: &AttributeDef) -> Option<&AttributeInstance> {
        let idx = def.index;
        match self.slot(idx) {
            Some(pos) => Some(&self.instances[pos]),
            None if self.is_declared(idx) => Some(&DEFAULT_INSTANCES[idx]),
            None => None,
        }
    }

    /// `getAttributeValue(name)` → sanitized current value, or the attribute's
    /// default when the attribute isn't registered (`AttributeMap.getValue` →
    /// `attribute.value().getDefaultValue()` on missing holder).
    pub fn value(&mut self, name: &str) -> f64 {
        match self.slot_of_name(name) {
            Some(pos) => self.instances[pos].value(),
            None => index_by_name(name).map_or(0.0, |i| ALL[i].default),
        }
    }

    /// `getBaseValue(name)`.
    pub fn base_value(&self, name: &str) -> f64 {
        self.get(name).map(|i| i.base_value).unwrap_or(0.0)
    }

    /// `AttributeMap.resetBaseValue` (AttributeMap): restores the supplier base of an
    /// attribute the entity type declares. `false` when the type has no such attribute.
    pub fn reset_base_value(&mut self, def: &'static AttributeDef) -> bool {
        match self.slot(def.index) {
            Some(pos) => {
                let base = self.instances[pos].supplier_base;
                self.instances[pos].set_base_value(base);
                let bit = 1u64 << def.index;
                self.materialized_mask |= bit;
                self.pending_sync_mask |= bit;
                self.pending_update_mask |= bit;
                true
            }
            None => self.is_declared(def.index),
        }
    }

    /// Snapshot each instance's current base as its supplier base. Called once at the end of an
    /// entity type's attribute construction (`createAttributes`), after its overrides.
    pub fn mark_supplier_bases(&mut self) {
        for inst in &mut self.instances {
            inst.supplier_base = inst.base_value;
        }
    }

    /// Close an entity TYPE's template (`createAttributes`): the bases written while
    /// building it are supplier entries, not the entity's map. Vanilla's
    /// `createAttributes` returns an `AttributeSupplier` (`LivingEntity`)
    /// whose `Builder.add` calls never touch an instance map; the port builds the same
    /// entries straight into an `AttributeMap`, so they are un-marked here — nothing is
    /// materialized until `getInstance` or a runtime write touches it
    /// (`AttributeMap`). `mark_supplier_bases` must run first.
    pub fn seal_supplier(&mut self) {
        for inst in self.instances.iter_mut() {
            inst.materialized = false;
            inst.pending = false;
        }
        self.materialized_mask = 0;
        self.persisted_mask = 0;
        self.pending_sync_mask = 0;
    }

    /// `getAttributeValue(name)` with the same lazy cache for shared-borrow
    /// callers (mob snapshots in the damage pipeline).
    pub fn value_now(&self, name: &str) -> f64 {
        match self.slot_of_name(name) {
            Some(pos) => self.instances[pos].value_now(),
            None => index_by_name(name).map_or(0.0, |i| ALL[i].default),
        }
    }

    /// Position of `def` in `instances`, creating it if missing.
    pub fn index_of(&mut self, def: &'static AttributeDef) -> usize {
        if let Some(pos) = self.slot(def.index) {
            return pos;
        }
        self.ensure(def);
        self.slot(def.index).expect("ensure inserted the def")
    }

    /// The `index_of` lookup for shared-borrow callers: no insertion (the caller
    /// only reads).
    pub fn index_of_now(&self, def: &'static AttributeDef) -> Option<usize> {
        self.slot(def.index)
    }

    /// [`AttributeMap::value_now`] addressed by definition: no name lookup.
    pub fn value_of_now(&self, def: &'static AttributeDef) -> f64 {
        match self.slot(def.index) {
            Some(pos) => self.instances[pos].value_now(),
            None => def.default,
        }
    }

    /// `AttributeInstance::value_now` addressed by a pre-resolved position. The
    /// guard re-checks the definition, so a stale position yields `None` rather
    /// than another attribute's value (`instances` is append-only today).
    pub fn value_at_now(&self, idx: usize, def: &'static AttributeDef) -> Option<f64> {
        let inst = self.instances.get(idx)?;
        if inst.def.index != def.index {
            return None;
        }
        Some(inst.value_now())
    }
}

/// Equipment slot for attribute modifiers (`EquipmentSlot`, subset used by
/// `EquipmentSlotGroup` matching).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EquipmentSlot {
    Mainhand,
    Offhand,
    Feet,
    Legs,
    Chest,
    Head,
    Body,
    /// The mount saddle slot (protocol slot 7). Only `SlotGroup::Any` and
    /// `SlotGroup::Saddle` match it; it is neither armor nor a hand.
    Saddle,
}

impl EquipmentSlot {
    pub const VALUES: [EquipmentSlot; 8] = [
        EquipmentSlot::Mainhand,
        EquipmentSlot::Offhand,
        EquipmentSlot::Feet,
        EquipmentSlot::Legs,
        EquipmentSlot::Chest,
        EquipmentSlot::Head,
        EquipmentSlot::Body,
        EquipmentSlot::Saddle,
    ];

    /// `EquipmentSlot.getSerializedName`.
    pub const fn name(self) -> &'static str {
        match self {
            EquipmentSlot::Mainhand => "mainhand",
            EquipmentSlot::Offhand => "offhand",
            EquipmentSlot::Feet => "feet",
            EquipmentSlot::Legs => "legs",
            EquipmentSlot::Chest => "chest",
            EquipmentSlot::Head => "head",
            EquipmentSlot::Body => "body",
            EquipmentSlot::Saddle => "saddle",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "mainhand" => EquipmentSlot::Mainhand,
            "offhand" => EquipmentSlot::Offhand,
            "feet" => EquipmentSlot::Feet,
            "legs" => EquipmentSlot::Legs,
            "chest" => EquipmentSlot::Chest,
            "head" => EquipmentSlot::Head,
            "body" => EquipmentSlot::Body,
            "saddle" => EquipmentSlot::Saddle,
            _ => return None,
        })
    }

    /// `EquipmentSlot.isArmor()` (`EquipmentSlot`): humanoid +
    /// animal armor slots.
    pub const fn is_armor(self) -> bool {
        matches!(
            self,
            EquipmentSlot::Feet | EquipmentSlot::Legs | EquipmentSlot::Chest | EquipmentSlot::Head | EquipmentSlot::Body
        )
    }

    /// `EquipmentSlot.getType() == Type.HAND`.
    pub const fn is_hand(self) -> bool {
        matches!(self, EquipmentSlot::Mainhand | EquipmentSlot::Offhand)
    }
}

/// `EquipmentSlotGroup` (`EquipmentSlotGroup`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlotGroup {
    Any,
    Mainhand,
    Offhand,
    Hand,
    Feet,
    Legs,
    Chest,
    Head,
    Armor,
    Body,
    Saddle,
}

impl SlotGroup {
    /// `EquipmentSlotGroup.getSerializedName`.
    pub const fn name(self) -> &'static str {
        match self {
            SlotGroup::Any => "any",
            SlotGroup::Mainhand => "mainhand",
            SlotGroup::Offhand => "offhand",
            SlotGroup::Hand => "hand",
            SlotGroup::Feet => "feet",
            SlotGroup::Legs => "legs",
            SlotGroup::Chest => "chest",
            SlotGroup::Head => "head",
            SlotGroup::Armor => "armor",
            SlotGroup::Body => "body",
            SlotGroup::Saddle => "saddle",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "any" => SlotGroup::Any,
            "mainhand" => SlotGroup::Mainhand,
            "offhand" => SlotGroup::Offhand,
            "hand" => SlotGroup::Hand,
            "feet" => SlotGroup::Feet,
            "legs" => SlotGroup::Legs,
            "chest" => SlotGroup::Chest,
            "head" => SlotGroup::Head,
            "armor" => SlotGroup::Armor,
            "body" => SlotGroup::Body,
            "saddle" => SlotGroup::Saddle,
            _ => return None,
        })
    }

    /// `EquipmentSlotGroup.test(slot)` (line 15-24 predicates).
    pub fn matches(self, slot: EquipmentSlot) -> bool {
        match self {
            SlotGroup::Any => true,
            SlotGroup::Mainhand => slot == EquipmentSlot::Mainhand,
            SlotGroup::Offhand => slot == EquipmentSlot::Offhand,
            SlotGroup::Hand => slot.is_hand(),
            SlotGroup::Feet => slot == EquipmentSlot::Feet,
            SlotGroup::Legs => slot == EquipmentSlot::Legs,
            SlotGroup::Chest => slot == EquipmentSlot::Chest,
            SlotGroup::Head => slot == EquipmentSlot::Head,
            SlotGroup::Armor => slot.is_armor(),
            SlotGroup::Body => slot == EquipmentSlot::Body,
            SlotGroup::Saddle => slot == EquipmentSlot::Saddle,
        }
    }
}

/// One entry of the `minecraft:attribute_modifiers` data component
/// (`ItemAttributeModifiers.Entry`: `type` (attribute id), `id` (modifier id),
/// `amount`, `operation`, `slot` (group name)).
#[derive(Clone, Debug, PartialEq)]
pub struct ItemModifier {
    /// Attribute registry name, e.g. `minecraft:attack_damage`.
    pub attribute: String,
    /// Modifier id, e.g. `minecraft:base_attack_damage`.
    pub modifier_id: String,
    pub amount: f64,
    pub operation: ModifierOp,
    /// `slot` field — an `EquipmentSlotGroup` name; `None` means `any`
    /// (codec default `ANY`).
    pub slot_group: Option<String>,
}

/// Parse the `minecraft:attribute_modifiers` component SNBT (a list of
/// `{type, id, amount, operation, slot}` compounds).
/// `ItemAttributeModifiers.CODEC` decodes `slot` defaulting to `any`.
pub fn parse_attribute_modifiers(component: &Tag) -> Vec<ItemModifier> {
    let list = match component {
        Tag::List(l) => l,
        _ => return Vec::new(),
    };
    let mut out = Vec::with_capacity(list.len());
    for entry in list.iter() {
        let Some(c) = entry.as_compound() else { continue };
        let Some(attr) = c.get_str("type") else { continue };
        let Some(id) = c.get_str("id") else { continue };
        let Some(amount) = c.get("amount").and_then(Tag::as_f64) else {
            continue;
        };
        let Some(op) = c.get_str("operation").and_then(ModifierOp::from_name) else {
            continue;
        };
        out.push(ItemModifier {
            attribute: attr.to_string(),
            modifier_id: id.to_string(),
            amount,
            operation: op,
            slot_group: c.get_str("slot").map(str::to_string),
        });
    }
    out
}

/// `ItemAttributeModifiers.forEach`/`compute` semantics: collect modifiers
/// applicable to `slot` and apply them to `map` (as transient modifiers).
/// Returns the count applied.
pub fn apply_item_modifiers(
    map: &mut AttributeMap,
    item_modifiers: &[ItemModifier],
    slot: EquipmentSlot,
) -> usize {
    let mut n = 0;
    for (def, modifier) in item_modifiers_for_slot(item_modifiers, slot) {
        map.ensure(def).add_or_update_transient_modifier(modifier);
        n += 1;
    }
    n
}

/// The entries [`apply_item_modifiers`] would write, as a list — the shape a
/// caller that RECONCILES a live map (`health::reconcile_attributes`) needs:
/// it has to know the full desired transient set before it removes the ones the
/// entity's state no longer implies.
pub fn item_modifiers_for_slot(
    item_modifiers: &[ItemModifier],
    slot: EquipmentSlot,
) -> Vec<(&'static AttributeDef, AttributeModifier)> {
    let mut out = Vec::new();
    for m in item_modifiers {
        let group = m
            .slot_group
            .as_deref()
            .and_then(SlotGroup::from_name)
            .unwrap_or(SlotGroup::Any);
        if !group.matches(slot) {
            continue;
        }
        let Some(def) = by_name(&m.attribute) else { continue };
        out.push((
            def,
            AttributeModifier {
                id: m.modifier_id.clone(),
                amount: m.amount,
                operation: m.operation,
            },
        ));
    }
    out
}

/// Enchantment-driven attribute effect entries
/// (`EnchantmentAttributeEffect`): the `minecraft:attributes` component is a
/// list of `{attribute, amount: LevelBasedValue, id, operation}`.
/// Modifiers take the id suffix `/{slot_name}` (`idForSlot` in
/// `EnchantmentAttributeEffect`).
#[derive(Clone, Debug)]
pub struct EnchantAttributeModifier {
    /// Modifier id prefix (from the effect's `id` field; in vanilla the slot
    /// suffix is appended).
    pub id: String,
    /// Attribute name (`attribute` field).
    pub attribute: String,
    /// Evaluated `amount` (level-based value evaluated at the given level).
    pub amount: f64,
    pub operation: ModifierOp,
}

/// Collect attribute modifiers from an item's enchantments for one
/// equipment slot — `EnchantmentHelper.forEachModifier(stack, slot, …)`
/// (`EnchantmentHelper`). `components` is the item's component
/// patch (`Compound`), `enchant_levels` its `(id, level)` pairs as already
/// parsed from `minecraft:enchantments` (or
/// `minecraft:stored_enchantments` for books — see `enchant`).
pub fn collect_enchant_attribute_modifiers(
    reg: &enchant::Enchantments,
    components: &Compound,
    slot: EquipmentSlot,
    out: &mut Vec<EnchantAttributeModifier>,
) {
    enchant::for_each_effect_of_type::<enchant::types::Attributes>(
        reg,
        components,
        slot,
        |level, item| {
            for (name, amount, op, id) in &item.entries {
                out.push(EnchantAttributeModifier {
                    id: format!("{}/{}", id, slot.name()),
                    attribute: name.clone(),
                    amount: f64::from(amount.calculate(level)),
                    operation: *op,
                });
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_value_cache_invalidates_on_every_value_change() {
        let mut inst = AttributeInstance::new(&ATTACK_DAMAGE);
        let modifier = |id: &str, amount, operation| AttributeModifier {
            id: id.into(), amount, operation,
        };
        let check = |inst: &AttributeInstance| {
            let expected = inst.calculate_value();
            assert_eq!(inst.cached_value, expected, "every write refreshes the cached value eagerly");
            assert_eq!(inst.value_now(), expected);
        };
        check(&inst);
        inst.set_base_value(4.0);
        check(&inst);
        inst.add_transient_modifier(modifier("add", 5.0, ModifierOp::AddValue));
        check(&inst);
        inst.add_or_update_transient_modifier(modifier("base", 0.5, ModifierOp::AddMultipliedBase));
        check(&inst);
        inst.add_or_update_transient_modifier(modifier("base", 0.25, ModifierOp::AddMultipliedBase));
        check(&inst);
        inst.add_permanent_modifier(modifier("total", -0.2, ModifierOp::AddMultipliedTotal));
        check(&inst);
        inst.add_or_replace_permanent_modifier(modifier("total", 0.2, ModifierOp::AddMultipliedTotal));
        check(&inst);
        inst.remove_modifier("add");
        check(&inst);
        inst.remove_all_modifiers();
        check(&inst);
        inst.set_base_value(5000.0);
        check(&inst);
        inst.set_max_override(100.0);
        check(&inst);
        inst.set_clamp(false);
        check(&inst);
        assert_eq!(inst.value(), 5000.0);
        let mut cloned = inst.clone();
        cloned.set_base_value(3.0);
        check(&cloned);
        assert_eq!(inst.value_now(), 5000.0, "clones own independent caches");
        cloned.set_base_value(f64::NAN);
        check(&cloned);
        assert_eq!(cloned.value_now(), ATTACK_DAMAGE.min);
    }

    #[test]
    fn unchanged_attribute_writes_keep_the_shared_cache() {
        let mut inst = AttributeInstance::new(&MOVEMENT_SPEED);
        let modifier = AttributeModifier {
            id: "speed".into(), amount: 0.2, operation: ModifierOp::AddMultipliedTotal,
        };
        inst.add_transient_modifier(modifier.clone());
        let value = inst.value_now();
        inst.set_base_value(inst.base_value());
        inst.set_max_override(MOVEMENT_SPEED.max);
        inst.set_clamp(true);
        inst.add_or_update_transient_modifier(modifier.clone());
        assert!(!inst.add_transient_modifier(modifier));
        assert!(!inst.remove_modifier("missing"));
        assert_eq!(inst.cached_value, value);
    }

    #[test]
    fn vanilla_defaults() {
        let mut map = AttributeMap::player();
        assert_eq!(map.value("attack_damage"), 1.0);
        assert_eq!(map.value("attack_speed"), 4.0);
        assert_eq!(map.value("movement_speed"), 0.10000000149011612);
        assert_eq!(map.value("max_health"), 20.0);
        assert_eq!(map.value("safe_fall_distance"), 3.0);
        assert_eq!(map.value("fall_damage_multiplier"), 1.0);
        assert_eq!(map.value("block_interaction_range"), 4.5);
        assert_eq!(map.value("entity_interaction_range"), 3.0);
        assert_eq!(map.value("sweeping_damage_ratio"), 0.0);
        assert_eq!(map.value("armor"), 0.0);
        assert_eq!(map.value("armor_toughness"), 0.0);
    }

    /// 26.2 widened `knockback_resistance` to `[-2.0, 1.0]`
    /// (`Attributes`): negative values now AMPLIFY knockback
    /// (`power *= 1.0 - resistance`, `LivingEntity.knockback`,
    /// LivingEntity) and must survive `sanitize`.
    #[test]
    fn knockback_resistance_allows_negative_amplifiers() {
        assert_eq!(KNOCKBACK_RESISTANCE.min, -2.0);
        assert_eq!(KNOCKBACK_RESISTANCE.max, 1.0);
        assert_eq!(sanitize(&KNOCKBACK_RESISTANCE, -2.0), -2.0);
        assert_eq!(sanitize(&KNOCKBACK_RESISTANCE, -3.0), -2.0, "clamped to the -2.0 floor");
        assert_eq!(sanitize(&KNOCKBACK_RESISTANCE, 0.5), 0.5);
    }

    #[test]
    fn spigot_attribute_caps() {
        // `Attributes` #0-#2: the four Spigot-capped attributes
        // clamp to the configured maximum instead of the hardcoded one.
        let limits = AttributeLimits { max_health: 40.0, attack_damage: 100.0, ..AttributeLimits::VANILLA };
        let mut map = AttributeMap::player_with_limits(limits);
        map.ensure(&MAX_HEALTH).set_base_value(10_000.0);
        assert_eq!(map.value("max_health"), 40.0);
        map.ensure(&ATTACK_DAMAGE).set_base_value(5_000.0);
        assert_eq!(map.value("attack_damage"), 100.0);
        // Attributes Spigot leaves alone keep their vanilla maximum.
        map.ensure(&ARMOR).set_base_value(100.0);
        assert_eq!(map.value("armor"), 30.0);
        // A vanilla map keeps today's numbers.
        let mut vanilla = AttributeMap::player();
        vanilla.ensure(&MAX_HEALTH).set_base_value(10_000.0);
        assert_eq!(vanilla.value("max_health"), 1024.0);
        assert_eq!(vanilla.value("attack_damage"), 1.0);
    }

    #[test]
    fn modifier_evaluation() {
        let mut map = AttributeMap::player();
        let atk = map.ensure(&ATTACK_DAMAGE);
        atk.set_base_value(2.0);
        atk.add_transient_modifier(AttributeModifier {
            id: "a".into(),
            amount: 5.0,
            operation: ModifierOp::AddValue,
        });
        atk.add_transient_modifier(AttributeModifier {
            id: "b".into(),
            amount: 0.5,
            operation: ModifierOp::AddMultipliedBase,
        });
        atk.add_transient_modifier(AttributeModifier {
            id: "c".into(),
            amount: -0.2,
            operation: ModifierOp::AddMultipliedTotal,
        });
        // base = 2 + 5 = 7; addMultBase: 7 + 7*0.5 = 10.5; addMultTotal: *0.8 = 8.4
        assert!((map.value("attack_damage") - 8.4).abs() < 1e-9);
        // sanitize
        map.ensure(&ATTACK_DAMAGE).set_base_value(-5.0);
        assert_eq!(map.value("attack_damage"), 0.0); // clamped to min 0
    }

    #[test]
    fn slot_group_matching() {
        assert!(SlotGroup::Armor.matches(EquipmentSlot::Feet));
        assert!(SlotGroup::Armor.matches(EquipmentSlot::Chest));
        assert!(!SlotGroup::Armor.matches(EquipmentSlot::Mainhand));
        assert!(SlotGroup::Hand.matches(EquipmentSlot::Offhand));
        assert!(SlotGroup::Any.matches(EquipmentSlot::Body));
        assert!(!SlotGroup::Saddle.matches(EquipmentSlot::Body));
    }

    #[test]
    fn saddle_slot_is_modelled() {
        assert_eq!(EquipmentSlot::VALUES.len(), 8);
        assert_eq!(EquipmentSlot::VALUES[7], EquipmentSlot::Saddle);
        assert_eq!(EquipmentSlot::from_name("saddle"), Some(EquipmentSlot::Saddle));
        assert_eq!(EquipmentSlot::Saddle.name(), "saddle");
        assert!(SlotGroup::Saddle.matches(EquipmentSlot::Saddle));
        assert!(SlotGroup::Any.matches(EquipmentSlot::Saddle));
        assert!(!SlotGroup::Armor.matches(EquipmentSlot::Saddle));
        assert!(!SlotGroup::Body.matches(EquipmentSlot::Saddle));
        assert!(!SlotGroup::Hand.matches(EquipmentSlot::Saddle));
        assert!(!EquipmentSlot::Saddle.is_armor());
        for slot in EquipmentSlot::VALUES {
            assert_eq!(EquipmentSlot::from_name(slot.name()), Some(slot));
        }
    }

    /// `def_name_is` against the original predicate (`d.name == name ||
    /// d.name.strip_prefix("minecraft:") == Some(name)`) over every registry
    /// name, its bare form, and near-miss strings (prefix only, extra or
    /// missing characters, other namespaces).
    #[test]
    fn def_name_is_matches_original_predicate() {
        let mut probes: Vec<String> = vec![
            String::new(),
            "minecraft:".into(),
            "minecraft".into(),
            "minecraft:x".into(),
            "other:armor".into(),
            "armor:".into(),
            "minecraft:minecraft:armor".into(),
        ];
        for d in ALL {
            let bare = d.name.strip_prefix("minecraft:").unwrap_or(d.name);
            probes.push(bare.to_string());
            probes.push(d.name.to_string());
            probes.push(format!("{bare}s"));
            probes.push(bare[..bare.len() - 1].to_string());
        }
        for def in ALL {
            for p in &probes {
                let stripped = p.strip_prefix("minecraft:").unwrap_or(p);
                let original = def.name == stripped
                    || def.name.strip_prefix("minecraft:") == Some(stripped);
                assert_eq!(def_name_is(def.name, stripped), original, "{} vs {p:?}", def.name);
            }
        }
        // And the public lookups still resolve every registry entry both ways.
        for d in ALL {
            assert_eq!(by_name(d.name), Some(d));
            assert_eq!(by_name(d.name.strip_prefix("minecraft:").unwrap()), Some(d));
        }
    }

    /// The registry index is the definition's position, and every name (bare or prefixed) resolves to it.
    #[test]
    fn registry_index_is_positional_and_names_resolve() {
        for (i, d) in ALL.iter().enumerate() {
            assert_eq!(d.index, i, "{}", d.name);
            assert_eq!(index_by_name(d.name), Some(i), "{}", d.name);
            assert_eq!(index_by_name(&d.name["minecraft:".len()..]), Some(i), "{}", d.name);
        }
        assert_eq!(index_by_name("minecraft:nope"), None);
        assert_eq!(index_by_name("armour"), None);
        assert_eq!(index_by_name(""), None);
        assert_eq!(index_by_name("minecraft:"), None);
    }

    /// Name-keyed and definition-keyed reads agree for every registry entry, present or absent from the map,
    /// and the instance order is the registry order vanilla serialises (`Attributes`).
    #[test]
    fn slot_reads_match_name_reads_and_keep_order() {
        let mut map = AttributeMap::player();
        let order: Vec<&str> = map.instances().iter().map(|i| i.def.name).collect();
        // `LivingEntity.createLivingAttributes` order (`LivingEntity`), each name once.
        assert_eq!(&order[..3], ["minecraft:max_health", "minecraft:knockback_resistance", "minecraft:movement_speed"]);
        let mut unique = order.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), order.len());
        for d in ALL {
            assert_eq!(map.value_now(d.name), map.value_of_now(d), "{}", d.name);
            assert_eq!(map.value_now(&d.name["minecraft:".len()..]), map.value_of_now(d), "{}", d.name);
            assert_eq!(map.get(d.name).map(|i| i.def.index), map.index_of_now(d).map(|p| map.instances()[p].def.index));
        }
        // An entry the map lacks reads as its registry default, through both paths.
        let absent = ALL.iter().find(|d| map.index_of_now(*d).is_none()).expect("a registry entry the player lacks");
        assert_eq!(map.value_of_now(absent), absent.default);
        assert_eq!(map.value_now(absent.name), absent.default);
        // Writing through the definition path lands on the same instance the name path reads.
        map.ensure(absent).set_base_value(absent.default + 1.0);
        assert_eq!(map.value_now(absent.name), absent.default + 1.0);
        assert_eq!(map.value_of_now(absent), absent.default + 1.0);
        assert_eq!(map.instances().len(), order.len() + 1);
    }

    #[test]
    fn living_is_sparse_with_zero_heap_alloc_and_full_read_parity() {
        let mut map = AttributeMap::living();
        assert_eq!(map.instances().len(), 0);
        assert_eq!(map.instances.capacity(), 0);
        assert_eq!(map.value_now("max_health"), MAX_HEALTH.default);
        assert_eq!(map.value_of_now(&GRAVITY), GRAVITY.default);
        assert_eq!(map.get("movement_speed").unwrap().base_value(), MOVEMENT_SPEED.default);
        assert!(map.reset_base_value(&GRAVITY));
        assert!(map.materialize("max_health"));
        assert_eq!(map.instances().len(), 1);
        assert_eq!(map.syncable_instances().count(), 1);
    }

    /// A Spigot `settings.attribute.*.max` reaches the `RangedAttribute` maximum unvalidated
    /// (`SpigotConfig.attributeMaxes`, `SpigotConfig`; the constructor's range
    /// checks are bypassed by the field write, `RangedAttribute`). `Mth.clamp`
    /// (`Mth`) never panics on `.nan` or on a maximum below the minimum;
    /// `f64::clamp` does, and `AttributeInstance::calculate_value` runs it on the tick thread.
    /// Fail-before: `value_now()` panicked with `min > max` / `max is NaN`.
    #[test]
    fn unusable_spigot_cap_does_not_panic_the_value() {
        for max in [f64::NAN, 0.0, 0.5, -5.0] {
            let mut inst = AttributeInstance::new(&MAX_HEALTH);
            inst.set_base_value(30.0);
            inst.set_max_override(max);
            let v = inst.value_now();
            assert!(v.is_finite(), "an unusable cap must not put NaN into the attribute (max {max}): {v}");
            assert_eq!(v, 30.0, "an unusable maximum applies no upper cap (max {max})");
        }
        // A usable cap still clamps at the cap, and a NaN base still sanitizes to the minimum.
        let mut inst = AttributeInstance::new(&MAX_HEALTH);
        inst.set_base_value(5000.0);
        inst.set_max_override(64.0);
        assert_eq!(inst.value_now(), 64.0);
        inst.set_base_value(f64::NAN);
        assert_eq!(inst.value_now(), MAX_HEALTH.min);
    }

    /// `restore_persisted` and `ensure` share one slot per attribute, and new entries append in arrival order.
    #[test]
    fn restored_entries_share_slots_with_ensure() {
        let mut map = AttributeMap::empty();
        map.ensure(&MAX_HEALTH).set_base_value(30.0);
        assert!(map.restore_persisted("armor", 4.0, &[]));
        assert!(map.restore_persisted("minecraft:max_health", 25.0, &[]));
        let names: Vec<&str> = map.instances().iter().map(|i| i.def.name).collect();
        assert_eq!(names, ["minecraft:max_health", "minecraft:armor"]);
        assert_eq!(map.value_now("max_health"), 25.0);
        assert_eq!(map.value_of_now(&ARMOR), 4.0);
        assert!(!map.restore_persisted("minecraft:nope", 1.0, &[]));
        // Restored entries are remembered as persisted (the save pack keeps
        // them without materializing); untouched entries are not.
        assert!(map.is_persisted(&ARMOR));
        assert!(map.is_persisted(&MAX_HEALTH));
        assert!(!map.is_persisted(&MOVEMENT_SPEED));
        assert!(!map.get("armor").expect("restored").is_materialized());
    }

    #[test]
    fn pending_and_materialized_bitmasks_track_mutations() {
        let mut map = AttributeMap::player();
        assert!(!map.has_pending_sync());
        assert!(map.take_pending_sync().is_empty());
        assert!(map.take_pending_update().is_empty());
        assert!(!map.is_all_materialized(1u64 << ARMOR.index));

        assert!(map.materialize_of(&ARMOR));
        assert!(map.is_all_materialized(1u64 << ARMOR.index));
        assert!(map.has_pending_sync());
        assert_eq!(map.take_pending_sync(), vec![ARMOR.name]);
        assert!(!map.has_pending_sync());
        assert_eq!(map.take_pending_update(), vec![ARMOR.name]);
        assert!(map.take_pending_update().is_empty());

        // Read-only `ensure` without mutation must not cause false-positive `has_pending_sync`.
        let _ = map.ensure(&ARMOR).base_value();
        assert!(!map.has_pending_sync());

        // Real mutation through `ensure` sets both sync and update.
        map.ensure(&MAX_HEALTH).set_base_value(24.0);
        assert!(map.has_pending_sync());
        assert_eq!(map.take_pending_sync(), vec![MAX_HEALTH.name]);
        assert_eq!(map.take_pending_update(), vec![MAX_HEALTH.name]);
    }

    #[test]
    fn materialize_non_default_syncable_only_marks_non_default_or_modified_persisted() {
        let mut map = AttributeMap::player();
        // Default persisted values stay unmaterialized (no extra join traffic).
        assert!(map.restore_persisted("minecraft:max_health", 20.0, &[]));
        assert!(map.restore_persisted("minecraft:armor", 0.0, &[]));
        assert!(!map.materialize_non_default_syncable());
        assert!(!map.get("max_health").unwrap().is_materialized());
        assert!(!map.get("armor").unwrap().is_materialized());
        assert!(!map.has_pending_sync());

        // Non-default max_health (Double Health = 40.0) and permanent modifier materialize.
        let mut map2 = AttributeMap::player();
        assert!(map2.restore_persisted("minecraft:max_health", 40.0, &[]));
        assert!(map2.restore_persisted(
            "minecraft:armor",
            0.0,
            &[AttributeModifier {
                id: "minecraft:test_perm".to_string(),
                amount: 4.0,
                operation: ModifierOp::AddValue,
            }],
        ));
        assert!(map2.restore_persisted("minecraft:movement_speed", 0.10000000149011612, &[]));
        assert!(map2.materialize_non_default_syncable());
        assert!(map2.get("max_health").unwrap().is_materialized());
        assert!(map2.get("armor").unwrap().is_materialized());
        assert!(!map2.get("movement_speed").unwrap().is_materialized());
        let mut names: Vec<&str> = map2.syncable_instances().map(|i| i.def.name).collect();
        names.sort_unstable();
        assert_eq!(names, ["minecraft:armor", "minecraft:max_health"]);
    }
}
