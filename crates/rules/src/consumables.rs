//! Consumables — the `consumable` + `food` + `use_effects`/`use_cooldown` +
//! `potion_contents` data components for vanilla 26.1.2
//! (`world/item/component/Consumable`, `consume_effects/*`,
//! `world/item/alchemy/*`, `AbstractThrownPotion`/`AreaEffectCloud`).
//!
//! Everything is component-driven: golden apples, milk, chorus fruit and the
//! rest are parsed out of `mc_data::item::Item::components_snbt` (SNBT of the
//! `DataComponentPatch`, identical encoding to `RegistryComponentsReport`).

use crate::effects::{self, InstantOutcome, MobEffect, MobEffectInstance};
use mc_data::math::Vec3;
use mc_nbt::{Compound, Tag};

// ---------------------------------------------------------------------------
// Components
// ---------------------------------------------------------------------------

/// `ItemUseAnimation` (`world/item/ItemUseAnimation`) — wire order matters
/// for `ClientboundSetEntityMotionPacket`-adjacent use-state packets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UseAnimation {
    /// `NONE`.
    None = 0,
    /// `EAT` (arm swing).
    Eat = 1,
    /// `DRINK` (arm swing).
    Drink = 2,
    /// `BLOCK`.
    Block = 3,
    /// `BOW`.
    Bow = 4,
    /// `TRIDENT` / spear.
    Trident = 5,
    /// `CROSSBOW`.
    Crossbow = 6,
    /// `SPYGLASS`.
    Spyglass = 7,
    /// `TOOT_HORN`.
    TootHorn = 8,
    /// `BRUSH`.
    Brush = 9,
    /// `BUNDLE`.
    Bundle = 10,
    /// `SPEAR`.
    Spear = 11,
}

/// `Consumable` record (`world/item/component/Consumable`).
#[derive(Clone, Debug, PartialEq)]
pub struct Consumable {
    /// `consumeSeconds` (default 1.6 = 32 ticks).
    pub consume_seconds: f32,
    /// `animation`.
    pub animation: UseAnimation,
    /// `sound` — registry name of the `SoundEvent` (e.g.
    /// `minecraft:entity.generic.eat`).
    pub sound: String,
    /// `hasConsumeParticles`.
    pub has_consume_particles: bool,
    /// `onConsumeEffects`.
    pub on_consume_effects: Vec<ConsumeEffect>,
}

/// `DEFAULT_CONSUME_SECONDS` (`Consumable`).
pub const DEFAULT_CONSUME_SECONDS: f32 = 1.6;
/// `CONSUME_EFFECTS_INTERVAL` — sound/particle cadence during the hold
/// (`Consumable`).
pub const CONSUME_EFFECTS_INTERVAL: i32 = 4;
/// `CONSUME_EFFECTS_START_FRACTION` — silent head of the use bar
/// (`Consumable`).
pub const CONSUME_EFFECTS_START_FRACTION: f32 = 0.21875;
/// Particles emitted on the final gulp (`Consumable`).
pub const CONSUME_PARTICLE_COUNT: i32 = 16;
/// Particles emitted per `shouldEmitParticlesAndSounds` tick
/// (`ItemStack.onUseTick`, `ItemStack`).
pub const USE_TICK_PARTICLE_COUNT: i32 = 5;

/// Consume-effect payloads (`world/item/consume_effects/*`).
#[derive(Clone, Debug, PartialEq)]
pub enum ConsumeEffect {
    /// `apply_effects` — roll `probability`, then `addEffect` each.
    /// `ApplyStatusEffectsConsumeEffect`.
    ApplyEffects {
        /// Effects to apply (copied per hit).
        effects: Vec<MobEffectInstance>,
        /// `probability` (default 1.0): `random.nextFloat() >= p` skips all.
        probability: f32,
    },
    /// `remove_effects` — `removeEffect` for each listed effect.
    /// `RemoveStatusEffectsConsumeEffect`.
    RemoveEffects {
        /// Effect registry names (e.g. `minecraft:poison`).
        effects: Vec<String>,
    },
    /// `clear_all_effects` — `removeAllEffects` (milk).
    /// `ClearAllStatusEffectsConsumeEffect`.
    ClearAllEffects,
    /// `teleport_randomly` — chorus-fruit blink, `diameter` blocks.
    /// `TeleportRandomlyConsumeEffect`.
    TeleportRandomly {
        /// `diameter` (default 16.0).
        diameter: f32,
        /// `directionalParticles` (`optional`, default true,
        /// `TeleportRandomlyConsumeEffect`): the `levelEvent` 2017 burst.
        directional_particles: bool,
    },
    /// `play_sound` — sound at the entity after eating (ominous bottle).
    /// `PlaySoundConsumeEffect`.
    PlaySound {
        /// `SoundEvent` registry name.
        sound: String,
    },
}

/// `FoodProperties` component (`world/food/FoodProperties`).
/// `saturation` is the absolute value, not the modifier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoodComponent {
    /// `nutrition`.
    pub nutrition: i32,
    /// `saturation` (already multiplied — `nutrition*modifier*2` at build time).
    pub saturation: f32,
    /// `can_always_eat`.
    pub can_always_eat: bool,
}

/// `UseEffects` (`world/item/component/UseEffects`) — movement during use.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UseEffects {
    /// `can_sprint`.
    pub can_sprint: bool,
    /// `interact_vibrations`.
    pub interact_vibrations: bool,
    /// `speed_multiplier`.
    pub speed_multiplier: f32,
}

/// `UseEffects.DEFAULT` (`UseEffects`).
pub const USE_EFFECTS_DEFAULT: UseEffects = UseEffects {
    can_sprint: false,
    interact_vibrations: true,
    speed_multiplier: 0.2,
};

/// Parsed view of an item's consume-relevant components — from
/// `Item::components_snbt()` (`mc_data::item::Item`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConsumableItem {
    /// `minecraft:food`.
    pub food: Option<FoodComponent>,
    /// `minecraft:consumable` (defaults apply when present-but-partial).
    pub consumable: Option<Consumable>,
    /// `minecraft:potion_contents` — `potion` id + `custom_effects`.
    pub potion_contents: Option<PotionContents>,
    /// `minecraft:potion_duration_scale` (lingering = 0.25).
    pub potion_duration_scale: f32,
    /// `minecraft:use_effects`.
    pub use_effects: UseEffects,
    /// `minecraft:use_cooldown` seconds (`UseCooldown`).
    pub use_cooldown_seconds: Option<f32>,
    /// `minecraft:suspicious_stew_effects` — per-entry `(effect, duration)`.
    pub suspicious_stew_effects: Vec<MobEffectInstance>,
    /// `minecraft:ominous_bottle_amplifier` — 0..=4 (bad-omen level).
    pub ominous_bottle_amplifier: Option<i32>,
    /// `minecraft:use_remainder` item name (`UseRemainder.convertInto`).
    pub use_remainder: Option<String>,
    /// `minecraft:villager_food` — the `VillagerFood(int nutrition)` record
    /// (`world/item/component/VillagerFood`, 26.3). 26.3 replaced
    /// `Villager.FOOD_POINTS` (a hard-coded `Item → points` map) with this
    /// data component, so every villager food read goes through the item
    /// (`Villager`).
    pub villager_food: Option<i32>,
}

/// `PotionContents` record (`world/item/alchemy/PotionContents`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PotionContents {
    /// `potion` — `minecraft:potion` registry name, or None.
    pub potion: Option<String>,
    /// `custom_color` — packed RGB if present.
    pub custom_color: Option<i32>,
    /// `custom_effects`.
    pub custom_effects: Vec<MobEffectInstance>,
    /// `custom_name`.
    pub custom_name: Option<String>,
}

// ---------------------------------------------------------------------------
// Instruments (`world/item/Instrument`, `InstrumentItem`)
// ---------------------------------------------------------------------------

/// One `Instrument` registry entry (`Instrument` — `soundEvent`,
/// `useDuration`, `range`, `description`). The 26.2 `minecraft:instrument`
/// registry has exactly the eight goat horns
/// (`generated/data/minecraft/instrument/*.json`); every sound is
/// `minecraft:item.goat_horn.sound.N`, every duration 7.0 s and range 256.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Instrument {
    /// The registry id (`minecraft:instrument`); `synced_registries.json`
    /// order is admire 0, call 1, dream 2, feel 3, ponder 4, seek 5, sing 6,
    /// yearn 7.
    pub id: i32,
    /// Registry name, e.g. `minecraft:ponder_goat_horn`.
    pub name: &'static str,
    /// `soundEvent` — the instrument's own sound.
    pub sound_event: &'static str,
    /// `useDuration` in seconds (7.0 for every goat horn).
    pub use_duration: f32,
    /// `range` — the sound's nominal block range; the played volume is
    /// `range / 16` (`InstrumentItem`).
    pub range: f32,
    /// `durabilityDamage` — 26.3 added the field
    /// (`Instrument`, `NON_NEGATIVE_INT.optionalFieldOf(
    /// "durability_damage", 0)`); no vanilla entry sets it
    /// (`data/minecraft/instrument/*.json`), so the horn never wears in the
    /// vanilla registry, but a pack that sets it does
    /// (`InstrumentItem`).
    pub durability_damage: i32,
}

/// The whole `minecraft:instrument` registry, in registry-id order.
pub static INSTRUMENTS: [Instrument; 8] = [
    Instrument { id: 0, name: "minecraft:admire_goat_horn", sound_event: "minecraft:item.goat_horn.sound.4", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 1, name: "minecraft:call_goat_horn", sound_event: "minecraft:item.goat_horn.sound.5", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 2, name: "minecraft:dream_goat_horn", sound_event: "minecraft:item.goat_horn.sound.7", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 3, name: "minecraft:feel_goat_horn", sound_event: "minecraft:item.goat_horn.sound.3", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 4, name: "minecraft:ponder_goat_horn", sound_event: "minecraft:item.goat_horn.sound.0", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 5, name: "minecraft:seek_goat_horn", sound_event: "minecraft:item.goat_horn.sound.2", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 6, name: "minecraft:sing_goat_horn", sound_event: "minecraft:item.goat_horn.sound.1", use_duration: 7.0, range: 256.0, durability_damage: 0 },
    Instrument { id: 7, name: "minecraft:yearn_goat_horn", sound_event: "minecraft:item.goat_horn.sound.6", use_duration: 7.0, range: 256.0, durability_damage: 0 },
];

/// `minecraft:instrument` registry id → entry.
pub fn instrument_by_id(id: i32) -> Option<&'static Instrument> {
    INSTRUMENTS.iter().find(|i| i.id == id)
}

/// Registry name → entry (`minecraft:` prefix optional).
pub fn instrument_by_name(name: &str) -> Option<&'static Instrument> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    INSTRUMENTS
        .iter()
        .find(|i| i.name.strip_prefix("minecraft:").unwrap_or(i.name) == name)
}

impl Instrument {
    /// `Mth.floor(instrument.useDuration() * 20.0F)` — the cooldown
    /// `InstrumentItem.use` applies and the `getUseDuration` value
    /// (`InstrumentItem`): 7.0 s → 140 ticks.
    #[inline]
    pub fn use_ticks(&self) -> i32 {
        (self.use_duration * 20.0) as i32
    }

    /// `instrument.range() / 16.0F` — the played volume
    /// (`InstrumentItem`): 256 → 16.
    #[inline]
    pub fn volume(&self) -> f32 {
        self.range / 16.0
    }
}

// ---------------------------------------------------------------------------
// SNBT parsing (DataComponentPatch encoding)
// ---------------------------------------------------------------------------

fn get_f(tag: Option<&Tag>, _key: &str) -> Option<f64> {
    tag.and_then(|t| t.as_f64())
}

fn get_bool(tag: Option<&Tag>, _key: &str) -> Option<bool> {
    tag.and_then(|t| match t {
        Tag::Byte(b) => Some(*b != 0),
        Tag::String(s) => Some(s == "true"),
        _ => None,
    })
}

/// Parse `minecraft:food` component → [`FoodComponent`].
pub fn parse_food(c: &Compound) -> FoodComponent {
    FoodComponent {
        nutrition: get_f(c.get("nutrition"), "nutrition").unwrap_or(0.0) as i32,
        saturation: get_f(c.get("saturation"), "saturation").unwrap_or(0.0) as f32,
        can_always_eat: get_bool(c.get("can_always_eat"), "can_always_eat").unwrap_or(false),
    }
}

/// Parse `minecraft:consumable` (`Consumable.CODEC` defaults applied —
/// `Consumable`).
pub fn parse_consumable(c: &Compound) -> Consumable {
    let animation = match c.get_str("animation").unwrap_or("eat") {
        "none" => UseAnimation::None,
        "drink" => UseAnimation::Drink,
        "block" => UseAnimation::Block,
        "bow" => UseAnimation::Bow,
        "trident" => UseAnimation::Trident,
        "crossbow" => UseAnimation::Crossbow,
        "spyglass" => UseAnimation::Spyglass,
        "toot_horn" => UseAnimation::TootHorn,
        "brush" => UseAnimation::Brush,
        "bundle" => UseAnimation::Bundle,
        "spear" => UseAnimation::Spear,
        _ => UseAnimation::Eat,
    };
    let sound = c
        .get_str("sound")
        .unwrap_or(match animation {
            UseAnimation::Drink => "minecraft:entity.generic.drink",
            _ => "minecraft:entity.generic.eat",
        })
        .to_string();
    let has_particles = get_bool(c.get("has_consume_particles"), "has_consume_particles")
        .unwrap_or(true);
    let mut effects = Vec::new();
    if let Some(list) = c.get_list("on_consume_effects") {
        for tag in list.iter() {
            if let Some(e) = parse_consume_effect(tag) {
                effects.push(e);
            }
        }
    }
    Consumable {
        consume_seconds: get_f(c.get("consume_seconds"), "consume_seconds")
            .unwrap_or(DEFAULT_CONSUME_SECONDS as f64) as f32,
        animation,
        sound,
        has_consume_particles: has_particles,
        on_consume_effects: effects,
    }
}

/// Parse `minecraft:death_protection` (`DeathProtection.CODEC`: the
/// `death_effects` list, same shape as a consumable's `on_consume_effects`).
pub fn parse_death_protection(c: &Compound) -> Vec<ConsumeEffect> {
    let mut effects = Vec::new();
    if let Some(list) = c.get_list("death_effects") {
        for tag in list.iter() {
            if let Some(e) = parse_consume_effect(tag) {
                effects.push(e);
            }
        }
    }
    effects
}

/// Parse one `ConsumeEffect` SNBT (`ConsumeEffect.CODEC` —
/// `consume_effects/ConsumeEffect`).
pub fn parse_consume_effect(tag: &Tag) -> Option<ConsumeEffect> {
    let c = tag.as_compound()?;
    let ty = c.get_str("type")?.strip_prefix("minecraft:").unwrap_or_else(|| {
        // registry names carry no namespace on vanilla defaults? they do;
        // keep tolerant anyway.
        c.get_str("type").unwrap_or("")
    });
    match ty {
        "apply_effects" => {
            let mut effects = Vec::new();
            if let Some(list) = c.get_list("effects") {
                for t in list.iter() {
                    if let Some(inst) = effects::parse_instance(t) {
                        effects.push(inst);
                    }
                }
            }
            let probability = get_f(c.get("probability"), "probability").unwrap_or(1.0) as f32;
            Some(ConsumeEffect::ApplyEffects {
                effects,
                probability,
            })
        }
        "remove_effects" => {
            // `HolderSet<MobEffect>` (`RemoveStatusEffectsConsumeEffect.CODEC`):
            // `"name"`, `["name", …]` or `"#tag"` for every entry, and the same
            // pair wrapped as `{tag:"…"}` / `{entries:[…]}`. A tag expands to its
            // registry contents (`RegistryCodecs.homogeneousList`); an unknown
            // tag expands to nothing, which is what vanilla's empty holder set
            // removes (`RemoveStatusEffectsConsumeEffect`).
            let mut effects = Vec::new();
            let mut push_entry = |s: &str| expand_effect_entry(s, &mut effects);
            match c.get("effects") {
                Some(Tag::String(s)) => push_entry(s),
                Some(Tag::List(l)) => {
                    for t in l.iter() {
                        if let Some(s) = t.as_str() {
                            push_entry(s);
                        }
                    }
                }
                Some(Tag::Compound(h)) => {
                    if let Some(s) = h.get_str("tag") {
                        push_entry(&format!("#{s}"));
                    } else if let Some(l) = h.get_list("entries") {
                        for t in l.iter() {
                            if let Some(s) = t.as_str() {
                                push_entry(s);
                            }
                        }
                    }
                }
                _ => {}
            }
            Some(ConsumeEffect::RemoveEffects { effects })
        }
        "clear_all_effects" => Some(ConsumeEffect::ClearAllEffects),
        "teleport_randomly" => Some(ConsumeEffect::TeleportRandomly {
            diameter: get_f(c.get("diameter"), "diameter").unwrap_or(16.0) as f32,
            directional_particles: get_bool(c.get("directional_particles"), "directional_particles").unwrap_or(true),
        }),
        "play_sound" => Some(ConsumeEffect::PlaySound {
            sound: c.get_str("sound").unwrap_or("").to_string(),
        }),
        _ => None,
    }
}

/// One `HolderSet<MobEffect>` entry: a plain registry name, or `#tag` expanded
/// to every effect in the tag (`minecraft:mob_effect` tags).
fn expand_effect_entry(entry: &str, out: &mut Vec<String>) {
    if let Some(tag) = entry.strip_prefix('#') {
        let name = if tag.contains(':') { tag.to_string() } else { format!("minecraft:{tag}") };
        if let Some(ids) = mc_data::tags::sorted("minecraft:mob_effect", &name) {
            for id in ids {
                if let Some(n) = mc_data::registry::entry_name("minecraft:mob_effect", *id as i32) {
                    out.push(n.to_string());
                }
            }
        }
        return;
    }
    // A dangling `#` or an empty entry is not an effect.
    if entry.is_empty() {
        return;
    }
    out.push(entry.to_string());
}

/// Parse `minecraft:potion_contents` (`PotionContents.FULL_CODEC` —
/// `PotionContents`; the bare-string alternative decodes to
/// `potion` only).
pub fn parse_potion_contents(tag: &Tag) -> Option<PotionContents> {
    match tag {
        Tag::String(s) => Some(PotionContents {
            potion: Some(s.clone()),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        }),
        Tag::Compound(c) => {
            let potion = c.get_str("potion").map(|s| s.to_string());
            let custom_color = c.get("custom_color").and_then(|t| t.as_f64()).map(|v| v as i32);
            let custom_name = c.get_str("custom_name").map(|s| s.to_string());
            let mut custom_effects = Vec::new();
            if let Some(list) = c.get_list("custom_effects") {
                for t in list.iter() {
                    if let Some(inst) = effects::parse_instance(t) {
                        custom_effects.push(inst);
                    }
                }
            }
            Some(PotionContents {
                potion,
                custom_color,
                custom_effects,
                custom_name,
            })
        }
        _ => None,
    }
}

/// Parse `minecraft:use_effects` (`UseEffects.CODEC`, `UseEffects`).
pub fn parse_use_effects(c: &Compound) -> UseEffects {
    UseEffects {
        can_sprint: get_bool(c.get("can_sprint"), "can_sprint").unwrap_or(USE_EFFECTS_DEFAULT.can_sprint),
        interact_vibrations: get_bool(c.get("interact_vibrations"), "interact_vibrations")
            .unwrap_or(USE_EFFECTS_DEFAULT.interact_vibrations),
        speed_multiplier: get_f(c.get("speed_multiplier"), "speed_multiplier")
            .unwrap_or(USE_EFFECTS_DEFAULT.speed_multiplier as f64) as f32,
    }
}

/// Parse `minecraft:suspicious_stew_effects` list → instances
/// (`SuspiciousStewEffects.Entry`, default duration 160 — `SuspiciousStewEffects`).
pub fn parse_stew_effects(tag: &Tag) -> Vec<MobEffectInstance> {
    let mut out = Vec::new();
    if let Some(list) = tag.as_list() {
        for t in list.iter() {
            if let Some(c) = t.as_compound() {
                if let Some(id) = c.get_str("id") {
                    if let Some(eff) = MobEffect::from_name(id) {
                        let duration = c
                            .get("duration")
                            .and_then(|t| t.as_f64())
                            .unwrap_or(160.0) as i32;
                        out.push(MobEffectInstance::with_details(
                            eff, duration, 0, false, true, true,
                        ));
                    }
                }
            }
        }
    }
    out
}

/// Parse an item's whole consume surface from its `components_snbt` patch
/// (`Item::components_snbt`). `None` → all defaults/empty.
pub fn parse_item_components(item: mc_data::item::Item) -> ConsumableItem {
    let mut out = ConsumableItem {
        potion_duration_scale: 1.0,
        use_effects: USE_EFFECTS_DEFAULT,
        ..Default::default()
    };
    let Some(snbt) = item.components_snbt() else {
        return out;
    };
    let Ok(Tag::Compound(patch)) = mc_nbt::snbt::parse(snbt) else {
        return out;
    };
    if let Some(c) = patch.get_compound("minecraft:food") {
        out.food = Some(parse_food(c));
    }
    if let Some(c) = patch.get_compound("minecraft:villager_food") {
        out.villager_food = c.get_int("nutrition");
    }
    if let Some(c) = patch.get_compound("minecraft:consumable") {
        out.consumable = Some(parse_consumable(c));
    }
    if let Some(t) = patch.get("minecraft:potion_contents") {
        out.potion_contents = parse_potion_contents(t);
    }
    if let Some(v) = patch.get("minecraft:potion_duration_scale").and_then(|t| t.as_f64()) {
        out.potion_duration_scale = v as f32;
    }
    if let Some(c) = patch.get_compound("minecraft:use_effects") {
        out.use_effects = parse_use_effects(c);
    }
    if let Some(c) = patch.get_compound("minecraft:use_cooldown") {
        out.use_cooldown_seconds = c.get("seconds").and_then(|t| t.as_f64()).map(|v| v as f32);
    }
    if let Some(t) = patch.get("minecraft:suspicious_stew_effects") {
        out.suspicious_stew_effects = parse_stew_effects(t);
    }
    if let Some(v) = patch.get("minecraft:ominous_bottle_amplifier").and_then(|t| t.as_f64()) {
        out.ominous_bottle_amplifier = Some(v as i32);
    }
    if let Some(c) = patch.get_compound("minecraft:use_remainder") {
        out.use_remainder = c.get_str("id").map(|s| s.to_string());
    }
    out
}

/// Every item's parsed consume surface, built once on first use. The input
/// (`Item::components_snbt`) is the static `items.json` data of the pinned
/// release — it cannot change at runtime — so the parse is exactly the typed
/// component read vanilla does (`ItemStack.get(DataComponents.…)`,
/// `Villager`: zero per-tick cost there). Without this table the
/// SNBT string was re-parsed on every read; the villager brain snapshot alone
/// ran it per inventory slot per villager per tick.
static ITEM_COMPONENTS: std::sync::LazyLock<Vec<ConsumableItem>> = std::sync::LazyLock::new(|| {
    (0..mc_data::item::Item::count())
        .map(|id| parse_item_components(mc_data::item::Item(id as u16)))
        .collect()
});

/// The cached parse of an item's default components — the same value
/// [`parse_item_components`] computes, without re-parsing the SNBT. The table
/// is `Item::COUNT` entries built once (the parsed data rides on the static
/// item data), so it neither grows nor allocates per call. Reads
/// that apply no per-stack patch (the villager food counting,
/// `Villager.countFoodPointsInInventory`, `Villager`) use this
/// directly; reads that merge patch overrides clone it as their base.
pub fn item_components(item: mc_data::item::Item) -> &'static ConsumableItem {
    &ITEM_COMPONENTS[item.0 as usize]
}

// ---------------------------------------------------------------------------
// Consumable driver (`Consumable` + `LivingEntity` use pipeline)
// ---------------------------------------------------------------------------

/// `Consumable.consumeTicks` (`Consumable`): `(int)(seconds*20)`.
/// 1.6 s → 32 ticks, honey 2.0 → 40, kelp 0.8 → 16.
#[inline]
pub fn consume_ticks(consumable: &Consumable) -> i32 {
    (consumable.consume_seconds * 20.0) as i32
}

/// `UseCooldown.ticks` (`UseCooldown`): `(int)(seconds*20)`.
#[inline]
pub fn cooldown_ticks(seconds: f32) -> i32 {
    (seconds * 20.0) as i32
}

/// `Consumable.canConsume` (`Consumable`): the item must either
/// carry no `food` component (non-foods always consumable) or the user must be
/// a player who `canEat(canAlwaysEat)`.
pub fn can_consume(
    consumable_item: &ConsumableItem,
    is_player: bool,
    invulnerable: bool,
    food_needs_food: bool,
) -> bool {
    match consumable_item.food {
        None => true,
        Some(f) => is_player && (invulnerable || f.can_always_eat || food_needs_food),
    }
}

/// `Consumable.startConsuming` (`Consumable`) — whether the use is
/// over-time (`consumeTicks > 0` → begin holding) or instant.
#[inline]
pub fn consumes_over_time(consumable: &Consumable) -> bool {
    consume_ticks(consumable) > 0
}

/// `Consumable.shouldEmitParticlesAndSounds` (`Consumable`):
/// during the hold, after `floor(consumeTicks*0.21875)` used ticks, every 4
/// remaining ticks emit 5 particles + the use sound.
pub fn should_emit_particles_and_sounds(consumable: &Consumable, use_item_remaining_ticks: i32) -> bool {
    let consume_ticks = consume_ticks(consumable);
    let used = consume_ticks - use_item_remaining_ticks;
    let wait = (consume_ticks as f32 * CONSUME_EFFECTS_START_FRACTION) as i32;
    used > wait && use_item_remaining_ticks % CONSUME_EFFECTS_INTERVAL == 0
}

/// Sound volume/pitch emitted while consuming
/// (`Consumable.emitParticlesAndSounds`, `Consumable`).
/// `next_float_a`/`next_float_b`/`triangle` come from `user.getRandom()`:
/// eat = `nextBoolean ? 0.5 : 1.0` volume and `triangle(1.0, 0.2)` pitch;
/// drink = `0.5` volume, `randomBetween(0.9, 1.0)` pitch.
pub fn consume_sound_params<R: rand::Rng>(
    random: &mut R,
    consumable: &Consumable,
) -> (f32, f32) {
    if consumable.animation == UseAnimation::Drink {
        (0.5, random.random_range(0.9f32..1.0))
    } else {
        let vol = if random.random_bool(0.5) { 0.5 } else { 1.0 };
        let pitch = triangle_f32(random, 1.0, 0.2);
        (vol, pitch)
    }
}

/// `RandomSource.triangle` (`RandomSource`).
#[inline]
fn triangle_f32<R: rand::Rng>(random: &mut R, mean: f32, spread: f32) -> f32 {
    mean + spread * (random.random::<f32>() - random.random::<f32>())
}

/// The user-side surface a `ConsumeEffect.apply(level, stack, user)` drives
/// (`world/item/consume_effects/*`). The server implements it over the player
/// or mob; the rules layer owns only the sequencing and the probability roll.
pub trait ConsumeTarget {
    /// `user.getRandom().nextFloat()` — the user's own random stream
    /// (`ApplyStatusEffectsConsumeEffect`).
    fn next_float(&mut self) -> f32;
    /// `user.addEffect(new MobEffectInstance(effect))`; returns
    /// whether the effect was applied.
    fn add_effect(&mut self, effect: MobEffectInstance) -> bool;
    /// `user.removeEffect(effect)` (`RemoveStatusEffectsConsumeEffect`).
    fn remove_effect(&mut self, effect_id: u16) -> bool;
    /// `user.removeAllEffects()` (`ClearAllStatusEffectsConsumeEffect`).
    fn remove_all_effects(&mut self) -> bool;
    /// `TeleportRandomlyConsumeEffect.apply` — the 16-attempt blink with
    /// `diameter` and the `directionalParticles` flag (`TeleportRandomlyConsumeEffect`).
    fn teleport_randomly(&mut self, diameter: f32, directional_particles: bool) -> bool;
    /// `level.playSound(null, user.blockPosition(), sound, user.getSoundSource(),
    /// 1.0F, 1.0F)` (`PlaySoundConsumeEffect`).
    fn play_sound(&mut self, sound: &str) -> bool;
}

/// `Consumable.onConsume`'s effect loop and `DeathProtection.applyEffects`:
/// `effects.forEach(effect -> effect.apply(level, stack, user))` in list order
/// (`Consumable`, `DeathProtection`). Returns whether any
/// effect reported a change (vanilla's return value; the two callers ignore it).
pub fn apply_consume_effects<T: ConsumeTarget>(effects: &[ConsumeEffect], user: &mut T) -> bool {
    let mut any = false;
    for effect in effects {
        any |= apply_consume_effect(effect, user);
    }
    any
}

/// One `ConsumeEffect.apply` call.
pub fn apply_consume_effect<T: ConsumeTarget>(effect: &ConsumeEffect, user: &mut T) -> bool {
    match effect {
        ConsumeEffect::ApplyEffects { effects, probability } => {
            // `if (user.getRandom().nextFloat() >= this.probability) return false;`
            // (`ApplyStatusEffectsConsumeEffect`) — one roll per entry.
            if user.next_float() >= *probability {
                return false;
            }
            let mut any = false;
            for instance in effects {
                if user.add_effect(instance.clone()) {
                    any = true;
                }
            }
            any
        }
        ConsumeEffect::RemoveEffects { effects } => {
            let mut any = false;
            for name in effects {
                if let Some(effect) = MobEffect::from_name(name) {
                    if user.remove_effect(effect.id) {
                        any = true;
                    }
                }
            }
            any
        }
        ConsumeEffect::ClearAllEffects => user.remove_all_effects(),
        ConsumeEffect::TeleportRandomly { diameter, directional_particles } => {
            user.teleport_randomly(*diameter, *directional_particles)
        }
        ConsumeEffect::PlaySound { sound } => user.play_sound(sound),
    }
}

/// `TeleportRandomlyConsumeEffect.apply` — roll one blink candidate position
/// (`TeleportRandomlyConsumeEffect`). Up to 16 attempts; each
/// candidate is `user_pos + (rand-0.5)*diameter` per axis, `y` clamped to the
/// world's logical height. Returns the candidate; the caller runs
/// `randomTeleport` and retries on failure.
pub fn teleport_randomly_attempt<R: rand::Rng>(
    random: &mut R,
    pos: Vec3,
    diameter: f32,
    min_y: f64,
    logical_height: f64,
) -> Vec3 {
    Vec3::new(
        pos.x + (random.random::<f64>() - 0.5) * diameter as f64,
        (pos.y + (random.random::<f64>() - 0.5) * diameter as f64)
            .clamp(min_y, min_y + logical_height - 1.0),
        pos.z + (random.random::<f64>() - 0.5) * diameter as f64,
    )
}

/// `TELEPORT_RANDOMLY` attempt budget (`TeleportRandomlyConsumeEffect`).
pub const TELEPORT_RANDOMLY_ATTEMPTS: i32 = 16;

// ---------------------------------------------------------------------------
// Potions (`world/item/alchemy/Potions` + `PotionContents` drink path)
// ---------------------------------------------------------------------------

/// One potion entry — `new Potion(name, effects...)`.
#[derive(Clone, Copy, Debug)]
pub struct Potion {
    /// Registry name.
    pub name: &'static str,
    /// Base effects — `(effect_name, duration_ticks, amplifier)`.
    /// `new MobEffectInstance(effect, duration, amplifier)` defaults apply.
    pub effects: &'static [(&'static str, i32, i32)],
    /// `hasInstantEffects` — drives splash color packet event id
    /// (`AbstractThrownPotion`).
    pub has_instant_effects: bool,
}

const fn potion(
    name: &'static str,
    effects: &'static [(&'static str, i32, i32)],
) -> Potion {
    let mut instant = false;
    let mut i = 0;
    while i < effects.len() {
        let (n, _, _) = effects[i];
        if const_str_eq(n, "minecraft:instant_health") || const_str_eq(n, "minecraft:instant_damage") {
            instant = true;
        }
        i += 1;
    }
    Potion {
        name,
        effects,
        has_instant_effects: instant,
    }
}

const fn const_str_eq(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    if x.len() != y.len() {
        return false;
    }
    let mut i = 0;
    while i < x.len() {
        if x[i] != y[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// `Potions` registry table (`Potions`) — entry order = registry id.
pub static POTIONS: &[Potion] = &[
    // 0 water
    potion("minecraft:water", &[]),
    // 1 mundane
    potion("minecraft:mundane", &[]),
    // 2 thick
    potion("minecraft:thick", &[]),
    // 3 awkward
    potion("minecraft:awkward", &[]),
    // 4 night_vision
    potion(
        "minecraft:night_vision",
        &[("minecraft:night_vision", 3600, 0)],
    ),
    // 5 long_night_vision
    potion(
        "minecraft:long_night_vision",
        &[("minecraft:night_vision", 9600, 0)],
    ),
    // 6 invisibility
    potion(
        "minecraft:invisibility",
        &[("minecraft:invisibility", 3600, 0)],
    ),
    // 7 long_invisibility
    potion(
        "minecraft:long_invisibility",
        &[("minecraft:invisibility", 9600, 0)],
    ),
    // 8 leaping
    potion("minecraft:leaping", &[("minecraft:jump_boost", 3600, 0)]),
    // 9 long_leaping
    potion(
        "minecraft:long_leaping",
        &[("minecraft:jump_boost", 9600, 0)],
    ),
    // 10 strong_leaping
    potion(
        "minecraft:strong_leaping",
        &[("minecraft:jump_boost", 1800, 1)],
    ),
    // 11 fire_resistance
    potion(
        "minecraft:fire_resistance",
        &[("minecraft:fire_resistance", 3600, 0)],
    ),
    // 12 long_fire_resistance
    potion(
        "minecraft:long_fire_resistance",
        &[("minecraft:fire_resistance", 9600, 0)],
    ),
    // 13 swiftness
    potion("minecraft:swiftness", &[("minecraft:speed", 3600, 0)]),
    // 14 long_swiftness
    potion("minecraft:long_swiftness", &[("minecraft:speed", 9600, 0)]),
    // 15 strong_swiftness
    potion("minecraft:strong_swiftness", &[("minecraft:speed", 1800, 1)]),
    // 16 slowness
    potion("minecraft:slowness", &[("minecraft:slowness", 1800, 0)]),
    // 17 long_slowness
    potion(
        "minecraft:long_slowness",
        &[("minecraft:slowness", 4800, 0)],
    ),
    // 18 strong_slowness
    potion(
        "minecraft:strong_slowness",
        &[("minecraft:slowness", 400, 3)],
    ),
    // 19 turtle_master
    potion(
        "minecraft:turtle_master",
        &[
            ("minecraft:slowness", 400, 3),
            ("minecraft:resistance", 400, 2),
        ],
    ),
    // 20 long_turtle_master
    potion(
        "minecraft:long_turtle_master",
        &[
            ("minecraft:slowness", 800, 3),
            ("minecraft:resistance", 800, 2),
        ],
    ),
    // 21 strong_turtle_master
    potion(
        "minecraft:strong_turtle_master",
        &[
            ("minecraft:slowness", 400, 5),
            ("minecraft:resistance", 400, 3),
        ],
    ),
    // 22 water_breathing
    potion(
        "minecraft:water_breathing",
        &[("minecraft:water_breathing", 3600, 0)],
    ),
    // 23 long_water_breathing
    potion(
        "minecraft:long_water_breathing",
        &[("minecraft:water_breathing", 9600, 0)],
    ),
    // 24 healing
    potion("minecraft:healing", &[("minecraft:instant_health", 1, 0)]),
    // 25 strong_healing
    potion(
        "minecraft:strong_healing",
        &[("minecraft:instant_health", 1, 1)],
    ),
    // 26 harming
    potion("minecraft:harming", &[("minecraft:instant_damage", 1, 0)]),
    // 27 strong_harming
    potion(
        "minecraft:strong_harming",
        &[("minecraft:instant_damage", 1, 1)],
    ),
    // 28 poison
    potion("minecraft:poison", &[("minecraft:poison", 900, 0)]),
    // 29 long_poison
    potion("minecraft:long_poison", &[("minecraft:poison", 1800, 0)]),
    // 30 strong_poison
    potion("minecraft:strong_poison", &[("minecraft:poison", 432, 1)]),
    // 31 regeneration
    potion("minecraft:regeneration", &[("minecraft:regeneration", 900, 0)]),
    // 32 long_regeneration
    potion(
        "minecraft:long_regeneration",
        &[("minecraft:regeneration", 1800, 0)],
    ),
    // 33 strong_regeneration
    potion(
        "minecraft:strong_regeneration",
        &[("minecraft:regeneration", 450, 1)],
    ),
    // 34 strength
    potion("minecraft:strength", &[("minecraft:strength", 3600, 0)]),
    // 35 long_strength
    potion("minecraft:long_strength", &[("minecraft:strength", 9600, 0)]),
    // 36 strong_strength
    potion(
        "minecraft:strong_strength",
        &[("minecraft:strength", 1800, 1)],
    ),
    // 37 weakness
    potion("minecraft:weakness", &[("minecraft:weakness", 1800, 0)]),
    // 38 long_weakness
    potion(
        "minecraft:long_weakness",
        &[("minecraft:weakness", 4800, 0)],
    ),
    // 39 luck
    potion("minecraft:luck", &[("minecraft:luck", 6000, 0)]),
    // 40 slow_falling
    potion(
        "minecraft:slow_falling",
        &[("minecraft:slow_falling", 1800, 0)],
    ),
    // 41 long_slow_falling
    potion(
        "minecraft:long_slow_falling",
        &[("minecraft:slow_falling", 4800, 0)],
    ),
    // 42 wind_charged
    potion(
        "minecraft:wind_charged",
        &[("minecraft:wind_charged", 3600, 0)],
    ),
    // 43 weaving
    potion("minecraft:weaving", &[("minecraft:weaving", 3600, 0)]),
    // 44 oozing
    potion("minecraft:oozing", &[("minecraft:oozing", 3600, 0)]),
    // 45 infested
    potion("minecraft:infested", &[("minecraft:infested", 3600, 0)]),
    potion("minecraft:freezing", &[("minecraft:freezing", 900, 0)]),
    potion("minecraft:long_freezing", &[("minecraft:freezing", 1800, 0)]),
];

/// `Potion` lookup by registry name (`"minecraft:strong_healing"` or
/// `"strong_healing"`).
pub fn potion_by_name(name: &str) -> Option<&'static Potion> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    POTIONS
        .iter()
        .find(|p| p.name.strip_prefix("minecraft:") == Some(short))
}

impl Potion {
    /// `getEffects()` — resolved instances (no scaling).
    pub fn instances(&self) -> Vec<MobEffectInstance> {
        self.effects
            .iter()
            .filter_map(|(name, duration, amp)| {
                MobEffect::from_name(name).map(|eff| {
                    MobEffectInstance::with_details(eff, *duration, *amp, false, true, true)
                })
            })
            .collect()
    }
}

/// `PotionContents.getAllEffects` (`PotionContents`) — base potion
/// effects plus custom effects (potion ignored entirely when absent).
pub fn potion_contents_effects(contents: &PotionContents) -> Vec<MobEffectInstance> {
    let mut out = Vec::new();
    if let Some(name) = &contents.potion {
        if let Some(p) = potion_by_name(name) {
            out.extend(p.instances());
        }
    }
    out.extend(contents.custom_effects.iter().cloned());
    out
}

/// `PotionContents.getColorOr(-13083194)` (`PotionContents`): the
/// water default — the tint of a bottle with no effects, and the data the
/// experience bottle's impact event carries (`ThrownExperienceBottle`).
pub const WATER_COLOR: i32 = -13083194;

/// `PotionContents.getColor` (`PotionContents`): the explicit
/// `custom_color`, else the visible effects' colour weighted by amplifier + 1
/// (`getColorOptional`), else [`WATER_COLOR`]. The effects are
/// `getAllEffects` — the potion's own first, then the custom ones.
pub fn potion_contents_color(contents: &PotionContents) -> i32 {
    if let Some(custom) = contents.custom_color {
        return custom;
    }
    let effects = potion_contents_effects(contents);
    effects::color_optional(&effects).unwrap_or(WATER_COLOR)
}

/// `PotionContents.applyToLivingEntity` — the drink path
/// (`PotionContents`): `forEachEffect` scales every duration via
/// `withScaledDuration(durationScale)`; instant effects go through
/// `applyInstantenousEffect` with scale `1.0`.
pub fn drink_actions(
    contents: &PotionContents,
    duration_scale: f32,
    inverted_heal_and_harm: bool,
) -> Vec<PotionAction> {
    potion_contents_effects(contents)
        .iter()
        .map(|inst| {
            let scaled = inst.with_scaled_duration(duration_scale);
            let effect = scaled.effect_data();
            if effect.is_instantaneous() {
                PotionAction::Instant(effects::apply_instantenous_effect(
                    effect,
                    scaled.amplifier,
                    1.0,
                    inverted_heal_and_harm,
                    true,
                ))
            } else {
                PotionAction::Apply(scaled)
            }
        })
        .collect()
}

/// What one potion effect does on application.
#[derive(Clone, Debug)]
pub enum PotionAction {
    /// `addEffect(instance)` — non-instant.
    Apply(MobEffectInstance),
    /// Instant effect resolved via `applyInstantenousEffect`.
    Instant(InstantOutcome),
}

// ---------------------------------------------------------------------------
// Splash potions (`ThrownSplashPotion`, `AbstractThrownPotion`)
// ---------------------------------------------------------------------------

/// `AbstractThrownPotion.SPLASH_RANGE` (`AbstractThrownPotion`).
pub const SPLASH_RANGE: f64 = 4.0;
/// `SPLASH_RANGE_SQ`.
pub const SPLASH_RANGE_SQ: f64 = 16.0;

/// One splash-victim application — a per-entity description the caller
/// executes on each `LivingEntity` in `inflate(4,2,4)` of the hit box.
#[derive(Clone, Debug)]
pub struct SplashApplication {
    /// Per-target applications in source-effect order.
    pub actions: Vec<SplashAction>,
}

/// Single effect applied to one splash victim.
#[derive(Clone, Debug)]
pub enum SplashAction {
    /// `addEffect(instance)` — duration already distance-scaled.
    Apply(MobEffectInstance),
    /// `applyInstantenousEffect` outcome.
    Instant(InstantOutcome),
}

/// `ThrownSplashPotion.onHitAsPotion` (`ThrownSplashPotion`):
/// the effect area is the thrown potion's bbox moved onto the hit position,
/// inflated `(4, 2, 4)`; each living entity whose distance `< 16` gets
/// `scale = 1 - sqrt(dist)/4`. Instant effects scale their amount; timed
/// effects scale `duration * scale * duration_scale` rounded `+0.5`, dropped
/// when the result `endsWithin(20)` (duration ≤ 20).
///
/// `potion_aabb` is the impact bbox (projectile box moved to the hit
/// position), `entity_aabb` the target's box, `margin` the projectile's age
/// margin (`ProjectileUtil.computeMargin`: `clamp((tickCount-2)/20, 0, 0.3)`).
///
/// Returns `(scale, actions)` — `scale` is also the instant-effect
/// multiplier; `None` when the entity is out of range.
pub fn splash_effect(
    potion_aabb: &mc_data::math::Aabb,
    entity_aabb: &mc_data::math::Aabb,
    margin: f64,
    contents: &PotionContents,
    duration_scale: f32,
    inverted_heal_and_harm: bool,
) -> Option<(f64, SplashApplication)> {
    let expanded = inflate(entity_aabb, margin, margin, margin);
    let dist = distance_to_sqr(potion_aabb, &expanded);
    if dist >= SPLASH_RANGE_SQ {
        return None;
    }
    let scale = 1.0 - dist.sqrt() / SPLASH_RANGE;
    let mut actions = Vec::new();
    for inst in potion_contents_effects(contents) {
        let effect = inst.effect_data();
        if effect.is_instantaneous() {
            actions.push(SplashAction::Instant(effects::apply_instantenous_effect(
                effect,
                inst.amplifier,
                scale,
                inverted_heal_and_harm,
                // The thrown potion is the source (`applyInstantaneousEffect(level, this, ...)`, ThrownSplashPotion:
                // 46-47), never null, so instant damage is indirect magic whatever the owner.
                true,
            )));
        } else {
            let duration = if inst.is_infinite() || inst.duration == 0 {
                inst.duration
            } else {
                (scale * inst.duration as f64 * duration_scale as f64 + 0.5) as i32
            };
            // `new MobEffectInstance(effect, duration, amplifier, ambient, visible)` (ThrownSplashPotion): the
            // icon follows the visibility and the hidden chain is not copied.
            let new_inst = MobEffectInstance::with_details(
                effect,
                duration,
                inst.amplifier,
                inst.ambient,
                inst.visible,
                inst.visible,
            );
            if !new_inst.ends_within(20) {
                actions.push(SplashAction::Apply(new_inst));
            }
        }
    }
    Some((scale, SplashApplication { actions }))
}

/// `ProjectileUtil.computeMargin` (`ProjectileUtil`).
#[inline]
pub fn projectile_margin(tick_count: i32) -> f32 {
    ((tick_count - 2) as f32 / 20.0).clamp(0.0, 0.3)
}

fn inflate(aabb: &mc_data::math::Aabb, dx: f64, dy: f64, dz: f64) -> mc_data::math::Aabb {
    mc_data::math::Aabb::new(
        aabb.min_x - dx,
        aabb.min_y - dy,
        aabb.min_z - dz,
        aabb.max_x + dx,
        aabb.max_y + dy,
        aabb.max_z + dz,
    )
}

/// `AABB.distanceToSqr` — squared gap distance between boxes.
pub fn distance_to_sqr(a: &mc_data::math::Aabb, b: &mc_data::math::Aabb) -> f64 {
    let dx = (a.min_x - b.max_x).max(0.0) + (b.min_x - a.max_x).max(0.0);
    let dy = (a.min_y - b.max_y).max(0.0) + (b.min_y - a.max_y).max(0.0);
    let dz = (a.min_z - b.max_z).max(0.0) + (b.min_z - a.max_z).max(0.0);
    dx * dx + dy * dy + dz * dz
}

// ---------------------------------------------------------------------------
// Lingering potion → AreaEffectCloud (`ThrownLingeringPotion`, `AreaEffectCloud`)
// ---------------------------------------------------------------------------

/// `ThrownLingeringPotion.onHitAsPotion` parameters
/// (`ThrownLingeringPotion`): `radius 3.0`, `radiusOnUse -0.5`,
/// `duration 600`, `waitTime 10`, `radiusPerTick -radius/duration`.
#[derive(Clone, Copy, Debug)]
pub struct LingeringCloudParams {
    /// `radius`.
    pub radius: f32,
    /// `radiusOnUse` — applied after every application sweep.
    pub radius_on_use: f32,
    /// `duration`.
    pub duration: i32,
    /// `waitTime` — ticks before the cloud activates.
    pub wait_time: i32,
    /// `radiusPerTick` — constant shrink rate.
    pub radius_per_tick: f32,
}

/// Fresh lingering cloud from a thrown lingering potion (`ThrownLingeringPotion`).
pub fn lingering_cloud_params() -> LingeringCloudParams {
    LingeringCloudParams {
        radius: 3.0,
        radius_on_use: -0.5,
        duration: 600,
        wait_time: 10,
        radius_per_tick: -3.0 / 600.0,
    }
}

/// `AreaEffectCloud` constants (`AreaEffectCloud`).
pub mod cloud {
    /// `TIME_BETWEEN_APPLICATIONS` — victims re-evaluated every 5 ticks.
    pub const APPLICATION_INTERVAL: i32 = 5;
    /// `MINIMAL_RADIUS` — cloud dies below this.
    pub const MINIMAL_RADIUS: f32 = 0.5;
    /// `DEFAULT_REAPPLICATION_DELAY` — per-victim immunity ticks.
    pub const REAPPLICATION_DELAY: i32 = 20;
    /// `DEFAULT_WAIT_TIME` — fresh generic clouds wait 20 ticks (lingering
    /// potions override to 10).
    pub const WAIT_TIME: i32 = 20;
    /// `MAX_RADIUS`.
    pub const MAX_RADIUS: f32 = 32.0;
    /// Cloud hit-box dimensions (`radius*2` wide, `0.5` tall,
    /// `AreaEffectCloud`).
    pub const HEIGHT: f32 = 0.5;
}

/// `AreaEffectCloud.serverTick` decision for one tick
/// (`AreaEffectCloud`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CloudTick {
    /// Cloud dies (`discard`).
    Dead,
    /// Still waiting (`tickCount < waitTime`) — `DATA_WAITING = true`.
    Waiting,
    /// Active but not an application tick — just shrink.
    Alive,
    /// `tickCount % 5 == 0`: run the victim sweep — apply effects to each
    /// entity inside `radius` horizontally (caller runs `forEachEffect` with
    /// `potion_duration_scale` from the cloud's components).
    Apply,
}

/// Pure `serverTick` reduction for one tick (`AreaEffectCloud`). The `radiusPerTick` shrink runs only when
/// the rate is non-zero, and only that shrink can discard the cloud below `MINIMAL_RADIUS`. `radiusOnUse`
/// and `durationOnUse` are per new victim inside the sweep: see [`cloud_radius_on_use`] and [`cloud_duration_on_use`].
pub fn cloud_tick(tick_count: i32, wait_time: i32, duration: i32, radius: f32, radius_per_tick: f32) -> (CloudTick, f32) {
    if duration != -1 && tick_count - wait_time >= duration {
        return (CloudTick::Dead, radius);
    }
    if tick_count < wait_time {
        return (CloudTick::Waiting, radius);
    }
    let mut r = radius;
    if radius_per_tick != 0.0 {
        r += radius_per_tick;
        if r < cloud::MINIMAL_RADIUS {
            return (CloudTick::Dead, r);
        }
    }
    if tick_count % cloud::APPLICATION_INTERVAL != 0 {
        return (CloudTick::Alive, r);
    }
    (CloudTick::Apply, r)
}

/// `radius += radiusOnUse` after one new victim (`AreaEffectCloud`). `None` when the cloud discards itself.
pub fn cloud_radius_on_use(radius: f32, radius_on_use: f32) -> Option<f32> {
    if radius_on_use == 0.0 {
        return Some(radius);
    }
    let r = radius + radius_on_use;
    (r >= cloud::MINIMAL_RADIUS).then_some(r)
}

/// `duration += durationOnUse` after one new victim of a finite cloud (`AreaEffectCloud`). `None` when the
/// cloud ends.
pub fn cloud_duration_on_use(duration: i32, duration_on_use: i32) -> Option<i32> {
    if duration_on_use == 0 || duration == -1 {
        return Some(duration);
    }
    let d = duration + duration_on_use;
    (d > 0).then_some(d)
}

/// Per-victim application inside the cloud (`AreaEffectCloud`):
/// `forEachEffect` with the cloud's `potion_duration_scale` (0.25 for the
/// lingering item), instant effects at scale `0.5` fixed, victims immune for
/// `REAPPLICATION_DELAY` ticks.
pub fn cloud_apply(
    contents: &PotionContents,
    duration_scale: f32,
    inverted_heal_and_harm: bool,
    has_source: bool,
) -> Vec<PotionAction> {
    potion_contents_effects(contents)
        .iter()
        .map(|inst| {
            let scaled = inst.with_scaled_duration(duration_scale);
            let effect = scaled.effect_data();
            if effect.is_instantaneous() {
                PotionAction::Instant(effects::apply_instantenous_effect(
                    effect,
                    scaled.amplifier,
                    0.5,
                    inverted_heal_and_harm,
                    has_source,
                ))
            } else {
                PotionAction::Apply(scaled)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> ConsumableItem {
        let item = mc_data::item::Item::from_name(name).unwrap();
        parse_item_components(item)
    }

    #[test]
    fn consume_ticks_ground_truth() {
        // (int)(seconds*20): 1.6 → 32, honey 2.0 → 40, kelp 0.8 → 16.
        let c = Consumable {
            consume_seconds: 1.6,
            animation: UseAnimation::Eat,
            sound: String::new(),
            has_consume_particles: true,
            on_consume_effects: vec![],
        };
        assert_eq!(consume_ticks(&c), 32);
        let honey = item("minecraft:honey_bottle");
        assert_eq!(consume_ticks(&honey.consumable.unwrap()), 40);
        let kelp = item("minecraft:dried_kelp");
        assert_eq!(consume_ticks(&kelp.consumable.unwrap()), 16);
    }

    #[test]
    fn golden_apple_components() {
        // Data from `golden_apple.json`/`components_snbt`.
        let g = item("minecraft:golden_apple");
        let food = g.food.unwrap();
        assert_eq!(food.nutrition, 4);
        assert!((food.saturation - 9.6).abs() < 1e-5);
        assert!(food.can_always_eat);
        let cons = g.consumable.unwrap();
        assert_eq!(cons.on_consume_effects.len(), 1);
        match &cons.on_consume_effects[0] {
            ConsumeEffect::ApplyEffects { effects, probability } => {
                assert_eq!(*probability, 1.0);
                assert_eq!(effects.len(), 2);
                // regen II 100t, absorption I 2400t
                assert_eq!(effects[0].effect_data().name, "minecraft:regeneration");
                assert_eq!(effects[0].amplifier, 1);
                assert_eq!(effects[0].duration, 100);
                assert_eq!(effects[1].effect_data().name, "minecraft:absorption");
                assert_eq!(effects[1].amplifier, 0);
                assert_eq!(effects[1].duration, 2400);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn enchanted_golden_apple_components() {
        let g = item("minecraft:enchanted_golden_apple");
        let cons = g.consumable.unwrap();
        match &cons.on_consume_effects[0] {
            ConsumeEffect::ApplyEffects { effects, .. } => {
                assert_eq!(effects.len(), 4);
                let names: Vec<_> = effects
                    .iter()
                    .map(|e| (e.effect_data().name, e.duration, e.amplifier))
                    .collect();
                assert_eq!(
                    names,
                    vec![
                        ("minecraft:regeneration", 400, 1),
                        ("minecraft:resistance", 6000, 0),
                        ("minecraft:fire_resistance", 6000, 0),
                        ("minecraft:absorption", 2400, 3),
                    ]
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn milk_and_honey_effects() {
        let milk = item("minecraft:milk_bucket");
        assert_eq!(
            milk.consumable.as_ref().unwrap().on_consume_effects,
            vec![ConsumeEffect::ClearAllEffects]
        );
        assert_eq!(milk.use_remainder.as_deref(), Some("minecraft:bucket"));

        let honey = item("minecraft:honey_bottle");
        match &honey.consumable.as_ref().unwrap().on_consume_effects[0] {
            ConsumeEffect::RemoveEffects { effects } => {
                assert_eq!(effects, &vec!["minecraft:poison".to_string()]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(honey.food.unwrap().nutrition, 6);
        assert!((honey.food.unwrap().saturation - 1.2).abs() < 1e-5);
    }

    #[test]
    fn chorus_fruit() {
        let c = item("minecraft:chorus_fruit");
        match &c.consumable.as_ref().unwrap().on_consume_effects[0] {
            ConsumeEffect::TeleportRandomly { diameter, directional_particles } => {
                assert_eq!(*diameter, 16.0);
                assert!(*directional_particles, "the default is directional");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(c.use_cooldown_seconds, Some(1.0));
        assert_eq!(cooldown_ticks(1.0), 20);
    }

    #[test]
    fn instrument_table_matches_the_goat_horn_registry() {
        // The eight `generated/data/minecraft/instrument/*.json` entries, each
        // sound `minecraft:item.goat_horn.sound.N` with N following the registry
        // order (admire 4, call 5, dream 7, feel 3, ponder 0, seek 2, sing 1,
        // yearn 6), use_duration 7.0 and range 256.
        assert_eq!(INSTRUMENTS.len(), 8);
        // The verified registry order and sound mapping.
        let expected = [
            ("minecraft:admire_goat_horn", 4),
            ("minecraft:call_goat_horn", 5),
            ("minecraft:dream_goat_horn", 7),
            ("minecraft:feel_goat_horn", 3),
            ("minecraft:ponder_goat_horn", 0),
            ("minecraft:seek_goat_horn", 2),
            ("minecraft:sing_goat_horn", 1),
            ("minecraft:yearn_goat_horn", 6),
        ];
        for (i, (name, sound)) in expected.iter().enumerate() {
            let ins = &INSTRUMENTS[i];
            assert_eq!(ins.id, i as i32, "registry id order");
            assert_eq!(ins.name, *name, "registry name order");
            assert_eq!(
                ins.sound_event,
                format!("minecraft:item.goat_horn.sound.{sound}"),
                "{name} sound"
            );
            assert_eq!(ins.use_ticks(), 140);
            assert_eq!(ins.volume(), 16.0);
        }
        let pond = instrument_by_name("ponder_goat_horn").expect("ponder");
        assert_eq!(pond.sound_event, "minecraft:item.goat_horn.sound.0");
        assert_eq!(pond.use_ticks(), 140, "7.0 s -> 140 ticks");
        assert_eq!(pond.volume(), 16.0, "range 256 / 16");
        assert_eq!(instrument_by_id(7).map(|i| i.name), Some("minecraft:yearn_goat_horn"));
        assert_eq!(instrument_by_name("minecraft:item.goat_horn.sound.0"), None);
    }

    #[test]
    fn remove_effects_expands_holder_sets() {
        // `HolderSet<MobEffect>` shapes: a plain name, a list, a `#tag` entry and
        // the compound `{tag:…}` / `{entries:[…]}` forms
        // (`RemoveStatusEffectsConsumeEffect.CODEC`). 26.2 ships no
        // `minecraft:mob_effect` tags, so a tag expands to nothing — vanilla's
        // empty holder set removes nothing.
        let one = mc_nbt::snbt::parse(r#"{type:"minecraft:remove_effects",effects:"minecraft:poison"}"#).unwrap();
        match parse_consume_effect(&one).unwrap() {
            ConsumeEffect::RemoveEffects { effects } => assert_eq!(effects, vec!["minecraft:poison".to_string()]),
            other => panic!("unexpected {other:?}"),
        }
        let list = mc_nbt::snbt::parse(
            r#"{type:"minecraft:remove_effects",effects:["minecraft:poison","minecraft:hunger"]}"#,
        )
        .unwrap();
        match parse_consume_effect(&list).unwrap() {
            ConsumeEffect::RemoveEffects { effects } => {
                assert_eq!(effects, vec!["minecraft:poison".to_string(), "minecraft:hunger".to_string()])
            }
            other => panic!("unexpected {other:?}"),
        }
        // A tag reference is expanded, never kept as a literal "#…" name.
        let tag = mc_nbt::snbt::parse(r##"{type:"minecraft:remove_effects",effects:"#minecraft:test_tag"}"##).unwrap();
        match parse_consume_effect(&tag).unwrap() {
            ConsumeEffect::RemoveEffects { effects } => {
                assert!(effects.is_empty(), "an unknown tag expands to nothing, got {effects:?}")
            }
            other => panic!("unexpected {other:?}"),
        }
        // The compound holder forms parse to the same effect instead of being
        // silently dropped.
        for snbt in [
            r##"{type:"minecraft:remove_effects",effects:{tag:"#minecraft:test_tag"}}"##,
            r#"{type:"minecraft:remove_effects",effects:{entries:["minecraft:poison"]}}"#,
        ] {
            let t = mc_nbt::snbt::parse(snbt).unwrap();
            match parse_consume_effect(&t).unwrap() {
                ConsumeEffect::RemoveEffects { effects } => {
                    if snbt.contains("entries") {
                        assert_eq!(effects, vec!["minecraft:poison".to_string()]);
                    } else {
                        assert!(effects.is_empty(), "tag form expands to nothing");
                    }
                }
                other => panic!("unexpected {other:?} for {snbt}"),
            }
        }
    }

    #[test]
    fn a_food_without_a_consumable_component_has_no_consume_path() {
        // `Item.finishUsingItem` (`Item`) returns the stack untouched
        // when the item has no `consumable`, so the FoodProperties/PotionContents/
        // SuspiciousStewEffects listeners never run. Four 26.2 items ship `food`
        // without `consumable`: the fish buckets. The executor must key on the
        // consumable, not on `food`.
        for name in [
            "minecraft:pufferfish_bucket",
            "minecraft:salmon_bucket",
            "minecraft:cod_bucket",
            "minecraft:tropical_fish_bucket",
        ] {
            let item = item(name);
            assert!(item.food.is_some(), "{name} ships a food component");
            assert!(
                item.consumable.is_none(),
                "{name} has no consumable component, so it is not edible"
            );
        }
        // Every real food carries one, so the gate never hides a working item.
        for name in ["minecraft:golden_apple", "minecraft:honey_bottle", "minecraft:cooked_beef"] {
            let item = item(name);
            assert!(item.food.is_some());
            assert!(item.consumable.is_some(), "{name} is edible");
        }
    }

    #[test]
    fn potion_table() {
        let healing = potion_by_name("minecraft:strong_healing").unwrap();
        assert_eq!(healing.effects, &[("minecraft:instant_health", 1, 1)]);
        assert!(healing.has_instant_effects);
        let turtle = potion_by_name("turtle_master").unwrap();
        assert_eq!(
            turtle.effects,
            &[
                ("minecraft:slowness", 400, 3),
                ("minecraft:resistance", 400, 2)
            ]
        );
        assert!(!turtle.has_instant_effects);
        assert!(potion_by_name("minecraft:water").unwrap().effects.is_empty());
        assert!(potion_by_name("minecraft:nope").is_none());
    }

    #[test]
    fn drink_scaling() {
        // drink path: scale 1.0 → unchanged durations; instant resolved.
        let contents = PotionContents {
            potion: Some("minecraft:strong_healing".into()),
            ..Default::default()
        };
        let actions = drink_actions(&contents, 1.0, false);
        assert_eq!(
            actions.len(),
            1,
        );
        match &actions[0] {
            PotionAction::Instant(InstantOutcome::Heal(8)) => {}
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn splash_distance_scaling() {
        // splash_potion of healing at dead center: scale 1 → Heal(4);
        // at distance 4 → nothing; mid-range scales damage/duration.
        let contents = PotionContents {
            potion: Some("minecraft:harming".into()),
            ..Default::default()
        };
        let potion_box = mc_data::math::Aabb::new(0.0, 0.0, 0.0, 0.25, 0.25, 0.25);
        // entity centered at (2,0,0): box x∈[1.7,2.3], gap dist (1.7-0.25)=1.45
        // → sqrt(2.1025)=1.45 → scale = 1 - 1.45/4 = 0.6375 →
        // damage (0.6375*6+0.5)=4.325 → (int) 4.
        let e = mc_data::math::Aabb::new(1.7, 0.0, -0.3, 2.3, 1.8, 0.3);
        let (scale, app) = splash_effect(&potion_box, &e, 0.0, &contents, 1.0, false).unwrap();
        assert!((scale - 0.6375).abs() < 1e-6);
        match &app.actions[0] {
            SplashAction::Instant(InstantOutcome::DamageIndirect(n)) => {
                assert_eq!(*n, 4);
            }
            other => panic!("unexpected {other:?}"),
        }
        // out of range → None
        let far = mc_data::math::Aabb::new(6.0, 0.0, 0.0, 6.6, 1.8, 0.6);
        assert!(splash_effect(&potion_box, &far, 0.0, &contents, 1.0, false).is_none());
        // timed effect scaled; too-short dropped (<20 endsWithin)
        let contents = PotionContents {
            potion: Some("minecraft:slowness".into()), // 1800 ticks
            ..Default::default()
        };
        let e = mc_data::math::Aabb::new(0.0, 0.0, 0.0, 0.6, 1.8, 0.6);
        let (_, app) = splash_effect(&potion_box, &e, 0.0, &contents, 1.0, false).unwrap();
        match &app.actions[0] {
            SplashAction::Apply(i) => {
                // dist 0 → scale 1 → duration 1800
                assert_eq!(i.duration, 1800);
                assert_eq!(i.effect_data().name, "minecraft:slowness");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn lingering_cloud_param_values() {
        let p = lingering_cloud_params();
        assert_eq!(p.radius, 3.0);
        assert_eq!(p.radius_on_use, -0.5);
        assert_eq!(p.duration, 600);
        assert_eq!(p.wait_time, 10);
        assert_eq!(p.radius_per_tick, -0.005);
    }

    #[test]
    fn cloud_tick_flow() {
        // ticks 0..9 waiting; tick 10 activates; every 5th tick applies.
        for t in 0..10 {
            let (k, _) = cloud_tick(t, 10, 600, 3.0, -0.005);
            assert_eq!(k, CloudTick::Waiting, "t={t}");
        }
        let (k, r) = cloud_tick(10, 10, 600, 3.0, -0.005);
        assert_eq!(k, CloudTick::Apply);
        assert!((r - 2.995).abs() < 1e-4);
        let (k, _) = cloud_tick(11, 10, 600, 3.0, -0.005);
        assert_eq!(k, CloudTick::Alive);
        // duration bound: tick >= wait + duration → dead
        let (k, _) = cloud_tick(610, 10, 600, 3.0, -0.005);
        assert_eq!(k, CloudTick::Dead);
    }

    #[test]
    fn cloud_without_radius_shrink_is_never_discarded_by_size() {
        // `radiusPerTick == 0`: the `< 0.5` discard is skipped (`AreaEffectCloud`).
        let (k, r) = cloud_tick(10, 10, -1, 0.3, 0.0);
        assert_eq!(k, CloudTick::Apply);
        assert_eq!(r, 0.3);
        // A non-zero rate that drops below the minimal radius still discards.
        let (k, _) = cloud_tick(10, 10, -1, 0.6, -0.2);
        assert_eq!(k, CloudTick::Dead);
    }

    #[test]
    fn cloud_on_use_is_per_victim() {
        // `radiusOnUse` and `durationOnUse` are applied once per new victim (`AreaEffectCloud`).
        assert_eq!(cloud_radius_on_use(3.0, -0.5), Some(2.5));
        assert_eq!(cloud_radius_on_use(0.9, -0.5), None);
        assert_eq!(cloud_radius_on_use(0.3, 0.0), Some(0.3));
        assert_eq!(cloud_duration_on_use(100, -30), Some(70));
        assert_eq!(cloud_duration_on_use(20, -30), None);
        assert_eq!(cloud_duration_on_use(-1, -30), Some(-1));
    }

    /// Records every `ConsumeTarget` call in order, with a scripted roll.
    struct Recorder {
        rolls: Vec<f32>,
        calls: Vec<String>,
    }

    impl ConsumeTarget for Recorder {
        fn next_float(&mut self) -> f32 {
            self.rolls.remove(0)
        }
        fn add_effect(&mut self, effect: MobEffectInstance) -> bool {
            self.calls.push(format!("add:{}", effect.effect));
            true
        }
        fn remove_effect(&mut self, effect_id: u16) -> bool {
            self.calls.push(format!("remove:{effect_id}"));
            true
        }
        fn remove_all_effects(&mut self) -> bool {
            self.calls.push("clear".into());
            true
        }
        fn teleport_randomly(&mut self, diameter: f32, directional_particles: bool) -> bool {
            self.calls.push(format!("teleport:{diameter}:{directional_particles}"));
            true
        }
        fn play_sound(&mut self, sound: &str) -> bool {
            self.calls.push(format!("sound:{sound}"));
            true
        }
    }

    fn speed() -> MobEffectInstance {
        MobEffectInstance::new(MobEffect::from_name("minecraft:speed").unwrap(), 100)
    }

    #[test]
    fn apply_effects_rolls_once_per_entry_in_list_order() {
        // `if (user.getRandom().nextFloat() >= probability) return false;`:
        // the p=0 entry fails its roll (0.5 >= 0), the p=1 entry passes (0.5 < 1).
        let effects = vec![
            ConsumeEffect::ApplyEffects { effects: vec![speed()], probability: 0.0 },
            ConsumeEffect::ApplyEffects { effects: vec![speed()], probability: 1.0 },
        ];
        let mut r = Recorder { rolls: vec![0.5, 0.5], calls: vec![] };
        assert!(apply_consume_effects(&effects, &mut r));
        assert_eq!(r.calls, vec!["add:0".to_string()], "only the p=1 entry applies");
        assert!(r.rolls.is_empty(), "exactly one roll per entry");
    }

    #[test]
    fn effects_run_in_declared_order_not_grouped_by_kind() {
        // A list that clears then applies must not reorder into apply-then-clear.
        let effects = vec![
            ConsumeEffect::ClearAllEffects,
            ConsumeEffect::ApplyEffects { effects: vec![speed()], probability: 1.0 },
            ConsumeEffect::RemoveEffects { effects: vec!["minecraft:poison".into()] },
            ConsumeEffect::TeleportRandomly { diameter: 16.0, directional_particles: true },
            ConsumeEffect::PlaySound { sound: "minecraft:item.ominous_bottle.dispose".into() },
        ];
        let mut r = Recorder { rolls: vec![0.0], calls: vec![] };
        apply_consume_effects(&effects, &mut r);
        assert_eq!(
            r.calls,
            vec![
                "clear".to_string(),
                "add:0".to_string(),
                "remove:18".to_string(),
                "teleport:16:true".to_string(),
                "sound:minecraft:item.ominous_bottle.dispose".to_string(),
            ]
        );
    }

    #[test]
    fn milk_honey_and_chorus_parse_to_their_single_effect() {
        let milk = parse_item_components(mc_data::item::Item::from_name("minecraft:milk_bucket").unwrap());
        let mut r = Recorder { rolls: vec![], calls: vec![] };
        apply_consume_effects(&milk.consumable.unwrap().on_consume_effects, &mut r);
        assert_eq!(r.calls, vec!["clear".to_string()]);

        let honey = parse_item_components(mc_data::item::Item::from_name("minecraft:honey_bottle").unwrap());
        let mut r = Recorder { rolls: vec![], calls: vec![] };
        apply_consume_effects(&honey.consumable.unwrap().on_consume_effects, &mut r);
        assert_eq!(r.calls, vec!["remove:18".to_string()], "honey removes poison (id 18)");

        let chorus = parse_item_components(mc_data::item::Item::from_name("minecraft:chorus_fruit").unwrap());
        let mut r = Recorder { rolls: vec![], calls: vec![] };
        apply_consume_effects(&chorus.consumable.unwrap().on_consume_effects, &mut r);
        assert_eq!(r.calls, vec!["teleport:16:true".to_string()], "chorus blinks with diameter 16");
    }

    #[test]
    fn item_components_cache_matches_fresh_parse_for_every_item() {
        // The cache must be a pure memoization: `item_components` returns the
        // same value `parse_item_components` computes, for every item in the
        // pinned data — including the villager foods the per-tick
        // `countFoodPointsInInventory` read resolves through it
        // (`Villager`).
        for id in 0..mc_data::item::Item::count() {
            let item = mc_data::item::Item(id as u16);
            assert_eq!(
                item_components(item),
                &parse_item_components(item),
                "{}: cache diverges from a fresh parse",
                item.name()
            );
        }
        // The villager foods carry the nutrition `Villager`
        // reads: bread 4, potato/carrot/beetroot 1 in the 26.3 item data.
        let pts = |name: &str| {
            item_components(mc_data::item::Item::from_name(name).unwrap())
                .villager_food
        };
        assert_eq!(pts("minecraft:bread"), Some(4));
        assert_eq!(pts("minecraft:carrot"), Some(1));
        assert_eq!(pts("minecraft:potato"), Some(1));
        assert_eq!(pts("minecraft:beetroot"), Some(1));
        assert_eq!(pts("minecraft:wheat_seeds"), None, "seeds are picked up but carry no nutrition");
        assert_eq!(pts("minecraft:stone"), None);
    }

    #[test]
    fn potion_contents_color_prefers_custom_then_visible_effects_then_water() {
        // `PotionContents.getColor` (`PotionContents`) over
        // `getColorOptional`.
        assert_eq!(potion_contents_color(&PotionContents::default()), WATER_COLOR);
        let water = PotionContents { potion: Some("minecraft:water".to_string()), ..Default::default() };
        assert_eq!(potion_contents_color(&water), WATER_COLOR, "water carries no effects");
        let swiftness = PotionContents { potion: Some("minecraft:swiftness".to_string()), ..Default::default() };
        assert_eq!(
            potion_contents_color(&swiftness),
            (0xFF00_0000u32 | 3402751) as i32,
            "a lone visible speed effect keeps its colour (`MobEffects`)"
        );
        let custom = PotionContents {
            potion: Some("minecraft:swiftness".to_string()),
            custom_color: Some(0x123456),
            ..Default::default()
        };
        assert_eq!(potion_contents_color(&custom), 0x123456, "custom_color wins over the effects");
        let hidden = PotionContents {
            custom_effects: vec![MobEffectInstance::with_details(
                MobEffect::from_name("minecraft:poison").unwrap(),
                200,
                0,
                false,
                false,
                false,
            )],
            ..Default::default()
        };
        assert_eq!(potion_contents_color(&hidden), WATER_COLOR, "a hidden effect is skipped");
    }
}

// ---------------------------------------------------------------------------
// Potion geometry shared by the server's glue and the splash harness
// ---------------------------------------------------------------------------

/// The impact box of a thrown splash or lingering potion: its projectile box (`Entity.makeBoundingBox`: 0.25 square
/// with its bottom at the position, `EntityType.SPLASH_POTION` sized 0.25) moved onto the hit location, which is its
/// position at `onHit` (`ThrowableProjectile`, `AbstractThrownPotion`). `at` is the feet-level
/// hit location, the same convention as the entity positions it is tested against.
pub fn splash_impact_box(at: mc_data::math::Vec3) -> mc_data::math::Aabb {
    mc_data::math::Aabb::new(at.x - 0.125, at.y, at.z - 0.125, at.x + 0.125, at.y + 0.25, at.z + 0.125)
}

/// The store position of an `AreaEffectCloud` standing with its feet at `feet`: the cloud is 0.5 tall
/// (`AreaEffectCloud.HEIGHT`) and the store keeps the centre (`store.rs`, `feet_to_center`).
pub fn cloud_spawn_centre(feet: mc_data::math::Vec3) -> mc_data::math::Vec3 {
    mc_data::math::Vec3::new(feet.x, feet.y + f64::from(cloud::HEIGHT) / 2.0, feet.z)
}

#[cfg(test)]
mod potion_geometry_tests {
    use super::*;

    #[test]
    fn splash_impact_box_rises_from_the_hit_location() {
        // `VanillaSplashOracle` on a splash at feet y = 64.5: the vanilla box is `[64.5, 64.75]`, not centred.
        let b = splash_impact_box(mc_data::math::Vec3::new(1.0, 64.5, 2.0));
        assert_eq!((b.min_y, b.max_y), (64.5, 64.75));
        assert_eq!((b.min_x, b.max_x), (0.875, 1.125));
        assert_eq!((b.min_z, b.max_z), (1.875, 2.125));
    }

    #[test]
    fn cloud_spawn_centre_is_half_its_height_above_the_feet() {
        // `AreaEffectCloud.getDimensions` is `scalable(radius*2, 0.5)`: the cloud's box is `[feet, feet + 0.5]`.
        let c = cloud_spawn_centre(mc_data::math::Vec3::new(1.0, 64.0, 2.0));
        assert_eq!((c.x, c.y, c.z), (1.0, 64.25, 2.0));
    }
}
