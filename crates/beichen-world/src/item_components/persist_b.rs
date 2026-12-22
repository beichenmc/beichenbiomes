//! Persistent NBT codec for item component group B: behaviour, containers and
//! the remaining structured components (`attribute_modifiers`, `food`,
//! `consumable`, `tool`, `equippable`, `blocks_attacks`, `potion_contents`,
//! the item-holding containers, `entity_data`, `lodestone_tracker`, ...).
//!
//! Vanilla saves every component with its persistent `CODEC` (`b.persistent(...)`
//! in `DataComponents`). Encoding follows those codecs: vanilla field
//! names, `optionalFieldOf(name, default)` fields omitted while they equal the
//! default, registry entries written as their resource-location string, and
//! holder sets written as `"#tag"`, a bare entry (single-entry set) or a list
//! (`HolderSetCodec`, `ExtraCodecs.compactListCodec`). Each function cites the
//! vanilla class it mirrors.
//!
//! Components the port keeps as `Opaque` (no typed variant, so the codec cannot
//! read them) are not handled: `to_nbt` and `from_nbt` return `None` for them.
//! Persistent-only values with no typed wire form (`lock`, `debug_stick_state`)
//! are kept as their NBT form, like `can_place_on` and `can_break`.
//!
//! The protocol decoder keys the `SwingAnimation` variant under `swing_animation`,
//! but vanilla's components are `attack_animation` and `interact_animation` (both
//! `SwingAnimation`); all three names map here.

use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{
    AttributeDisplay, AttributeModifierEntry, BeeOccupant, BlocksAttacks, Consumable, ConsumeEffect,
    DamageReduction, DataComponent, Equippable, EquipmentSlot, EquipmentSlotGroup, GlobalPos, Holder,
    HolderSet, ItemDamageFunction, ItemStackTemplate, JukeboxSong, KineticWeaponComponent,
    KineticWeaponCondition, LodestoneTracker, MapDecorationEntry, MobEffectInstance, PotionContents, Resolvable,
    SignTextContent, SoundEvent, Tool, ToolRule, TrimMaterialValue,
};
use mc_protocol::text::Text;
use mc_protocol::Identifier;

use super::{bool_of, dye_id, dye_name, full_name, int_of, list_of, list_tag, template_from_nbt, template_to_nbt};

/// `Consumable.DEFAULT_CONSUME_SECONDS` (`Consumable`).
const CONSUMABLE_DEFAULT_SECONDS: f32 = 1.6;
/// `ItemUseAnimation.EAT` (id 1, `ItemUseAnimation`).
const ITEM_USE_EAT: i32 = 1;
/// `SwingAnimation.DEFAULT` (`SwingAnimation`): `WHACK`, 6 ticks.
const SWING_DEFAULT_TYPE: i32 = 1;
const SWING_DEFAULT_DURATION: i32 = 6;
/// `SuspiciousStewEffects.Entry` duration default (`SuspiciousStewEffects`).
const STEW_DEFAULT_DURATION: i32 = 160;
/// `TeleportRandomlyConsumeEffect.DEFAULT_DIAMETER` (`TeleportRandomlyConsumeEffect`).
const TELEPORT_DEFAULT_DIAMETER: f32 = 16.0;
/// `SoundEvents.GENERIC_EAT` (`sounds/SoundEvents`).
const SOUND_GENERIC_EAT: &str = "minecraft:entity.generic.eat";
/// `SoundEvents.ARMOR_EQUIP_GENERIC` (`sounds/SoundEvents`).
const SOUND_ARMOR_EQUIP_GENERIC: &str = "minecraft:item.armor.equip_generic";
/// `SoundEvents.SHEARS_SNIP` (`sounds/SoundEvents`).
const SOUND_SHEARS_SNIP: &str = "minecraft:item.shears.snip";

/// Group-B components this module encodes; `None` for any other name or a
/// value of the wrong kind.
pub(super) fn to_nbt(name: &str, comp: &DataComponent) -> Option<Tag> {
    Some(match (name, comp) {
        ("attribute_modifiers", DataComponent::AttributeModifiers(entries)) => {
            attribute_modifiers_to_nbt(entries)?
        }
        ("food", DataComponent::Food { nutrition, saturation, can_always_eat }) => {
            let mut c = Compound::new();
            c.put_int("nutrition", *nutrition);
            c.put_float("saturation", *saturation);
            if *can_always_eat {
                c.put_bool("can_always_eat", true);
            }
            Tag::Compound(c)
        }
        ("consumable", DataComponent::Consumable(consumable)) => consumable_to_nbt(consumable)?,
        ("use_cooldown", DataComponent::UseCooldown { seconds, cooldown_group }) => {
            let mut c = Compound::new();
            c.put_float("seconds", *seconds);
            if let Some(group) = cooldown_group {
                c.put_str("cooldown_group", group.to_string());
            }
            Tag::Compound(c)
        }
        ("use_remainder", DataComponent::UseRemainder(template)) => {
            Tag::Compound(template_to_nbt(template))
        }
        ("tool", DataComponent::Tool(tool)) => tool_to_nbt(tool)?,
        ("weapon", DataComponent::Weapon { item_damage_per_attack, disable_blocking_for_seconds }) => {
            let mut c = Compound::new();
            if *item_damage_per_attack != 1 {
                c.put_int("item_damage_per_attack", *item_damage_per_attack);
            }
            if *disable_blocking_for_seconds != 0.0 {
                c.put_float("disable_blocking_for_seconds", *disable_blocking_for_seconds);
            }
            Tag::Compound(c)
        }
        ("equippable", DataComponent::Equippable(equippable)) => equippable_to_nbt(equippable)?,
        ("blocks_attacks", DataComponent::BlocksAttacks(attacks)) => blocks_attacks_to_nbt(attacks)?,
        ("death_protection", DataComponent::DeathProtection(effects)) => {
            let mut c = Compound::new();
            if !effects.is_empty() {
                c.insert("death_effects", consume_effects_to_nbt(effects)?);
            }
            Tag::Compound(c)
        }
        (
            "swing_animation" | "attack_animation" | "interact_animation",
            DataComponent::SwingAnimation { animation, duration },
        ) => {
            let mut c = Compound::new();
            if *animation != SWING_DEFAULT_TYPE {
                c.put_str("type", swing_type_name(*animation)?);
            }
            if *duration != SWING_DEFAULT_DURATION {
                c.put_int("duration", *duration);
            }
            Tag::Compound(c)
        }
        ("potion_contents", DataComponent::PotionContents(contents)) => {
            potion_contents_to_nbt(contents)?
        }
        ("suspicious_stew_effects", DataComponent::SuspiciousStewEffects(effects)) => {
            stew_effects_to_nbt(effects)?
        }
        ("charged_projectiles" | "bundle_contents", DataComponent::ItemStackTemplates(items)) => {
            templates_to_nbt(items)
        }
        ("container", DataComponent::ContainerContents(slots)) => container_to_nbt(slots)?,
        ("container_loot", DataComponent::ContainerLoot { loot_table, seed }) => {
            let mut c = Compound::new();
            c.put_str("loot_table", loot_table.to_string());
            if *seed != 0 {
                c.put_long("seed", *seed);
            }
            Tag::Compound(c)
        }
        ("entity_data", DataComponent::EntityData { entity_type, tag }) => {
            entity_data_to_nbt(*entity_type, tag)?
        }
        // `CustomData.CODEC` is a compound; the value is kept verbatim.
        ("bucket_entity_data", DataComponent::Nbt(tag)) => match tag {
            Tag::Compound(_) => tag.clone(),
            _ => return None,
        },
        // `AdventureModePredicate.CODEC` (`AdventureModePredicate`): kept in its NBT form.
        ("can_place_on" | "can_break", DataComponent::AdventureModePredicate(tag)) => tag.clone(),
        ("lodestone_tracker", DataComponent::LodestoneTracker(tracker)) => lodestone_to_nbt(tracker)?,
        ("map_decorations", DataComponent::MapDecorations(entries)) => map_decorations_to_nbt(entries)?,
        ("recipes", DataComponent::Recipes(ids)) => {
            list_tag(ids.iter().map(|id| Tag::String(id.clone())).collect())
        }
        ("sulfur_cube_content", DataComponent::SulfurCubeContent(template)) => {
            Tag::Compound(template_to_nbt(template))
        }
        // `UseEffects.CODEC` (`UseEffects`): defaults `can_sprint` false, `interact_vibrations` true
        // and `speed_multiplier` 0.2 are omitted.
        ("use_effects", DataComponent::UseEffects { can_sprint, interact_vibrations, speed_multiplier }) => {
            let mut c = Compound::new();
            if *can_sprint {
                c.put_bool("can_sprint", true);
            }
            if !*interact_vibrations {
                c.put_bool("interact_vibrations", false);
            }
            if *speed_multiplier != USE_EFFECTS_DEFAULT_SPEED {
                c.put_float("speed_multiplier", *speed_multiplier);
            }
            Tag::Compound(c)
        }
        // `AttackRange.CODEC` (`AttackRange`): defaults 0, 3, 0, 5, 0.3, 1.0 are omitted.
        (
            "attack_range",
            DataComponent::AttackRange {
                min_reach,
                max_reach,
                min_creative_reach,
                max_creative_reach,
                hitbox_margin,
                mob_factor,
            },
        ) => {
            let mut c = Compound::new();
            if *min_reach != 0.0 {
                c.put_float("min_reach", *min_reach);
            }
            if *max_reach != 3.0 {
                c.put_float("max_reach", *max_reach);
            }
            if *min_creative_reach != 0.0 {
                c.put_float("min_creative_reach", *min_creative_reach);
            }
            if *max_creative_reach != 5.0 {
                c.put_float("max_creative_reach", *max_creative_reach);
            }
            if *hitbox_margin != 0.3 {
                c.put_float("hitbox_margin", *hitbox_margin);
            }
            if *mob_factor != 1.0 {
                c.put_float("mob_factor", *mob_factor);
            }
            Tag::Compound(c)
        }
        // `Enchantable.CODEC` / `VillagerFood.CODEC` (`Enchantable`, `VillagerFood`).
        ("enchantable", DataComponent::Enchantable(value)) => {
            let mut c = Compound::new();
            c.put_int("value", *value);
            Tag::Compound(c)
        }
        ("villager_food", DataComponent::VillagerFood(nutrition)) => {
            let mut c = Compound::new();
            c.put_int("nutrition", *nutrition);
            Tag::Compound(c)
        }
        // `DamageResistant.CODEC` / `Repairable.CODEC` (`DamageResistant`, `Repairable`):
        // `RegistryCodecs.holderSet` under `types` / `items`.
        ("damage_resistant", DataComponent::DamageResistant(set)) => {
            let mut c = Compound::new();
            c.insert("types", holder_set_to_nbt(set, "minecraft:damage_type")?);
            Tag::Compound(c)
        }
        ("repairable", DataComponent::Repairable(set)) => {
            let mut c = Compound::new();
            c.insert("items", holder_set_to_nbt(set, "minecraft:item")?);
            Tag::Compound(c)
        }
        // `RegistryCodecs.holderSet(BANNER_PATTERN)` (`DataComponents`): the set itself.
        ("provides_banner_patterns", DataComponent::ProvidesBannerPatterns(set)) => {
            holder_set_to_nbt(set, "minecraft:banner_pattern")?
        }
        // `MobVisibility.CODEC` (`MobVisibility`).
        ("mob_visibility", DataComponent::MobVisibility { targeting_entity_types, visibility }) => {
            let mut c = Compound::new();
            c.insert("targeting_entity_types", holder_set_to_nbt(targeting_entity_types, "minecraft:entity_type")?);
            c.put_float("visibility", *visibility);
            Tag::Compound(c)
        }
        // `PiercingWeapon.CODEC` (`PiercingWeapon`): `deals_knockback` (true) and `dismounts` (false)
        // are omitted at their defaults; the optional sounds are omitted when absent.
        (
            "piercing_weapon",
            DataComponent::PiercingWeapon { deals_knockback, dismounts, sound, hit_sound },
        ) => {
            let mut c = Compound::new();
            if !*deals_knockback {
                c.put_bool("deals_knockback", false);
            }
            if *dismounts {
                c.put_bool("dismounts", true);
            }
            if let Some(sound) = sound {
                c.insert("sound", sound_to_nbt(sound)?);
            }
            if let Some(hit_sound) = hit_sound {
                c.insert("hit_sound", sound_to_nbt(hit_sound)?);
            }
            Tag::Compound(c)
        }
        // `SoundEvent.CODEC` (`DataComponents`).
        ("break_sound", DataComponent::BreakSound(sound)) => sound_to_nbt(sound)?,
        // `KineticWeapon.CODEC` (`KineticWeapon`): `NON_NEGATIVE_INT` fields default
        // `contact_cooldown_ticks` to 10 and `delay_ticks` to 0, the three conditions are optional,
        // `forward_movement` defaults to 0, `damage_multiplier` to 1, and both sounds are optional.
        ("kinetic_weapon", DataComponent::KineticWeapon(weapon)) => Tag::Compound(kinetic_weapon_to_nbt(weapon)?),
        // `JukeboxSong.CODEC` = `RegistryCodecs.holder(JUKEBOX_SONG)` (`JukeboxSong`): key or inline record.
        ("jukebox_playable", DataComponent::JukeboxPlayable(holder)) => match holder {
            Holder::Reference(id) => Tag::String(registry_name("minecraft:jukebox_song", *id - 1)?.to_string()),
            Holder::Direct(song) => jukebox_song_to_nbt(song)?,
        },
        // `BlockItemStateProperties.CODEC` = `Codec.unboundedMap(STRING, STRING)` (`BlockItemStateProperties`).
        ("block_state", DataComponent::BlockItemState(pairs)) => {
            let mut c = Compound::new();
            for (key, value) in pairs {
                c.put_str(key.clone(), value.clone());
            }
            Tag::Compound(c)
        }
        // `TypedEntityData.codec(BLOCK_ENTITY_TYPE.byNameCodec())` (`DataComponents`).
        ("block_entity_data", DataComponent::BlockEntityData { block_entity_type, tag }) => {
            Tag::Compound(typed_data_to_nbt("minecraft:block_entity_type", *block_entity_type, tag)?)
        }
        // `Bees.CODEC` = `Occupant.LIST_CODEC` (`Bees`, `BeehiveBlockEntity`).
        ("bees", DataComponent::Bees(bees)) => {
            let mut list = Vec::with_capacity(bees.len());
            for bee in bees {
                let mut c = Compound::new();
                c.insert(
                    "entity_data",
                    Tag::Compound(typed_data_to_nbt("minecraft:entity_type", bee.entity_type, &bee.entity_tag)?),
                );
                c.put_int("ticks_in_hive", bee.ticks_in_hive);
                c.put_int("min_ticks_in_hive", bee.min_ticks_in_hive);
                list.push(Tag::Compound(c));
            }
            list_tag(list)
        }
        // `SignText.CODEC` (`SignText`): `filtered_messages` is omitted while it equals the messages
        // (`SignText`); `color` and `has_glowing_text` are always written.
        ("sign_text_front" | "sign_text_back", DataComponent::SignText(text)) => {
            let mut c = Compound::new();
            c.insert("messages", list_tag(text.messages.iter().map(Text::to_nbt).collect()));
            if text.filtered_messages != text.messages {
                c.insert("filtered_messages", list_tag(text.filtered_messages.iter().map(Text::to_nbt).collect()));
            }
            c.put_str("color", dye_name(text.color)?);
            c.put_bool("has_glowing_text", text.has_glowing_text);
            Tag::Compound(c)
        }
        // `Compostable.CODEC` / `CookingFuel.CODEC` / `BrewingFuel.CODEC` (`Compostable`,
        // `CookingFuel`, `BrewingFuel`).
        ("compostable", DataComponent::Compostable(layers)) => {
            let mut c = Compound::new();
            c.insert("layers", resolvable_to_nbt(layers, |x| Tag::Int(*x)));
            Tag::Compound(c)
        }
        ("cooking_fuel", DataComponent::CookingFuel { burn_time, speed_multiplier }) => {
            let mut c = Compound::new();
            c.insert("burn_time", resolvable_to_nbt(burn_time, |x| Tag::Int(*x)));
            c.insert("speed_multiplier", resolvable_to_nbt(speed_multiplier, |x| Tag::Float(*x)));
            Tag::Compound(c)
        }
        ("brewing_fuel", DataComponent::BrewingFuel { uses, speed_multiplier }) => {
            let mut c = Compound::new();
            c.insert("uses", resolvable_to_nbt(uses, |x| Tag::Int(*x)));
            c.insert("speed_multiplier", resolvable_to_nbt(speed_multiplier, |x| Tag::Float(*x)));
            Tag::Compound(c)
        }
        // `TrimMaterial.CODEC` = `RegistryCodecs.holder(TRIM_MATERIAL, DIRECT_CODEC)` (`TrimMaterial`): the
        // entry key, or the `{palette_id, description}` record for a direct value.
        ("provides_trim_material", DataComponent::ProvidesTrimMaterial(holder)) => match holder {
            Holder::Reference(id) => Tag::String(registry_name("minecraft:trim_material", *id - 1)?.to_string()),
            Holder::Direct(material) => trim_material_to_nbt(material)?,
        },
        // `PaintingVariant.CODEC` = `RegistryCodecs.holder(PAINTING_VARIANT)` (`PaintingVariant`): reference
        // only, so a direct value has no persistent form and is dropped, as vanilla's encoder rejects it.
        ("painting/variant", DataComponent::PaintingVariant(holder)) => match holder {
            Holder::Reference(id) => Tag::String(registry_name("minecraft:painting_variant", *id - 1)?.to_string()),
            Holder::Direct(_) => return None,
        },
        // Persistent-only, kept in NBT form like `can_place_on` (`LockCode.CODEC`, `DebugStickState`).
        ("lock", DataComponent::Lock(tag)) | ("debug_stick_state", DataComponent::DebugStickState(tag)) => tag.clone(),
        // `Unit.CODEC` (`DataComponents`): an empty compound.
        ("intangible_projectile", DataComponent::IntangibleProjectile) | ("waxed", DataComponent::Unit) => {
            Tag::Compound(Compound::new())
        }
        (name, DataComponent::DyeColorValue(id)) if DYE_VALUE_COMPONENTS.contains(&name) => {
            Tag::String(dye_name(*id)?.to_string())
        }
        (name, DataComponent::VariantId(id)) if animal_variant_table(name).is_some() => {
            Tag::String(animal_variant_name(name, *id)?.to_string())
        }
        (name, DataComponent::RegistryEntry(id)) if holder_registry_of(name).is_some() => {
            Tag::String(registry_name(holder_registry_of(name)?, *id)?.to_string())
        }
        _ => return None,
    })
}

/// Inverse of [`to_nbt`]: `None` for names outside group B and for values the codec rejects.
pub(super) fn from_nbt(name: &str, tag: &Tag) -> Option<DataComponent> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match name {
        "attribute_modifiers" => DataComponent::AttributeModifiers(attribute_modifiers_from_nbt(tag)?),
        "food" => {
            let c = tag.as_compound()?;
            DataComponent::Food {
                nutrition: field_or(c, "nutrition", 0, int_of)?,
                saturation: field_or(c, "saturation", 0.0, read_f32)?,
                can_always_eat: field_or(c, "can_always_eat", false, bool_of)?,
            }
        }
        "consumable" => DataComponent::Consumable(consumable_from_nbt(tag)?),
        "use_cooldown" => {
            let c = tag.as_compound()?;
            DataComponent::UseCooldown {
                seconds: field_or(c, "seconds", 0.0, read_f32)?,
                cooldown_group: opt_field(c, "cooldown_group", read_identifier)?,
            }
        }
        "use_remainder" => DataComponent::UseRemainder(Box::new(template_from_nbt(tag)?)),
        "tool" => DataComponent::Tool(tool_from_nbt(tag)?),
        "weapon" => {
            let c = tag.as_compound()?;
            DataComponent::Weapon {
                item_damage_per_attack: field_or(c, "item_damage_per_attack", 1, int_of)?,
                disable_blocking_for_seconds: field_or(c, "disable_blocking_for_seconds", 0.0, read_f32)?,
            }
        }
        "equippable" => DataComponent::Equippable(equippable_from_nbt(tag)?),
        "blocks_attacks" => DataComponent::BlocksAttacks(blocks_attacks_from_nbt(tag)?),
        "death_protection" => {
            let c = tag.as_compound()?;
            DataComponent::DeathProtection(field_or(c, "death_effects", Vec::new(), consume_effects_from_nbt)?)
        }
        "swing_animation" | "attack_animation" | "interact_animation" => {
            let c = tag.as_compound()?;
            DataComponent::SwingAnimation {
                animation: field_or(c, "type", SWING_DEFAULT_TYPE, |t| swing_type_id(t.as_str()?))?,
                duration: field_or(c, "duration", SWING_DEFAULT_DURATION, int_of)?,
            }
        }
        "potion_contents" => DataComponent::PotionContents(potion_contents_from_nbt(tag)?),
        "suspicious_stew_effects" => DataComponent::SuspiciousStewEffects(stew_effects_from_nbt(tag)?),
        "charged_projectiles" | "bundle_contents" => {
            DataComponent::ItemStackTemplates(templates_from_nbt(tag)?)
        }
        "container" => DataComponent::ContainerContents(container_from_nbt(tag)?),
        "container_loot" => {
            let c = tag.as_compound()?;
            DataComponent::ContainerLoot {
                loot_table: req(c, "loot_table", read_identifier)?,
                seed: field_or(c, "seed", 0, read_i64)?,
            }
        }
        "entity_data" => entity_data_from_nbt(tag)?,
        "bucket_entity_data" => match tag {
            Tag::Compound(_) => DataComponent::Nbt(tag.clone()),
            _ => return None,
        },
        "can_place_on" | "can_break" => DataComponent::AdventureModePredicate(tag.clone()),
        "lodestone_tracker" => DataComponent::LodestoneTracker(lodestone_from_nbt(tag)?),
        "map_decorations" => DataComponent::MapDecorations(map_decorations_from_nbt(tag)?),
        "recipes" => DataComponent::Recipes(
            tag.as_list()?
                .iter()
                .map(|t| Some(full_name(t.as_str()?)))
                .collect::<Option<Vec<String>>>()?,
        ),
        "sulfur_cube_content" => DataComponent::SulfurCubeContent(Box::new(template_from_nbt(tag)?)),
        "use_effects" => {
            let c = tag.as_compound()?;
            DataComponent::UseEffects {
                can_sprint: field_or(c, "can_sprint", false, bool_of)?,
                interact_vibrations: field_or(c, "interact_vibrations", true, bool_of)?,
                speed_multiplier: field_or(c, "speed_multiplier", USE_EFFECTS_DEFAULT_SPEED, read_f32)?,
            }
        }
        "attack_range" => {
            let c = tag.as_compound()?;
            DataComponent::AttackRange {
                min_reach: field_or(c, "min_reach", 0.0, read_f32)?,
                max_reach: field_or(c, "max_reach", 3.0, read_f32)?,
                min_creative_reach: field_or(c, "min_creative_reach", 0.0, read_f32)?,
                max_creative_reach: field_or(c, "max_creative_reach", 5.0, read_f32)?,
                hitbox_margin: field_or(c, "hitbox_margin", 0.3, read_f32)?,
                mob_factor: field_or(c, "mob_factor", 1.0, read_f32)?,
            }
        }
        "enchantable" => DataComponent::Enchantable(req(tag.as_compound()?, "value", int_of)?),
        "villager_food" => DataComponent::VillagerFood(req(tag.as_compound()?, "nutrition", int_of)?),
        "damage_resistant" => {
            DataComponent::DamageResistant(holder_set_from_nbt(tag.as_compound()?.get("types")?, "minecraft:damage_type")?)
        }
        "repairable" => {
            DataComponent::Repairable(holder_set_from_nbt(tag.as_compound()?.get("items")?, "minecraft:item")?)
        }
        "provides_banner_patterns" => {
            DataComponent::ProvidesBannerPatterns(holder_set_from_nbt(tag, "minecraft:banner_pattern")?)
        }
        "mob_visibility" => {
            let c = tag.as_compound()?;
            DataComponent::MobVisibility {
                targeting_entity_types: holder_set_from_nbt(c.get("targeting_entity_types")?, "minecraft:entity_type")?,
                visibility: req(c, "visibility", read_f32)?,
            }
        }
        "piercing_weapon" => {
            let c = tag.as_compound()?;
            DataComponent::PiercingWeapon {
                deals_knockback: field_or(c, "deals_knockback", true, bool_of)?,
                dismounts: field_or(c, "dismounts", false, bool_of)?,
                sound: opt_field(c, "sound", sound_from_nbt)?,
                hit_sound: opt_field(c, "hit_sound", sound_from_nbt)?,
            }
        }
        "break_sound" => DataComponent::BreakSound(sound_from_nbt(tag)?),
        "kinetic_weapon" => {
            let c = tag.as_compound()?;
            DataComponent::KineticWeapon(KineticWeaponComponent {
                contact_cooldown_ticks: non_negative_int(c, "contact_cooldown_ticks", KINETIC_CONTACT_COOLDOWN_DEFAULT)?,
                delay_ticks: non_negative_int(c, "delay_ticks", 0)?,
                dismount_conditions: opt_field(c, "dismount_conditions", kinetic_condition_from_nbt)?,
                knockback_conditions: opt_field(c, "knockback_conditions", kinetic_condition_from_nbt)?,
                damage_conditions: opt_field(c, "damage_conditions", kinetic_condition_from_nbt)?,
                forward_movement: field_or(c, "forward_movement", 0.0, read_f32)?,
                damage_multiplier: field_or(c, "damage_multiplier", 1.0, read_f32)?,
                sound: opt_field(c, "sound", sound_from_nbt)?,
                hit_sound: opt_field(c, "hit_sound", sound_from_nbt)?,
            })
        }
        "jukebox_playable" => DataComponent::JukeboxPlayable(match tag {
            Tag::String(name) => Holder::Reference(registry_id("minecraft:jukebox_song", &full_name(name))? + 1),
            Tag::Compound(_) => Holder::Direct(jukebox_song_from_nbt(tag)?),
            _ => return None,
        }),
        "block_state" => {
            let c = tag.as_compound()?;
            let mut pairs = Vec::with_capacity(c.len());
            for (key, value) in c.iter() {
                pairs.push((key.to_string(), value.as_str()?.to_string()));
            }
            DataComponent::BlockItemState(pairs)
        }
        "block_entity_data" => {
            let (block_entity_type, inner) = typed_data_from_nbt("minecraft:block_entity_type", tag.as_compound()?)?;
            DataComponent::BlockEntityData { block_entity_type, tag: inner }
        }
        "bees" => DataComponent::Bees(list_of(Some(tag), bee_from_nbt)?),
        "sign_text_front" | "sign_text_back" => {
            let c = tag.as_compound()?;
            let messages = sign_lines_from_nbt(c.get("messages")?)?;
            let filtered_messages =
                opt_field(c, "filtered_messages", sign_lines_from_nbt)?.unwrap_or_else(|| messages.clone());
            DataComponent::SignText(SignTextContent {
                messages,
                filtered_messages,
                color: field_or(c, "color", DYE_BLACK, |t| dye_id(t.as_str()?))?,
                has_glowing_text: field_or(c, "has_glowing_text", false, bool_of)?,
            })
        }
        "compostable" => {
            let c = tag.as_compound()?;
            DataComponent::Compostable(req(c, "layers", |t| resolvable_from_nbt(t, int_of))?)
        }
        "cooking_fuel" => {
            let c = tag.as_compound()?;
            DataComponent::CookingFuel {
                burn_time: req(c, "burn_time", |t| resolvable_from_nbt(t, int_of))?,
                speed_multiplier: req(c, "speed_multiplier", |t| resolvable_from_nbt(t, read_f32))?,
            }
        }
        "brewing_fuel" => {
            let c = tag.as_compound()?;
            DataComponent::BrewingFuel {
                uses: req(c, "uses", |t| resolvable_from_nbt(t, int_of))?,
                speed_multiplier: req(c, "speed_multiplier", |t| resolvable_from_nbt(t, read_f32))?,
            }
        }
        "provides_trim_material" => DataComponent::ProvidesTrimMaterial(match tag {
            Tag::String(name) => Holder::Reference(registry_id("minecraft:trim_material", &full_name(name))? + 1),
            Tag::Compound(_) => Holder::Direct(trim_material_from_nbt(tag)?),
            _ => return None,
        }),
        "painting/variant" => DataComponent::PaintingVariant(match tag {
            Tag::String(name) => Holder::Reference(registry_id("minecraft:painting_variant", &full_name(name))? + 1),
            _ => return None,
        }),
        "lock" => DataComponent::Lock(tag.clone()),
        "debug_stick_state" => DataComponent::DebugStickState(tag.clone()),
        "intangible_projectile" => DataComponent::IntangibleProjectile,
        "waxed" => DataComponent::Unit,
        n if DYE_VALUE_COMPONENTS.contains(&n) => DataComponent::DyeColorValue(dye_id(tag.as_str()?)?),
        n if animal_variant_table(n).is_some() => DataComponent::VariantId(animal_variant_id(n, tag.as_str()?)?),
        n if holder_registry_of(n).is_some() => {
            DataComponent::RegistryEntry(registry_id(holder_registry_of(n)?, &full_name(tag.as_str()?))?)
        }
        _ => return None,
    })
}

/// `SignText` line list (`listOf(4, 4)`, `SignText`): exactly four components.
const SIGN_LINES: usize = 4;
/// `DyeColor.BLACK` idMapper id (`DyeColor`), the `SignText` default colour.
const DYE_BLACK: i32 = 15;
/// `UseEffects.DEFAULT` speed multiplier (`UseEffects`).
const USE_EFFECTS_DEFAULT_SPEED: f32 = 0.2;

/// `DataComponents` `DyeColor` components (`STREAM_CODEC` = idMapper VarInt, `CODEC` = name).
const DYE_VALUE_COMPONENTS: [&str; 7] = [
    "wolf/collar",
    "cat/collar",
    "sheep/color",
    "shulker/color",
    "tropical_fish/base_color",
    "tropical_fish/pattern_color",
    "cushion/color",
];

/// `TropicalFish.Pattern` `(packed id, name)` (`TropicalFish`): `base.id | index << 8`.
const TROPICAL_FISH_PATTERNS: [(i32, &str); 12] = [
    (0, "kob"),
    (256, "sunstreak"),
    (512, "snooper"),
    (768, "dasher"),
    (1024, "brinely"),
    (1280, "spotty"),
    (1, "flopper"),
    (257, "stripey"),
    (513, "glitter"),
    (769, "blockfish"),
    (1025, "betty"),
    (1281, "clayfish"),
];

/// Animal variant enums on an `idMapper` VarInt wire form (`DataComponents`): `(id, serialized
/// name)` per variant, in the enums' declaration order (`Fox`, `Salmon`, …).
fn animal_variant_table(component: &str) -> Option<&'static [(i32, &'static str)]> {
    let table: &'static [(i32, &'static str)] = match component {
        "fox/variant" => &[(0, "red"), (1, "snow")],
        "salmon/size" => &[(0, "small"), (1, "medium"), (2, "large")],
        "parrot/variant" => &[(0, "red_blue"), (1, "blue"), (2, "green"), (3, "yellow_blue"), (4, "gray")],
        "tropical_fish/pattern" => &TROPICAL_FISH_PATTERNS,
        "mooshroom/variant" => &[(0, "red"), (1, "brown")],
        "rabbit/variant" => {
            &[(0, "brown"), (1, "white"), (2, "black"), (3, "white_splotched"), (4, "gold"), (5, "salt"), (99, "evil")]
        }
        "llama/variant" => &[(0, "creamy"), (1, "white"), (2, "brown"), (3, "gray")],
        "axolotl/variant" => &[(0, "lucy"), (1, "wild"), (2, "gold"), (3, "cyan"), (4, "blue")],
        "horse/variant" => {
            &[(0, "white"), (1, "creamy"), (2, "chestnut"), (3, "brown"), (4, "black"), (5, "gray"), (6, "dark_brown")]
        }
        _ => return None,
    };
    Some(table)
}

fn animal_variant_name(component: &str, id: i32) -> Option<&'static str> {
    animal_variant_table(component)?.iter().find(|(v, _)| *v == id).map(|(_, name)| *name)
}

fn animal_variant_id(component: &str, name: &str) -> Option<i32> {
    animal_variant_table(component)?.iter().find(|(_, n)| *n == name).map(|(id, _)| *id)
}

/// Registry of a `holderRegistry` component: the plain VarInt entry id names one of its entries
/// (`DataComponents`; `DamageType.STREAM_CODEC`, `DamageType`).
fn holder_registry_of(component: &str) -> Option<&'static str> {
    Some(match component {
        "villager/variant" => "minecraft:villager_type",
        "wolf/variant" => "minecraft:wolf_variant",
        "wolf/sound_variant" => "minecraft:wolf_sound_variant",
        "pig/variant" => "minecraft:pig_variant",
        "pig/sound_variant" => "minecraft:pig_sound_variant",
        "cow/variant" => "minecraft:cow_variant",
        "cow/sound_variant" => "minecraft:cow_sound_variant",
        "chicken/variant" => "minecraft:chicken_variant",
        "chicken/sound_variant" => "minecraft:chicken_sound_variant",
        "zombie_nautilus/variant" => "minecraft:zombie_nautilus_variant",
        "frog/variant" => "minecraft:frog_variant",
        "cat/variant" => "minecraft:cat_variant",
        "cat/sound_variant" => "minecraft:cat_sound_variant",
        "damage_type" => "minecraft:damage_type",
        "provides_pottery_pattern" => "minecraft:decorated_pot_pattern",
        "block_transformer" => "minecraft:block_transformer",
        _ => return None,
    })
}

/// `Resolvable` numbers (`ResolvableInt.CODEC`, `ResolvableInt`; `ResolvableFloat`): a constant
/// number, or the key of a context provider written as its Identifier.
fn resolvable_to_nbt<T>(value: &Resolvable<T>, constant: impl Fn(&T) -> Tag) -> Tag {
    match value {
        Resolvable::Constant(x) => constant(x),
        Resolvable::Reference(key) => Tag::String(key.to_string()),
    }
}

fn resolvable_from_nbt<T>(tag: &Tag, constant: impl Fn(&Tag) -> Option<T>) -> Option<Resolvable<T>> {
    match tag {
        Tag::String(key) => Some(Resolvable::Reference(key.parse::<Identifier>().ok()?)),
        other => constant(other).map(Resolvable::Constant),
    }
}

/// `SignText.CODEC` line list (`listOf(4, 4)`): exactly four components.
fn sign_lines_from_nbt(tag: &Tag) -> Option<Vec<Text>> {
    let lines = list_of(Some(tag), |t| Text::from_nbt(t).ok())?;
    (lines.len() == SIGN_LINES).then_some(lines)
}

/// `TypedEntityData.codec` encode (`TypedEntityData`): the tag with `id` set to the type's key.
fn typed_data_to_nbt(registry: &str, id: i32, tag: &Compound) -> Option<Compound> {
    let mut c = tag.clone();
    c.put_str("id", registry_name(registry, id)?);
    Some(c)
}

/// `TypedEntityData.codec` decode (`TypedEntityData`): `id` is removed, then parsed as the type.
fn typed_data_from_nbt(registry: &str, c: &Compound) -> Option<(i32, Compound)> {
    let id = registry_id(registry, &full_name(c.get_str("id")?))?;
    let mut inner = c.clone();
    inner.remove("id");
    Some((id, inner))
}

/// `BeehiveBlockEntity.Occupant.CODEC` (`BeehiveBlockEntity`): `entity_data`, `ticks_in_hive`,
/// `min_ticks_in_hive`.
fn bee_from_nbt(tag: &Tag) -> Option<BeeOccupant> {
    let c = tag.as_compound()?;
    let (entity_type, entity_tag) = typed_data_from_nbt("minecraft:entity_type", c.get_compound("entity_data")?)?;
    Some(BeeOccupant {
        entity_type,
        entity_tag,
        ticks_in_hive: req(c, "ticks_in_hive", int_of)?,
        min_ticks_in_hive: req(c, "min_ticks_in_hive", int_of)?,
    })
}

/// `JukeboxSong.DIRECT_CODEC` (`JukeboxSong`): `sound_event`, `description`, `length_in_seconds`,
/// `comparator_output`.
fn jukebox_song_to_nbt(song: &JukeboxSong) -> Option<Tag> {
    let mut c = Compound::new();
    c.insert("sound_event", sound_to_nbt(&song.sound_event)?);
    c.insert("description", song.description.to_nbt());
    c.put_float("length_in_seconds", song.length_in_seconds);
    c.put_int("comparator_output", song.comparator_output);
    Some(Tag::Compound(c))
}

fn jukebox_song_from_nbt(tag: &Tag) -> Option<JukeboxSong> {
    let c = tag.as_compound()?;
    Some(JukeboxSong {
        sound_event: sound_from_nbt(c.get("sound_event")?)?,
        description: Text::from_nbt(c.get("description")?).ok()?,
        length_in_seconds: req(c, "length_in_seconds", read_f32)?,
        comparator_output: req(c, "comparator_output", int_of)?,
    })
}

/// `TrimMaterial.DIRECT_CODEC` (`TrimMaterial`): `palette_id` and `description`.
pub(super) fn trim_material_to_nbt(material: &TrimMaterialValue) -> Option<Tag> {
    let mut c = Compound::new();
    c.put_str("palette_id", material.palette_id.to_string());
    c.insert("description", material.description.to_nbt());
    Some(Tag::Compound(c))
}

pub(super) fn trim_material_from_nbt(tag: &Tag) -> Option<TrimMaterialValue> {
    let c = tag.as_compound()?;
    Some(TrimMaterialValue {
        palette_id: req(c, "palette_id", read_identifier)?,
        description: Text::from_nbt(c.get("description")?).ok()?,
    })
}

/// `TrimPattern.DIRECT_CODEC` (`TrimPattern`): `asset_id`, `description` and `decal`
/// (`optionalAlwaysPresentFieldOf`, so always written).
pub(super) fn trim_pattern_to_nbt(pattern: &mc_protocol::item::TrimPatternValue) -> Option<Tag> {
    let mut c = Compound::new();
    c.put_str("asset_id", pattern.asset_id.to_string());
    c.insert("description", pattern.description.to_nbt());
    c.put_bool("decal", pattern.decal);
    Some(Tag::Compound(c))
}

pub(super) fn trim_pattern_from_nbt(tag: &Tag) -> Option<mc_protocol::item::TrimPatternValue> {
    let c = tag.as_compound()?;
    Some(mc_protocol::item::TrimPatternValue {
        asset_id: req(c, "asset_id", read_identifier)?,
        description: Text::from_nbt(c.get("description")?).ok()?,
        decal: super::bool_field(c, "decal")?,
    })
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Strip a leading `minecraft:` namespace.
fn short_name(name: &str) -> &str {
    name.strip_prefix("minecraft:").unwrap_or(name)
}

/// Entry name of protocol id `id` in `registry`: the `registries.json` table
/// first, then the synchronized registries (`damage_type`).
fn registry_name(registry: &str, id: i32) -> Option<&'static str> {
    if id < 0 {
        return None;
    }
    mc_data::registry::entry_name(registry, id).or_else(|| {
        mc_data::synced::ALL
            .iter()
            .find(|r| r.name == registry)?
            .entries
            .get(id as usize)
            .copied()
    })
}

/// Protocol id of the fully qualified entry `name` in `registry`.
fn registry_id(registry: &str, name: &str) -> Option<i32> {
    mc_data::registry::protocol_id(registry, name)
        .or_else(|| mc_data::synced::entry_id(registry, name).map(i32::from))
}

fn read_i64(t: &Tag) -> Option<i64> {
    match t {
        Tag::Long(v) => Some(*v),
        other => other.as_f64().map(|v| v as i64),
    }
}

fn read_f32(t: &Tag) -> Option<f32> {
    t.as_f64().map(|v| v as f32)
}

fn read_f64(t: &Tag) -> Option<f64> {
    t.as_f64()
}

fn read_string(t: &Tag) -> Option<String> {
    t.as_str().map(str::to_string)
}

fn read_identifier(t: &Tag) -> Option<Identifier> {
    t.as_str()?.parse::<Identifier>().ok()
}

/// A required field: absent or malformed is `None`.
fn req<T>(c: &Compound, key: &str, read: impl Fn(&Tag) -> Option<T>) -> Option<T> {
    c.get(key).and_then(read)
}

/// A field with a default: absent yields `default`, malformed is `None`.
fn field_or<T>(c: &Compound, key: &str, default: T, read: impl Fn(&Tag) -> Option<T>) -> Option<T> {
    match c.get(key) {
        Some(t) => read(t),
        None => Some(default),
    }
}

/// An `optionalFieldOf(name)` field: `Some(None)` when absent, `None` when malformed.
fn opt_field<T>(c: &Compound, key: &str, read: impl Fn(&Tag) -> Option<T>) -> Option<Option<T>> {
    match c.get(key) {
        Some(t) => read(t).map(Some),
        None => Some(None),
    }
}

// ---------------------------------------------------------------------------
// Enum names
// ---------------------------------------------------------------------------

/// `EquipmentSlot.getSerializedName` (`world/entity/EquipmentSlot`).
fn equipment_slot_name(slot: EquipmentSlot) -> &'static str {
    match slot {
        EquipmentSlot::MainHand => "mainhand",
        EquipmentSlot::OffHand => "offhand",
        EquipmentSlot::Feet => "feet",
        EquipmentSlot::Legs => "legs",
        EquipmentSlot::Chest => "chest",
        EquipmentSlot::Head => "head",
        EquipmentSlot::Body => "body",
        EquipmentSlot::Saddle => "saddle",
    }
}

fn equipment_slot_from_name(name: &str) -> Option<EquipmentSlot> {
    Some(match name {
        "mainhand" => EquipmentSlot::MainHand,
        "offhand" => EquipmentSlot::OffHand,
        "feet" => EquipmentSlot::Feet,
        "legs" => EquipmentSlot::Legs,
        "chest" => EquipmentSlot::Chest,
        "head" => EquipmentSlot::Head,
        "body" => EquipmentSlot::Body,
        "saddle" => EquipmentSlot::Saddle,
        _ => return None,
    })
}

/// `ItemUseAnimation` in id order (`world/item/ItemUseAnimation`).
fn item_use_animation_name(id: i32) -> Option<&'static str> {
    const NAMES: [&str; 12] = [
        "none", "eat", "drink", "block", "bow", "trident", "crossbow", "spyglass", "toot_horn",
        "brush", "bundle", "spear",
    ];
    NAMES.get(usize::try_from(id).ok()?).copied()
}

fn item_use_animation_id(name: &str) -> Option<i32> {
    (0..12).find(|id| item_use_animation_name(*id) == Some(name))
}

/// `SwingAnimationType` in id order (`world/item/SwingAnimationType`).
fn swing_type_name(id: i32) -> Option<&'static str> {
    match id {
        0 => Some("none"),
        1 => Some("whack"),
        2 => Some("stab"),
        _ => None,
    }
}

fn swing_type_id(name: &str) -> Option<i32> {
    match name {
        "none" => Some(0),
        "whack" => Some(1),
        "stab" => Some(2),
        _ => None,
    }
}

/// `AttributeModifier.Operation` (`world/entity/ai/attributes/AttributeModifier`).
fn modifier_op_name(id: i32) -> Option<&'static str> {
    match id {
        0 => Some("add_value"),
        1 => Some("add_multiplied_base"),
        2 => Some("add_multiplied_total"),
        _ => None,
    }
}

fn modifier_op_id(name: &str) -> Option<i32> {
    match name {
        "add_value" => Some(0),
        "add_multiplied_base" => Some(1),
        "add_multiplied_total" => Some(2),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Holders and holder sets
// ---------------------------------------------------------------------------

/// `SoundEvent.CODEC` (`sounds/SoundEvent`): a registry key string
/// for a registered sound, or `{sound_id, range?}` for a direct one.
fn sound_to_nbt(sound: &SoundEvent) -> Option<Tag> {
    match sound {
        // A holder id is `entry_id + 1` (`SoundEvent::Reference`).
        SoundEvent::Reference(holder) => {
            Some(Tag::String(registry_name("minecraft:sound_event", holder - 1)?.to_string()))
        }
        SoundEvent::Direct { name, fixed_range } => {
            let mut c = Compound::new();
            c.put_str("sound_id", name.to_string());
            if let Some(range) = fixed_range {
                c.put_float("range", *range);
            }
            Some(Tag::Compound(c))
        }
    }
}

fn sound_from_nbt(tag: &Tag) -> Option<SoundEvent> {
    match tag {
        Tag::String(name) => {
            let id = registry_id("minecraft:sound_event", &full_name(name))?;
            Some(SoundEvent::Reference(id + 1))
        }
        Tag::Compound(c) => Some(SoundEvent::Direct {
            name: req(c, "sound_id", read_identifier)?,
            // `SoundEvent.DIRECT_CODEC` (`SoundEvent`): `Codec.FLOAT.lenientOptionalFieldOf("range")`
            // — a `range` that does not read as a float is dropped, and the sound (with the component
            // holding it) still decodes; rejecting the whole sound here would lose a kinetic weapon
            // because of one optional hint.
            fixed_range: opt_field(c, "range", read_f32).flatten(),
        }),
        _ => None,
    }
}

/// `KineticWeapon.CODEC` default of `contact_cooldown_ticks` (`KineticWeapon`).
const KINETIC_CONTACT_COOLDOWN_DEFAULT: i32 = 10;

/// `KineticWeapon.CODEC` (`KineticWeapon`): `optionalFieldOf` omits every field still
/// equal to its default, so a spear's default write keeps only the values it sets.
fn kinetic_weapon_to_nbt(weapon: &KineticWeaponComponent) -> Option<Compound> {
    let mut c = Compound::new();
    if weapon.contact_cooldown_ticks != KINETIC_CONTACT_COOLDOWN_DEFAULT {
        c.put_int("contact_cooldown_ticks", weapon.contact_cooldown_ticks);
    }
    if weapon.delay_ticks != 0 {
        c.put_int("delay_ticks", weapon.delay_ticks);
    }
    if let Some(condition) = &weapon.dismount_conditions {
        c.insert("dismount_conditions", kinetic_condition_to_nbt(condition));
    }
    if let Some(condition) = &weapon.knockback_conditions {
        c.insert("knockback_conditions", kinetic_condition_to_nbt(condition));
    }
    if let Some(condition) = &weapon.damage_conditions {
        c.insert("damage_conditions", kinetic_condition_to_nbt(condition));
    }
    if weapon.forward_movement != 0.0 {
        c.put_float("forward_movement", weapon.forward_movement);
    }
    if weapon.damage_multiplier != 1.0 {
        c.put_float("damage_multiplier", weapon.damage_multiplier);
    }
    if let Some(sound) = &weapon.sound {
        c.insert("sound", sound_to_nbt(sound)?);
    }
    if let Some(sound) = &weapon.hit_sound {
        c.insert("hit_sound", sound_to_nbt(sound)?);
    }
    Some(c)
}

/// `KineticWeapon.Condition.CODEC` (`KineticWeapon`): a required `max_duration_ticks`,
/// then `min_speed` and `min_relative_speed` at 0 unless set.
fn kinetic_condition_to_nbt(condition: &KineticWeaponCondition) -> Tag {
    let mut c = Compound::new();
    c.put_int("max_duration_ticks", condition.max_duration_ticks);
    if condition.min_speed != 0.0 {
        c.put_float("min_speed", condition.min_speed);
    }
    if condition.min_relative_speed != 0.0 {
        c.put_float("min_relative_speed", condition.min_relative_speed);
    }
    Tag::Compound(c)
}

fn kinetic_condition_from_nbt(tag: &Tag) -> Option<KineticWeaponCondition> {
    let c = tag.as_compound()?;
    let max_duration_ticks = int_of(c.get("max_duration_ticks")?)?;
    if max_duration_ticks < 0 {
        return None;
    }
    Some(KineticWeaponCondition {
        max_duration_ticks,
        min_speed: field_or(c, "min_speed", 0.0, read_f32)?,
        min_relative_speed: field_or(c, "min_relative_speed", 0.0, read_f32)?,
    })
}

/// `ExtraCodecs.NON_NEGATIVE_INT` (`ExtraCodecs`): a `Codec.INT` field that rejects a negative
/// value, with `optionalFieldOf`'s default when absent.
fn non_negative_int(c: &Compound, key: &str, default: i32) -> Option<i32> {
    match c.get(key) {
        None => Some(default),
        Some(tag) => {
            let value = int_of(tag)?;
            (value >= 0).then_some(value)
        }
    }
}

/// `HolderSetCodec` (`core/registries/codec/HolderSetCodec`): a named set
/// is `"#namespace:tag"`; a direct set is `compactListCodec` (one entry bare,
/// otherwise a list). Direct ids are plain entries of `registry`.
fn holder_set_to_nbt(set: &HolderSet, registry: &str) -> Option<Tag> {
    match set {
        HolderSet::NamedTag(tag) => Some(Tag::String(format!("#{tag}"))),
        HolderSet::Direct(ids) => {
            let mut names = Vec::with_capacity(ids.len());
            for id in ids {
                names.push(Tag::String(registry_name(registry, *id)?.to_string()));
            }
            if names.len() == 1 {
                names.pop()
            } else {
                Some(list_tag(names))
            }
        }
    }
}

fn holder_set_from_nbt(tag: &Tag, registry: &str) -> Option<HolderSet> {
    match tag {
        Tag::String(s) => match s.strip_prefix('#') {
            Some(tag_name) => Some(HolderSet::NamedTag(tag_name.parse::<Identifier>().ok()?)),
            None => Some(HolderSet::Direct(vec![registry_id(registry, &full_name(s))?])),
        },
        Tag::List(list) => {
            let mut ids = Vec::with_capacity(list.len());
            for entry in list.iter() {
                ids.push(registry_id(registry, &full_name(entry.as_str()?))?);
            }
            Some(HolderSet::Direct(ids))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Item stack templates
// ---------------------------------------------------------------------------

fn templates_to_nbt(items: &[ItemStackTemplate]) -> Tag {
    list_tag(items.iter().map(|item| Tag::Compound(template_to_nbt(item))).collect())
}

fn templates_from_nbt(tag: &Tag) -> Option<Vec<ItemStackTemplate>> {
    tag.as_list()?.iter().map(template_from_nbt).collect()
}

/// `ItemContainerContents.CODEC` (`world/item/component/ItemContainerContents`,
/// `Slot.CODEC`): a list of `{slot: 0..255, item: template}` for the filled slots.
fn container_to_nbt(slots: &[Option<ItemStackTemplate>]) -> Option<Tag> {
    let mut out = Vec::new();
    for (index, slot) in slots.iter().enumerate() {
        let Some(item) = slot else { continue };
        let slot_index = i32::try_from(index).ok().filter(|s| (0..256).contains(s))?;
        let mut entry = Compound::new();
        entry.put_int("slot", slot_index);
        entry.insert("item", Tag::Compound(template_to_nbt(item)));
        out.push(Tag::Compound(entry));
    }
    Some(list_tag(out))
}

/// `ItemContainerContents.fromSlots`: a dense list up to the highest filled slot.
fn container_from_nbt(tag: &Tag) -> Option<Vec<Option<ItemStackTemplate>>> {
    let list = tag.as_list()?;
    if list.len() > 256 {
        return None;
    }
    let mut entries = Vec::with_capacity(list.len());
    for entry in list.iter() {
        let c = entry.as_compound()?;
        let slot = req(c, "slot", int_of)?;
        if !(0..256).contains(&slot) {
            return None;
        }
        entries.push((slot as usize, template_from_nbt(c.get("item")?)?));
    }
    let len = entries.iter().map(|(slot, _)| slot + 1).max().unwrap_or(0);
    let mut slots = vec![None; len];
    for (slot, item) in entries {
        slots[slot] = Some(item);
    }
    Some(slots)
}

/// `TypedEntityData.codec` encode (`world/item/component/TypedEntityData`): the
/// entity compound copied, then `id` put over it, so the type id wins over a field of the same name.
fn entity_data_to_nbt(entity_type: i32, tag: &Compound) -> Option<Tag> {
    let mut c = tag.clone();
    c.put_str("id", registry_name("minecraft:entity_type", entity_type)?);
    Some(Tag::Compound(c))
}

/// `TypedEntityData.codec` decode (`TypedEntityData`): `id` is removed, then parsed as the type.
fn entity_data_from_nbt(tag: &Tag) -> Option<DataComponent> {
    let c = tag.as_compound()?;
    let entity_type = registry_id("minecraft:entity_type", &full_name(c.get_str("id")?))?;
    let mut inner = c.clone();
    inner.remove("id");
    Some(DataComponent::EntityData { entity_type, tag: inner })
}

// ---------------------------------------------------------------------------
// attribute_modifiers
// ---------------------------------------------------------------------------

/// `ItemAttributeModifiers.CODEC` (`world/item/component/ItemAttributeModifiers`)
/// with `Entry.CODEC`: `type` (attribute), `id`, `amount`, `operation`,
/// then `slot` (`any` omitted) and `display` (`default` omitted). `Display.CODEC`
///  is `{type: default|hidden|override, value?}`.
fn attribute_modifiers_to_nbt(entries: &[AttributeModifierEntry]) -> Option<Tag> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut c = Compound::new();
        c.put_str("type", registry_name("minecraft:attribute", entry.attribute)?);
        c.put_str("id", entry.modifier_id.to_string());
        c.put_double("amount", entry.amount);
        c.put_str("operation", modifier_op_name(entry.operation)?);
        if entry.slot != EquipmentSlotGroup::Any {
            c.put_str("slot", entry.slot.name());
        }
        match &entry.display {
            AttributeDisplay::Default => {}
            AttributeDisplay::Hidden => {
                let mut display = Compound::new();
                display.put_str("type", "hidden");
                c.insert("display", Tag::Compound(display));
            }
            AttributeDisplay::Override(text) => {
                let mut display = Compound::new();
                display.put_str("type", "override");
                display.insert("value", text.to_nbt());
                c.insert("display", Tag::Compound(display));
            }
        }
        out.push(Tag::Compound(c));
    }
    Some(list_tag(out))
}

fn attribute_modifiers_from_nbt(tag: &Tag) -> Option<Vec<AttributeModifierEntry>> {
    let mut out = Vec::new();
    for entry in tag.as_list()?.iter() {
        let c = entry.as_compound()?;
        let slot = match c.get("slot") {
            None => EquipmentSlotGroup::Any,
            Some(t) => EquipmentSlotGroup::from_name(t.as_str()?)?,
        };
        let display = match c.get("display") {
            None => AttributeDisplay::Default,
            Some(d) => display_from_nbt(d)?,
        };
        out.push(AttributeModifierEntry {
            attribute: registry_id("minecraft:attribute", &full_name(c.get_str("type")?))?,
            modifier_id: req(c, "id", read_identifier)?,
            // `/give` leniency: operation and amount may be omitted (`add_value`, 0.0).
            amount: field_or(c, "amount", 0.0, read_f64)?,
            operation: modifier_op_id(c.get_str("operation").unwrap_or("add_value"))?,
            slot,
            display,
        });
    }
    Some(out)
}

fn display_from_nbt(tag: &Tag) -> Option<AttributeDisplay> {
    // `/give` also takes the bare `"hidden"` / `"default"` shorthand.
    if let Tag::String(s) = tag {
        return match s.as_str() {
            "default" => Some(AttributeDisplay::Default),
            "hidden" => Some(AttributeDisplay::Hidden),
            _ => None,
        };
    }
    let c = tag.as_compound()?;
    Some(match c.get_str("type")? {
        "default" => AttributeDisplay::Default,
        "hidden" => AttributeDisplay::Hidden,
        "override" => AttributeDisplay::Override(Box::new(Text::from_nbt(c.get("value")?).ok()?)),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// consumable and consume effects
// ---------------------------------------------------------------------------

/// `Consumable.CODEC` (`world/item/component/Consumable`): `consume_seconds`
/// (1.6), `animation` (eat), `sound` (`entity.generic.eat`), `has_consume_particles`
/// (true), `on_consume_effects` (empty); defaults omitted.
fn consumable_to_nbt(consumable: &Consumable) -> Option<Tag> {
    let mut c = Compound::new();
    if consumable.consume_seconds != CONSUMABLE_DEFAULT_SECONDS {
        c.put_float("consume_seconds", consumable.consume_seconds);
    }
    if consumable.animation != ITEM_USE_EAT {
        c.put_str("animation", item_use_animation_name(consumable.animation)?);
    }
    if consumable.sound != SoundEvent::named(SOUND_GENERIC_EAT) {
        c.insert("sound", sound_to_nbt(&consumable.sound)?);
    }
    if !consumable.has_consume_particles {
        c.put_bool("has_consume_particles", false);
    }
    if !consumable.effects.is_empty() {
        c.insert("on_consume_effects", consume_effects_to_nbt(&consumable.effects)?);
    }
    Some(Tag::Compound(c))
}

fn consumable_from_nbt(tag: &Tag) -> Option<Consumable> {
    let c = tag.as_compound()?;
    Some(Consumable {
        consume_seconds: field_or(c, "consume_seconds", CONSUMABLE_DEFAULT_SECONDS, read_f32)?,
        animation: field_or(c, "animation", ITEM_USE_EAT, |t| item_use_animation_id(t.as_str()?))?,
        sound: field_or(c, "sound", SoundEvent::named(SOUND_GENERIC_EAT), sound_from_nbt)?,
        has_consume_particles: field_or(c, "has_consume_particles", true, bool_of)?,
        effects: field_or(c, "on_consume_effects", Vec::new(), consume_effects_from_nbt)?,
    })
}

/// `ConsumeEffect.CODEC` (`world/item/consume_effects/ConsumeEffect`): a
/// list of maps dispatched on `type`.
fn consume_effects_to_nbt(effects: &[ConsumeEffect]) -> Option<Tag> {
    let mut out = Vec::with_capacity(effects.len());
    for effect in effects {
        out.push(consume_effect_to_nbt(effect)?);
    }
    Some(list_tag(out))
}

fn consume_effects_from_nbt(tag: &Tag) -> Option<Vec<ConsumeEffect>> {
    tag.as_list()?.iter().map(consume_effect_from_nbt).collect()
}

fn consume_effect_to_nbt(effect: &ConsumeEffect) -> Option<Tag> {
    let mut c = Compound::new();
    match effect {
        // `ApplyStatusEffectsConsumeEffect.CODEC`: `effects`, `probability` (1.0).
        ConsumeEffect::ApplyEffects { effects, probability } => {
            c.put_str("type", "minecraft:apply_effects");
            c.insert("effects", effect_list_to_nbt(effects)?);
            if *probability != 1.0 {
                c.put_float("probability", *probability);
            }
        }
        // `RemoveStatusEffectsConsumeEffect.CODEC`: the `effects` holder set.
        ConsumeEffect::RemoveEffects(set) => {
            c.put_str("type", "minecraft:remove_effects");
            c.insert("effects", holder_set_to_nbt(set, "minecraft:mob_effect")?);
        }
        // `ClearAllStatusEffectsConsumeEffect.CODEC` is `MapCodec.unit`.
        ConsumeEffect::ClearAll => c.put_str("type", "minecraft:clear_all_effects"),
        // `TeleportRandomlyConsumeEffect.CODEC`: `diameter` (16), `directional_particles` (true).
        ConsumeEffect::TeleportRandomly { diameter, directional_particles } => {
            c.put_str("type", "minecraft:teleport_randomly");
            if *diameter != TELEPORT_DEFAULT_DIAMETER {
                c.put_float("diameter", *diameter);
            }
            if !*directional_particles {
                c.put_bool("directional_particles", false);
            }
        }
        // `PlaySoundConsumeEffect.CODEC`: `sound`.
        ConsumeEffect::PlaySound(sound) => {
            c.put_str("type", "minecraft:play_sound");
            c.insert("sound", sound_to_nbt(sound)?);
        }
    }
    Some(Tag::Compound(c))
}

fn consume_effect_from_nbt(tag: &Tag) -> Option<ConsumeEffect> {
    let c = tag.as_compound()?;
    Some(match short_name(c.get_str("type")?) {
        "apply_effects" => ConsumeEffect::ApplyEffects {
            effects: effect_list_from_nbt(c.get("effects")?)?,
            probability: field_or(c, "probability", 1.0, read_f32)?,
        },
        "remove_effects" => {
            ConsumeEffect::RemoveEffects(holder_set_from_nbt(c.get("effects")?, "minecraft:mob_effect")?)
        }
        "clear_all_effects" => ConsumeEffect::ClearAll,
        "teleport_randomly" => ConsumeEffect::TeleportRandomly {
            diameter: field_or(c, "diameter", TELEPORT_DEFAULT_DIAMETER, read_f32)?,
            directional_particles: field_or(c, "directional_particles", true, bool_of)?,
        },
        "play_sound" => ConsumeEffect::PlaySound(sound_from_nbt(c.get("sound")?)?),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// MobEffectInstance (potion_contents, consume effects)
// ---------------------------------------------------------------------------

/// `MobEffectInstance.CODEC` (`world/effect/MobEffectInstance`) and its
/// `Details.MAP_CODEC`. `id` appears only at the top level;
/// `hidden_effect` is a details-only nested instance. `amplifier` (0), `duration`
/// (0), `ambient` (false) and `show_particles` (true) are omitted at their
/// defaults; `show_icon` is always written.
fn effect_to_nbt(effect: &MobEffectInstance, with_id: bool) -> Option<Compound> {
    let mut c = Compound::new();
    if with_id {
        c.put_str("id", registry_name("minecraft:mob_effect", effect.effect)?);
    }
    if effect.amplifier != 0 {
        c.put_int("amplifier", effect.amplifier);
    }
    if effect.duration != 0 {
        c.put_int("duration", effect.duration);
    }
    if effect.ambient {
        c.put_bool("ambient", true);
    }
    if !effect.show_particles {
        c.put_bool("show_particles", false);
    }
    c.put_bool("show_icon", effect.show_icon);
    if let Some(hidden) = &effect.hidden_effect {
        c.insert("hidden_effect", Tag::Compound(effect_to_nbt(hidden, false)?));
    }
    Some(c)
}

fn effect_from_nbt(c: &Compound, with_id: bool) -> Option<MobEffectInstance> {
    let effect = if with_id {
        registry_id("minecraft:mob_effect", &full_name(c.get_str("id")?))?
    } else {
        -1
    };
    let show_particles = field_or(c, "show_particles", true, bool_of)?;
    Some(MobEffectInstance {
        effect,
        amplifier: field_or(c, "amplifier", 0, int_of)?,
        duration: field_or(c, "duration", 0, int_of)?,
        ambient: field_or(c, "ambient", false, bool_of)?,
        show_particles,
        show_icon: opt_field(c, "show_icon", bool_of)?.unwrap_or(show_particles),
        hidden_effect: opt_field(c, "hidden_effect", |t| {
            effect_from_nbt(t.as_compound()?, false).map(Box::new)
        })?,
    })
}

fn effect_list_to_nbt(effects: &[MobEffectInstance]) -> Option<Tag> {
    let mut out = Vec::with_capacity(effects.len());
    for effect in effects {
        out.push(Tag::Compound(effect_to_nbt(effect, true)?));
    }
    Some(list_tag(out))
}

fn effect_list_from_nbt(tag: &Tag) -> Option<Vec<MobEffectInstance>> {
    tag.as_list()?
        .iter()
        .map(|t| effect_from_nbt(t.as_compound()?, true))
        .collect()
}

// ---------------------------------------------------------------------------
// tool, equippable, blocks_attacks
// ---------------------------------------------------------------------------

/// `Tool.CODEC` (`world/item/component/Tool`) with `Tool.Rule.CODEC`
/// : `rules` (required), `default_mining_speed` (1.0), `damage_per_block`
/// (1), `can_destroy_blocks_in_creative` (true).
fn tool_to_nbt(tool: &Tool) -> Option<Tag> {
    let mut rules = Vec::with_capacity(tool.rules.len());
    for rule in &tool.rules {
        let mut c = Compound::new();
        c.insert("blocks", holder_set_to_nbt(&rule.blocks, "minecraft:block")?);
        if let Some(speed) = rule.speed {
            c.put_float("speed", speed);
        }
        if let Some(correct) = rule.correct_for_drops {
            c.put_bool("correct_for_drops", correct);
        }
        rules.push(Tag::Compound(c));
    }
    let mut c = Compound::new();
    c.insert("rules", list_tag(rules));
    if tool.default_mining_speed != 1.0 {
        c.put_float("default_mining_speed", tool.default_mining_speed);
    }
    if tool.damage_per_block != 1 {
        c.put_int("damage_per_block", tool.damage_per_block);
    }
    if !tool.can_destroy_blocks_in_creative {
        c.put_bool("can_destroy_blocks_in_creative", false);
    }
    Some(Tag::Compound(c))
}

fn tool_from_nbt(tag: &Tag) -> Option<Tool> {
    let c = tag.as_compound()?;
    let mut rules = Vec::new();
    for rule in c.get("rules")?.as_list()?.iter() {
        let r = rule.as_compound()?;
        rules.push(ToolRule {
            blocks: holder_set_from_nbt(r.get("blocks")?, "minecraft:block")?,
            speed: opt_field(r, "speed", read_f32)?,
            correct_for_drops: opt_field(r, "correct_for_drops", bool_of)?,
        });
    }
    Some(Tool {
        rules,
        default_mining_speed: field_or(c, "default_mining_speed", 1.0, read_f32)?,
        damage_per_block: field_or(c, "damage_per_block", 1, int_of)?,
        can_destroy_blocks_in_creative: field_or(c, "can_destroy_blocks_in_creative", true, bool_of)?,
    })
}

/// `Equippable.CODEC` (`world/item/equipment/Equippable`): `slot`
/// (required), `equip_sound` (`item.armor.equip_generic`), `asset_id`,
/// `camera_overlay`, `allowed_entities`, the flags `dispensable`, `swappable`,
/// `damage_on_hurt` (true) and `equip_on_interact`, `can_be_sheared` (false), and
/// `shearing_sound` (`item.shears.snip`).
fn equippable_to_nbt(equippable: &Equippable) -> Option<Tag> {
    let mut c = Compound::new();
    c.put_str("slot", equipment_slot_name(equippable.slot));
    if equippable.equip_sound != SoundEvent::named(SOUND_ARMOR_EQUIP_GENERIC) {
        c.insert("equip_sound", sound_to_nbt(&equippable.equip_sound)?);
    }
    if let Some(asset) = &equippable.asset_id {
        c.put_str("asset_id", asset.to_string());
    }
    if let Some(overlay) = &equippable.camera_overlay {
        c.put_str("camera_overlay", overlay.to_string());
    }
    if let Some(set) = &equippable.allowed_entities {
        c.insert("allowed_entities", holder_set_to_nbt(set, "minecraft:entity_type")?);
    }
    if !equippable.dispensable {
        c.put_bool("dispensable", false);
    }
    if !equippable.swappable {
        c.put_bool("swappable", false);
    }
    if !equippable.damage_on_hurt {
        c.put_bool("damage_on_hurt", false);
    }
    if equippable.equip_on_interact {
        c.put_bool("equip_on_interact", true);
    }
    if equippable.can_be_sheared {
        c.put_bool("can_be_sheared", true);
    }
    if equippable.shearing_sound != SoundEvent::named(SOUND_SHEARS_SNIP) {
        c.insert("shearing_sound", sound_to_nbt(&equippable.shearing_sound)?);
    }
    Some(Tag::Compound(c))
}

fn equippable_from_nbt(tag: &Tag) -> Option<Equippable> {
    let c = tag.as_compound()?;
    Some(Equippable {
        slot: equipment_slot_from_name(c.get_str("slot")?)?,
        equip_sound: field_or(c, "equip_sound", SoundEvent::named(SOUND_ARMOR_EQUIP_GENERIC), sound_from_nbt)?,
        asset_id: opt_field(c, "asset_id", read_identifier)?,
        camera_overlay: opt_field(c, "camera_overlay", read_identifier)?,
        allowed_entities: opt_field(c, "allowed_entities", |t| {
            holder_set_from_nbt(t, "minecraft:entity_type")
        })?,
        dispensable: field_or(c, "dispensable", true, bool_of)?,
        swappable: field_or(c, "swappable", true, bool_of)?,
        damage_on_hurt: field_or(c, "damage_on_hurt", true, bool_of)?,
        equip_on_interact: field_or(c, "equip_on_interact", false, bool_of)?,
        can_be_sheared: field_or(c, "can_be_sheared", false, bool_of)?,
        shearing_sound: field_or(c, "shearing_sound", SoundEvent::named(SOUND_SHEARS_SNIP), sound_from_nbt)?,
    })
}

/// `BlocksAttacks.CODEC` (`world/item/component/BlocksAttacks`):
/// `block_delay_seconds` (0.0), `disable_cooldown_scale` (1.0), `damage_reductions`
/// (one default reduction), `item_damage` (`ItemDamageFunction.DEFAULT`),
/// `bypassed_by`, `block_sound`, `disabled_sound`.
fn blocks_attacks_to_nbt(attacks: &BlocksAttacks) -> Option<Tag> {
    let mut c = Compound::new();
    if attacks.block_delay_seconds != 0.0 {
        c.put_float("block_delay_seconds", attacks.block_delay_seconds);
    }
    if attacks.disable_cooldown_scale != 1.0 {
        c.put_float("disable_cooldown_scale", attacks.disable_cooldown_scale);
    }
    if attacks.damage_reductions != default_damage_reductions() {
        let mut list = Vec::with_capacity(attacks.damage_reductions.len());
        for reduction in &attacks.damage_reductions {
            list.push(damage_reduction_to_nbt(reduction)?);
        }
        c.insert("damage_reductions", list_tag(list));
    }
    if attacks.item_damage != default_item_damage() {
        let mut f = Compound::new();
        f.put_float("threshold", attacks.item_damage.threshold);
        f.put_float("base", attacks.item_damage.base);
        f.put_float("factor", attacks.item_damage.factor);
        c.insert("item_damage", Tag::Compound(f));
    }
    if let Some(set) = &attacks.bypassed_by {
        c.insert("bypassed_by", holder_set_to_nbt(set, "minecraft:damage_type")?);
    }
    if let Some(sound) = &attacks.block_sound {
        c.insert("block_sound", sound_to_nbt(sound)?);
    }
    if let Some(sound) = &attacks.disable_sound {
        c.insert("disabled_sound", sound_to_nbt(sound)?);
    }
    Some(Tag::Compound(c))
}

fn blocks_attacks_from_nbt(tag: &Tag) -> Option<BlocksAttacks> {
    let c = tag.as_compound()?;
    let damage_reductions = match c.get("damage_reductions") {
        None => default_damage_reductions(),
        Some(t) => t
            .as_list()?
            .iter()
            .map(damage_reduction_from_nbt)
            .collect::<Option<Vec<_>>>()?,
    };
    let item_damage = match c.get("item_damage") {
        None => default_item_damage(),
        Some(t) => {
            let f = t.as_compound()?;
            ItemDamageFunction {
                threshold: req(f, "threshold", read_f32)?,
                base: req(f, "base", read_f32)?,
                factor: req(f, "factor", read_f32)?,
            }
        }
    };
    Some(BlocksAttacks {
        block_delay_seconds: field_or(c, "block_delay_seconds", 0.0, read_f32)?,
        disable_cooldown_scale: field_or(c, "disable_cooldown_scale", 1.0, read_f32)?,
        damage_reductions,
        item_damage,
        bypassed_by: opt_field(c, "bypassed_by", |t| holder_set_from_nbt(t, "minecraft:damage_type"))?,
        block_sound: opt_field(c, "block_sound", sound_from_nbt)?,
        disable_sound: opt_field(c, "disabled_sound", sound_from_nbt)?,
    })
}

/// `BlocksAttacks.DamageReduction.CODEC` (`BlocksAttacks`).
fn damage_reduction_to_nbt(reduction: &DamageReduction) -> Option<Tag> {
    let mut c = Compound::new();
    if reduction.horizontal_blocking_angle != 90.0 {
        c.put_float("horizontal_blocking_angle", reduction.horizontal_blocking_angle);
    }
    if let Some(set) = &reduction.damage_type {
        c.insert("type", holder_set_to_nbt(set, "minecraft:damage_type")?);
    }
    c.put_float("base", reduction.base);
    c.put_float("factor", reduction.factor);
    Some(Tag::Compound(c))
}

fn damage_reduction_from_nbt(tag: &Tag) -> Option<DamageReduction> {
    let c = tag.as_compound()?;
    Some(DamageReduction {
        horizontal_blocking_angle: field_or(c, "horizontal_blocking_angle", 90.0, read_f32)?,
        damage_type: opt_field(c, "type", |t| holder_set_from_nbt(t, "minecraft:damage_type"))?,
        base: req(c, "base", read_f32)?,
        factor: req(c, "factor", read_f32)?,
    })
}

/// The `BlocksAttacks.damage_reductions` default (`BlocksAttacks`).
fn default_damage_reductions() -> Vec<DamageReduction> {
    vec![DamageReduction {
        horizontal_blocking_angle: 90.0,
        damage_type: None,
        base: 0.0,
        factor: 1.0,
    }]
}

/// `ItemDamageFunction.DEFAULT` (`BlocksAttacks`).
fn default_item_damage() -> ItemDamageFunction {
    ItemDamageFunction {
        threshold: 1.0,
        base: 0.0,
        factor: 1.0,
    }
}

// ---------------------------------------------------------------------------
// potion_contents, suspicious_stew_effects
// ---------------------------------------------------------------------------

/// `PotionContents.CODEC` (`world/item/alchemy/PotionContents`): `potion`,
/// `custom_color`, `custom_effects` (empty omitted), `custom_name`. Decode also
/// accepts a bare potion id (the `withAlternative` branch).
fn potion_contents_to_nbt(contents: &PotionContents) -> Option<Tag> {
    let mut c = Compound::new();
    if let Some(potion) = contents.potion {
        c.put_str("potion", registry_name("minecraft:potion", potion)?);
    }
    if let Some(color) = contents.custom_color {
        c.put_int("custom_color", color);
    }
    if !contents.custom_effects.is_empty() {
        c.insert("custom_effects", effect_list_to_nbt(&contents.custom_effects)?);
    }
    if let Some(name) = &contents.custom_name {
        c.put_str("custom_name", name.clone());
    }
    Some(Tag::Compound(c))
}

fn potion_contents_from_nbt(tag: &Tag) -> Option<PotionContents> {
    if let Tag::String(potion) = tag {
        return Some(PotionContents {
            potion: Some(registry_id("minecraft:potion", &full_name(potion))?),
            custom_color: None,
            custom_effects: Vec::new(),
            custom_name: None,
        });
    }
    let c = tag.as_compound()?;
    Some(PotionContents {
        potion: opt_field(c, "potion", |t| registry_id("minecraft:potion", &full_name(t.as_str()?)))?,
        custom_color: opt_field(c, "custom_color", int_of)?,
        custom_effects: field_or(c, "custom_effects", Vec::new(), effect_list_from_nbt)?,
        custom_name: opt_field(c, "custom_name", read_string)?,
    })
}

/// `SuspiciousStewEffects.CODEC` (`world/item/component/SuspiciousStewEffects`)
/// with `Entry.CODEC`: `{id, duration}`, `duration` (160) omitted.
fn stew_effects_to_nbt(effects: &[(i32, i32)]) -> Option<Tag> {
    let mut out = Vec::with_capacity(effects.len());
    for (effect, duration) in effects {
        let mut c = Compound::new();
        c.put_str("id", registry_name("minecraft:mob_effect", *effect)?);
        if *duration != STEW_DEFAULT_DURATION {
            c.put_int("duration", *duration);
        }
        out.push(Tag::Compound(c));
    }
    Some(list_tag(out))
}

fn stew_effects_from_nbt(tag: &Tag) -> Option<Vec<(i32, i32)>> {
    tag.as_list()?
        .iter()
        .map(|t| {
            let c = t.as_compound()?;
            let effect = registry_id("minecraft:mob_effect", &full_name(c.get_str("id")?))?;
            Some((effect, field_or(c, "duration", STEW_DEFAULT_DURATION, int_of)?))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// lodestone_tracker, map_decorations
// ---------------------------------------------------------------------------

/// `LodestoneTracker.CODEC` (`world/item/component/LodestoneTracker`):
/// `target` (optional `GlobalPos`) and `tracked` (true). `GlobalPos.MAP_CODEC`
/// (`core/GlobalPos`) stores `dimension` and `pos` (an int array
/// `[x, y, z]`).
fn lodestone_to_nbt(tracker: &LodestoneTracker) -> Option<Tag> {
    let mut c = Compound::new();
    if let Some(target) = &tracker.target {
        let mut g = Compound::new();
        g.put_str("dimension", target.dimension.to_string());
        g.insert("pos", Tag::IntArray(vec![target.pos.x, target.pos.y, target.pos.z]));
        c.insert("target", Tag::Compound(g));
    }
    if !tracker.tracked {
        c.put_bool("tracked", false);
    }
    Some(Tag::Compound(c))
}

fn lodestone_from_nbt(tag: &Tag) -> Option<LodestoneTracker> {
    let c = tag.as_compound()?;
    Some(LodestoneTracker {
        target: opt_field(c, "target", global_pos_from_nbt)?,
        tracked: field_or(c, "tracked", true, bool_of)?,
    })
}

fn global_pos_from_nbt(tag: &Tag) -> Option<GlobalPos> {
    let c = tag.as_compound()?;
    let dimension = req(c, "dimension", read_identifier)?;
    let pos = match c.get("pos")? {
        Tag::IntArray(v) if v.len() == 3 => BlockPos::new(v[0], v[1], v[2]),
        _ => return None,
    };
    Some(GlobalPos { dimension, pos })
}

/// `MapDecorations.CODEC` (`world/item/component/MapDecorations`): a map
/// of decoration key to `{type, x, z, rotation}`.
fn map_decorations_to_nbt(entries: &[(String, MapDecorationEntry)]) -> Option<Tag> {
    let mut map = Compound::new();
    for (key, entry) in entries {
        let mut e = Compound::new();
        e.put_str("type", registry_name("minecraft:map_decoration_type", entry.type_id)?);
        e.put_double("x", entry.x);
        e.put_double("z", entry.z);
        e.put_float("rotation", entry.rotation);
        map.insert(key.clone(), Tag::Compound(e));
    }
    Some(Tag::Compound(map))
}

fn map_decorations_from_nbt(tag: &Tag) -> Option<Vec<(String, MapDecorationEntry)>> {
    let c = tag.as_compound()?;
    c.iter()
        .map(|(key, value)| {
            let e = value.as_compound()?;
            let entry = MapDecorationEntry {
                type_id: registry_id("minecraft:map_decoration_type", &full_name(e.get_str("type")?))?,
                x: req(e, "x", read_f64)?,
                z: req(e, "z", read_f64)?,
                rotation: req(e, "rotation", read_f32)?,
            };
            Some((key.to_string(), entry))
        })
        .collect()
}
