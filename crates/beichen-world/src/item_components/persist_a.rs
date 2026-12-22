//! Persistent codecs of group A: text, identity and appearance components
//! (`DataComponents`, 26.3). Each arm cites the vanilla `CODEC` it
//! mirrors. Names are bare (`minecraft:` stripped); a name outside this group
//! returns `None` so [`super::component_to_nbt`] can try group B.

use mc_nbt::{Compound, Tag};
use mc_protocol::item::{
    component_id, ArmorTrim, CustomModelData, DataComponent, Filterable, FireworkExplosion, Fireworks, InlineTrim,
    GameProfile, ItemStackTemplate, PartialProfile, PlayerSkinPatch, ProfileOrPartial, ProfileProperty,
    RegistryHolder, ResolvableProfile, WritableBookContent, WrittenBookContent,
};
use mc_protocol::text::{nbt_to_uuid, uuid_to_nbt, Text};
use mc_protocol::Identifier;

use super::{
    bool_field, bool_of, component_name, dye_id, dye_name, full_name, int_field, int_of, list_of, list_tag,
    synced_id, synced_name, template_from_nbt, template_to_nbt,
};

/// `Rarity` serialized names in idMapper order (`Rarity.CODEC` =
/// `StringRepresentable.fromValues`, `Rarity`).
const RARITY_NAMES: [&str; 4] = ["common", "uncommon", "rare", "epic"];

/// `FireworkExplosion.Shape` serialized names in idMapper order
/// (`FireworkExplosion`, `Shape.CODEC`).
const SHAPE_NAMES: [&str; 5] = ["small_ball", "large_ball", "star", "creeper", "burst"];

/// `PotDecorations` side keys in record order (`PotDecorations`).
const POT_SIDES: [&str; 4] = ["back", "left", "right", "front"];

/// Encode group-A component `name`. `None` when the name is not in this group,
/// the variant does not match it, or vanilla does not persist it
/// (`map_post_processing`, `additional_trade_cost`, `creative_slot_lock` have
/// no `persistent` codec, `DataComponents`).
pub(super) fn to_nbt(name: &str, comp: &DataComponent) -> Option<Tag> {
    Some(match (name, comp) {
        // `ComponentSerialization.CODEC` (`DataComponents`).
        ("custom_name" | "item_name", DataComponent::Component(text)) => text.to_nbt(),
        // `ItemLore.CODEC` = `ComponentSerialization.CODEC.sizeLimitedListOf(256)`
        // (`DataComponents`).
        ("lore", DataComponent::Lore(lines)) => list_tag(lines.iter().map(Text::to_nbt).collect()),
        // `CustomData.CODEC` (`DataComponents`): the compound itself.
        ("custom_data", DataComponent::Nbt(tag @ Tag::Compound(_))) => tag.clone(),
        // `ResolvableProfile.CODEC` (`DataComponents`).
        ("profile", DataComponent::Profile(profile)) => Tag::Compound(profile_to_nbt(profile)),
        // `Rarity.CODEC` (`DataComponents`).
        ("rarity", DataComponent::Rarity(id)) => Tag::String(RARITY_NAMES.get(usize::try_from(*id).ok()?)?.to_string()),
        // `CustomModelData.CODEC` (`DataComponents`).
        ("custom_model_data", DataComponent::CustomModelData(data)) => Tag::Compound(custom_model_data_to_nbt(data)),
        // `TooltipDisplay.CODEC` (26.4: adds `split_lines`, default `true`).
        ("tooltip_display", DataComponent::TooltipDisplay { split_lines, hide_tooltip, hidden_components }) => {
            Tag::Compound(tooltip_display_to_nbt(*split_lines, *hide_tooltip, hidden_components))
        }
        // `DyedItemColor.CODEC` = `RGB_COLOR_CODEC`, which encodes as a bare int (`DataComponents`).
        ("dyed_color", DataComponent::DyedColor(rgb)) => Tag::Int(*rgb),
        // `DyeColor.CODEC` (`DataComponents`).
        ("dye", DataComponent::Dye(id)) => Tag::String(dye_name(*id)?.to_string()),
        ("base_color", DataComponent::BaseColor(id)) => Tag::String(dye_name(*id)?.to_string()),
        // `BannerPatternLayers.CODEC` (`BannerPatternLayers`): `{pattern, color}` per layer.
        ("banner_patterns", DataComponent::BannerPatterns(layers)) => {
            let mut list = Vec::with_capacity(layers.len());
            for (pattern, color) in layers {
                let mut layer = Compound::new();
                layer.insert("pattern", Tag::String(synced_name("minecraft:banner_pattern", *pattern)?.to_string()));
                layer.insert("color", Tag::String(dye_name(*color)?.to_string()));
                list.push(Tag::Compound(layer));
            }
            list_tag(list)
        }
        // `ArmorTrim.CODEC` (`ArmorTrim`): `{material, pattern}`, each a registry name or the direct
        // value (`RegistryCodecs.holder`).
        ("trim", DataComponent::ArmorTrim(trim)) => {
            let inline = trim.inline.as_deref();
            let mut c = Compound::new();
            c.insert(
                "material",
                if trim.material.holder_id == 0 {
                    super::persist_b::trim_material_to_nbt(inline?.material.as_ref()?)?
                } else {
                    Tag::String(synced_name("minecraft:trim_material", trim.material.entry_id())?.to_string())
                },
            );
            c.insert(
                "pattern",
                if trim.pattern.holder_id == 0 {
                    super::persist_b::trim_pattern_to_nbt(inline?.pattern.as_ref()?)?
                } else {
                    Tag::String(synced_name("minecraft:trim_pattern", trim.pattern.entry_id())?.to_string())
                },
            );
            Tag::Compound(c)
        }
        // `PotDecorations.CODEC` (`PotDecorations`): optional back/left/right/front templates.
        ("pot_decorations", DataComponent::PotDecorations(sides)) => {
            let mut c = Compound::new();
            for (key, side) in POT_SIDES.iter().zip(sides.iter()) {
                if let Some(template) = side {
                    c.insert(*key, Tag::Compound(template_to_nbt(template)));
                }
            }
            Tag::Compound(c)
        }
        // `Fireworks.CODEC` (`Fireworks`).
        ("fireworks", DataComponent::Fireworks(fireworks)) => Tag::Compound(fireworks_to_nbt(fireworks)?),
        // `FireworkExplosion.CODEC` (`FireworkExplosion`).
        ("firework_explosion", DataComponent::FireworkExplosion(explosion)) => {
            Tag::Compound(explosion_to_nbt(explosion)?)
        }
        // `WrittenBookContent.CODEC` (`WrittenBookContent`).
        ("written_book_content", DataComponent::WrittenBookContent(book)) => {
            Tag::Compound(written_book_to_nbt(book))
        }
        // `WritableBookContent.CODEC` (`WritableBookContent`).
        ("writable_book_content", DataComponent::WritableBookContent(book)) => {
            Tag::Compound(writable_book_to_nbt(book))
        }
        // `ItemEnchantments.CODEC` (`ItemEnchantments`): a flat map of enchantment id → level.
        ("enchantments" | "stored_enchantments", DataComponent::Enchantments(levels)) => {
            let reg = mc_rules::enchant::active_registry();
            let mut c = Compound::new();
            for (id, level) in levels {
                c.insert(reg.name_of(*id)?.to_string(), Tag::Int(*level));
            }
            Tag::Compound(c)
        }
        // `Codec.BOOL` (`DataComponents`).
        ("enchantment_glint_override", DataComponent::Bool(on)) => Tag::Byte(*on as i8),
        // `Codec.INT`-based value codecs (`DataComponents`).
        (
            "max_stack_size" | "max_damage" | "damage" | "repair_cost" | "ominous_bottle_amplifier",
            DataComponent::Int(value),
        ) => Tag::Int(*value),
        // `MapId.CODEC` is `Codec.INT.xmap(MapId::new, MapId::id)`
        // (`MapId`): the disk shape stays a bare Int, the typed value does not.
        ("map_id", DataComponent::MapId(value)) => Tag::Int(*value),
        // `minimum_attack_charge` (`DataComponents`) and `potion_duration_scale`.
        ("minimum_attack_charge" | "potion_duration_scale", DataComponent::Float(value)) => Tag::Float(*value),
        // `Unit.CODEC` (`DataComponents`): an empty compound.
        ("unbreakable" | "glider", DataComponent::Unit) => Tag::Compound(Compound::new()),
        // `Identifier.CODEC` (`DataComponents`).
        ("item_model" | "tooltip_style" | "note_block_sound", DataComponent::Identifier(id)) => {
            Tag::String(id.to_string())
        }
        // `InstrumentComponent.CODEC` (`DataComponents`): the instrument holder id.
        ("instrument", DataComponent::Instrument(id)) => {
            Tag::String(synced_name("minecraft:instrument", *id)?.to_string())
        }
        _ => return None,
    })
}

/// Decode group-A component `name`. `None` when the name is not in this group
/// or the value does not satisfy its codec.
pub(super) fn from_nbt(name: &str, tag: &Tag) -> Option<DataComponent> {
    Some(match name {
        "custom_name" | "item_name" => DataComponent::Component(Box::new(Text::from_nbt(tag).ok()?)),
        "lore" => {
            let lines = list_of(Some(tag), |t| Text::from_nbt(t).ok())?;
            if lines.len() > 256 {
                return None;
            }
            DataComponent::Lore(lines)
        }
        // `CustomData.CODEC` is `CompoundTag.CODEC`: a compound only.
        "custom_data" => match tag {
            Tag::Compound(_) => DataComponent::Nbt(tag.clone()),
            _ => return None,
        },
        "profile" => DataComponent::Profile(profile_from_nbt(tag)?),
        "rarity" => DataComponent::Rarity(RARITY_NAMES.iter().position(|n| Some(*n) == tag.as_str())? as i32),
        "custom_model_data" => DataComponent::CustomModelData(custom_model_data_from_nbt(tag.as_compound()?)?),
        "tooltip_display" => {
            let c = tag.as_compound()?;
            let split_lines = match c.get("split_lines") {
                Some(t) => bool_of(t)?,
                None => true,
            };
            let hide_tooltip = bool_field(c, "hide_tooltip")?;
            let hidden_components =
                list_of(c.get("hidden_components"), |t| component_id(&full_name(t.as_str()?)))?;
            DataComponent::TooltipDisplay { split_lines, hide_tooltip, hidden_components }
        }
        "dyed_color" => DataComponent::DyedColor(rgb_from_nbt(tag)?),
        "dye" => DataComponent::Dye(dye_id(tag.as_str()?)?),
        "base_color" => DataComponent::BaseColor(dye_id(tag.as_str()?)?),
        "banner_patterns" => DataComponent::BannerPatterns(list_of(Some(tag), |t| -> Option<(i32, i32)> {
            let layer = t.as_compound()?;
            let pattern = synced_id("minecraft:banner_pattern", &full_name(layer.get_str("pattern")?))?;
            let color = dye_id(layer.get_str("color")?)?;
            Some((pattern, color))
        })?),
        "trim" => {
            let c = tag.as_compound()?;
            let mut inline = InlineTrim::default();
            let material = match c.get("material")? {
                Tag::String(name) => {
                    RegistryHolder::for_entry(synced_id("minecraft:trim_material", &full_name(name))?)
                }
                direct @ Tag::Compound(_) => {
                    inline.material = Some(super::persist_b::trim_material_from_nbt(direct)?);
                    RegistryHolder { holder_id: 0 }
                }
                _ => return None,
            };
            let pattern = match c.get("pattern")? {
                Tag::String(name) => RegistryHolder::for_entry(synced_id("minecraft:trim_pattern", &full_name(name))?),
                direct @ Tag::Compound(_) => {
                    inline.pattern = Some(super::persist_b::trim_pattern_from_nbt(direct)?);
                    RegistryHolder { holder_id: 0 }
                }
                _ => return None,
            };
            let inline = (inline.material.is_some() || inline.pattern.is_some()).then(|| Box::new(inline));
            DataComponent::ArmorTrim(ArmorTrim { material, pattern, inline })
        }
        "pot_decorations" => {
            let c = tag.as_compound()?;
            let mut sides: [Option<ItemStackTemplate>; 4] = [None, None, None, None];
            for (side, key) in sides.iter_mut().zip(POT_SIDES) {
                if let Some(value) = c.get(key) {
                    *side = Some(template_from_nbt(value)?);
                }
            }
            DataComponent::PotDecorations(sides)
        }
        "fireworks" => DataComponent::Fireworks(fireworks_from_nbt(tag.as_compound()?)?),
        "firework_explosion" => DataComponent::FireworkExplosion(explosion_from_nbt(tag)?),
        "written_book_content" => DataComponent::WrittenBookContent(written_book_from_nbt(tag.as_compound()?)?),
        "writable_book_content" => {
            DataComponent::WritableBookContent(writable_book_from_nbt(tag.as_compound()?)?)
        }
        "enchantments" | "stored_enchantments" => {
            DataComponent::Enchantments(enchantments_from_nbt(tag.as_compound()?)?)
        }
        "enchantment_glint_override" => DataComponent::Bool(bool_of(tag)?),
        // `ExtraCodecs.intRange(1, 99)` (`DataComponents`).
        "max_stack_size" => DataComponent::Int(int_in(tag, 1, 99)?),
        // `ExtraCodecs.POSITIVE_INT` (`DataComponents`).
        "max_damage" => DataComponent::Int(int_in(tag, 1, i32::MAX)?),
        // `ExtraCodecs.NON_NEGATIVE_INT` (`DataComponents`).
        "damage" | "repair_cost" => DataComponent::Int(int_in(tag, 0, i32::MAX)?),
        // `OminousBottleAmplifier.CODEC` = `intRange(0, 4)` (`OminousBottleAmplifier`).
        "ominous_bottle_amplifier" => DataComponent::Int(int_in(tag, 0, 4)?),
        // `MapId.CODEC` (`MapId`) also reads B5/B6.1's bare Int tag.
        "map_id" => DataComponent::MapId(int_of(tag)?),
        // `ExtraCodecs.floatRange(0.0F, 1.0F)` (`DataComponents`).
        "minimum_attack_charge" => DataComponent::Float(float_in(tag, 0.0, 1.0)?),
        // `ExtraCodecs.NON_NEGATIVE_FLOAT` (`DataComponents`).
        "potion_duration_scale" => DataComponent::Float(float_in(tag, 0.0, f32::MAX)?),
        "unbreakable" | "glider" => DataComponent::Unit,
        "item_model" | "tooltip_style" | "note_block_sound" => {
            DataComponent::Identifier(tag.as_str()?.parse::<Identifier>().ok()?)
        }
        "instrument" => DataComponent::Instrument(synced_id("minecraft:instrument", &full_name(tag.as_str()?))?),
        _ => return None,
    })
}

/// `ResolvableProfile.CODEC` (`ResolvableProfile`): a bare player
/// name (the `createUnresolved` alternative), or the `FULL_CODEC` map of the
/// stored profile (`id`, `name`, `properties`, written when both id and name
/// are present) or the partial one, plus the skin patch (`PlayerSkin.Patch
/// .MAP_CODEC`: `texture`, `cape`, `elytra`, `model`).
fn profile_to_nbt(profile: &ResolvableProfile) -> Compound {
    let mut c = Compound::new();
    let (name, id, properties) = match &profile.profile {
        ProfileOrPartial::Full(gp) => (Some(gp.name.as_str()), Some(gp.uuid), gp.properties.as_slice()),
        ProfileOrPartial::Partial(p) => (p.name.as_deref(), p.id, p.properties.as_slice()),
    };
    if let Some(name) = name {
        c.insert("name", Tag::String(name.to_string()));
    }
    if let Some(id) = id {
        c.insert("id", uuid_to_nbt(id));
    }
    if !properties.is_empty() {
        c.insert("properties", properties_to_nbt(properties));
    }
    let skin = &profile.skin_patch;
    if let Some(texture) = &skin.body {
        c.insert("texture", Tag::String(texture.to_string()));
    }
    if let Some(texture) = &skin.cape {
        c.insert("cape", Tag::String(texture.to_string()));
    }
    if let Some(texture) = &skin.elytra {
        c.insert("elytra", Tag::String(texture.to_string()));
    }
    if let Some(slim) = skin.model_slim {
        c.insert("model", Tag::String(String::from(if slim { "slim" } else { "wide" })));
    }
    c
}

/// Inverse of [`profile_to_nbt`]. A stored profile needs both `id` and `name`
/// (`STORED_GAME_PROFILE` is tried first, `ResolvableProfile`).
fn profile_from_nbt(tag: &Tag) -> Option<ResolvableProfile> {
    if let Tag::String(name) = tag {
        return Some(ResolvableProfile::named(name));
    }
    let c = tag.as_compound()?;
    let name = c.get_str("name").map(str::to_string);
    let id = c.get("id").and_then(|t| nbt_to_uuid(t));
    let properties = properties_from_nbt(c.get("properties"))?;
    let profile = match (name, id) {
        (Some(name), Some(uuid)) => ProfileOrPartial::Full(GameProfile { uuid, name, properties }),
        (name, id) => ProfileOrPartial::Partial(PartialProfile { name, id, properties }),
    };
    let model_slim = match c.get("model") {
        None => None,
        Some(Tag::String(model)) => match model.as_str() {
            "slim" => Some(true),
            "wide" => Some(false),
            _ => return None,
        },
        Some(_) => return None,
    };
    Some(ResolvableProfile {
        profile,
        skin_patch: PlayerSkinPatch {
            body: optional_identifier(c, "texture")?,
            cape: optional_identifier(c, "cape")?,
            elytra: optional_identifier(c, "elytra")?,
            model_slim,
        },
    })
}

/// `Codec.mapEither(...)` properties (`ExtraCodecs.PROPERTY_MAP`,
/// `ExtraCodecs`): the list of `{name, value, signature?}` that
/// vanilla writes, or the map form `{name: [value, ...]}`, at most 16 entries.
fn properties_from_nbt(tag: Option<&Tag>) -> Option<Vec<ProfileProperty>> {
    let properties = match tag {
        None => return Some(Vec::new()),
        Some(Tag::List(list)) => list
            .iter()
            .map(|entry| -> Option<ProfileProperty> {
                let c = entry.as_compound()?;
                Some(ProfileProperty {
                    name: c.get_str("name")?.to_string(),
                    value: c.get_str("value")?.to_string(),
                    signature: c.get_str("signature").map(str::to_string),
                })
            })
            .collect::<Option<Vec<_>>>()?,
        Some(Tag::Compound(map)) => {
            let mut out = Vec::new();
            for (name, values) in map.iter() {
                let Tag::List(values) = values else { return None };
                for value in values.iter() {
                    let Tag::String(value) = value else { return None };
                    out.push(ProfileProperty { name: name.to_string(), value: value.clone(), signature: None });
                }
            }
            out
        }
        Some(_) => return None,
    };
    (properties.len() <= 16).then_some(properties)
}

fn properties_to_nbt(properties: &[ProfileProperty]) -> Tag {
    list_tag(
        properties
            .iter()
            .map(|p| {
                let mut c = Compound::new();
                c.insert("name", Tag::String(p.name.clone()));
                c.insert("value", Tag::String(p.value.clone()));
                if let Some(signature) = &p.signature {
                    c.insert("signature", Tag::String(signature.clone()));
                }
                Tag::Compound(c)
            })
            .collect(),
    )
}

/// `PlayerSkin.Patch` texture key: absent is `None`, present must be an identifier.
fn optional_identifier(c: &Compound, key: &str) -> Option<Option<Identifier>> {
    match c.get(key) {
        None => Some(None),
        Some(Tag::String(s)) => Some(Some(s.parse::<Identifier>().ok()?)),
        Some(_) => None,
    }
}

/// `CustomModelData.CODEC` (`CustomModelData`): four optional lists
/// (`floats`, `flags`, `strings`, `colors`), each omitted when empty.
fn custom_model_data_to_nbt(data: &CustomModelData) -> Compound {
    let mut c = Compound::new();
    if !data.floats.is_empty() {
        c.insert("floats", list_tag(data.floats.iter().map(|f| Tag::Float(*f)).collect()));
    }
    if !data.flags.is_empty() {
        c.insert("flags", list_tag(data.flags.iter().map(|f| Tag::Byte(*f as i8)).collect()));
    }
    if !data.strings.is_empty() {
        c.insert("strings", list_tag(data.strings.iter().map(|s| Tag::String(s.clone())).collect()));
    }
    if !data.colors.is_empty() {
        c.insert("colors", list_tag(data.colors.iter().map(|v| Tag::Int(*v)).collect()));
    }
    c
}

fn custom_model_data_from_nbt(c: &Compound) -> Option<CustomModelData> {
    Some(CustomModelData {
        floats: list_of(c.get("floats"), |t| Some(t.as_f64()? as f32))?,
        flags: list_of(c.get("flags"), bool_of)?,
        strings: list_of(c.get("strings"), |t| Some(t.as_str()?.to_string()))?,
        colors: list_of(c.get("colors"), rgb_from_nbt)?,
    })
}

/// `TooltipDisplay.CODEC` (26.4): `split_lines` (default true), `hide_tooltip`
/// (default false) and `hidden_components` (component names, default empty).
fn tooltip_display_to_nbt(split_lines: bool, hide_tooltip: bool, hidden: &[i32]) -> Compound {
    let mut c = Compound::new();
    if !split_lines {
        c.insert("split_lines", Tag::Byte(0));
    }
    if hide_tooltip {
        c.insert("hide_tooltip", Tag::Byte(1));
    }
    let names: Vec<Tag> = hidden
        .iter()
        .filter_map(|id| component_name(*id))
        .map(|name| Tag::String(format!("minecraft:{name}")))
        .collect();
    if !names.is_empty() {
        c.insert("hidden_components", list_tag(names));
    }
    c
}

/// `ExtraCodecs.RGB_COLOR_CODEC` (`ExtraCodecs`): a bare int, or
/// `[r, g, b]` floats (`ARGB.colorFromFloat(1.0F, …)`, each channel
/// `Mth.floor(v * 255.0F) & 0xFF`, `ARGB`).
fn rgb_from_nbt(tag: &Tag) -> Option<i32> {
    let Tag::List(list) = tag else { return int_of(tag) };
    if list.len() != 3 {
        return None;
    }
    let channel = |t: &Tag| -> Option<i32> { Some(((t.as_f64()? as f32 * 255.0).floor() as i32) & 0xFF) };
    let r = channel(list.get(0)?)?;
    let g = channel(list.get(1)?)?;
    let b = channel(list.get(2)?)?;
    Some((0xFFi32 << 24) | (r << 16) | (g << 8) | b)
}

/// `Fireworks.CODEC` (`Fireworks`): `flight_duration`
/// (`ExtraCodecs.UNSIGNED_BYTE`, `ExtraCodecs`, default 0) and `explosions`
/// (`sizeLimitedListOf(256)`, default empty). The unsigned byte is written as the signed
/// byte of its low 8 bits (`integer.byteValue()`) and a value above 255 is an encode error.
fn fireworks_to_nbt(fireworks: &Fireworks) -> Option<Compound> {
    let mut c = Compound::new();
    if fireworks.flight_duration > 255 {
        return None;
    }
    if fireworks.flight_duration != 0 {
        c.put_byte("flight_duration", fireworks.flight_duration as i8);
    }
    if !fireworks.explosions.is_empty() {
        let mut list = Vec::with_capacity(fireworks.explosions.len());
        for explosion in &fireworks.explosions {
            list.push(Tag::Compound(explosion_to_nbt(explosion)?));
        }
        c.insert("explosions", list_tag(list));
    }
    Some(c)
}

/// `UNSIGNED_BYTE` decode: `Codec.BYTE` takes the number with `Number.byteValue()` (`NbtOps.getNumberValue`),
/// and `UnsignedBytes::toInt` reads the byte unsigned (`ExtraCodecs`). Integral tags keep their
/// low 8 bits; a float or double is cast to `int` first, truncating toward zero and saturating (`(byte) d`),
/// so `-1.5d` is 255 and `300.9d` is 44. The `Byte(-56)` written for 200 reads back as 200.
fn fireworks_from_nbt(c: &Compound) -> Option<Fireworks> {
    let flight_duration = match c.get("flight_duration") {
        None => 0,
        Some(Tag::Byte(v)) => i32::from(*v as u8),
        Some(Tag::Short(v)) => i32::from(*v as u8),
        Some(Tag::Int(v)) => i32::from(*v as u8),
        Some(Tag::Long(v)) => i32::from(*v as u8),
        Some(Tag::Float(v)) => i32::from((*v as i32) as u8),
        Some(Tag::Double(v)) => i32::from((*v as i32) as u8),
        Some(_) => return None,
    };
    let explosions = list_of(c.get("explosions"), explosion_from_nbt)?;
    if explosions.len() > 256 {
        return None;
    }
    Some(Fireworks { flight_duration, explosions })
}

/// `FireworkExplosion.CODEC` (`FireworkExplosion`): `shape` required,
/// `colors` and `fade_colors` (default empty), `has_trail` and `has_twinkle`
/// (default false).
fn explosion_to_nbt(explosion: &FireworkExplosion) -> Option<Compound> {
    let mut c = Compound::new();
    let shape = SHAPE_NAMES.get(usize::try_from(explosion.shape).ok()?)?;
    c.insert("shape", Tag::String(shape.to_string()));
    if !explosion.colors.is_empty() {
        c.insert("colors", int_list_tag(&explosion.colors));
    }
    if !explosion.fade_colors.is_empty() {
        c.insert("fade_colors", int_list_tag(&explosion.fade_colors));
    }
    if explosion.has_trail {
        c.insert("has_trail", Tag::Byte(1));
    }
    if explosion.has_twinkle {
        c.insert("has_twinkle", Tag::Byte(1));
    }
    Some(c)
}

fn int_array_or_list(tag: Option<&Tag>) -> Option<Vec<i32>> {
    match tag {
        None => Some(Vec::new()),
        Some(Tag::IntArray(v)) => Some(v.clone()),
        Some(Tag::List(list)) => list.iter().map(int_of).collect(),
        Some(_) => None,
    }
}

fn explosion_from_nbt(tag: &Tag) -> Option<FireworkExplosion> {
    let c = tag.as_compound()?;
    let shape_name = c.get_str("shape")?;
    let shape = SHAPE_NAMES.iter().position(|s| *s == shape_name)? as i32;
    Some(FireworkExplosion {
        shape,
        colors: int_array_or_list(c.get("colors"))?,
        fade_colors: int_array_or_list(c.get("fade_colors"))?,
        has_trail: bool_field(c, "has_trail")?,
        has_twinkle: bool_field(c, "has_twinkle")?,
    })
}

/// `WrittenBookContent.CODEC` (`WrittenBookContent`): `title` and
/// `author` required; `generation` (0..=3, default 0), `pages` (default empty)
/// and `resolved` (default false) are omitted at their defaults.
fn written_book_to_nbt(book: &WrittenBookContent) -> Compound {
    let mut c = Compound::new();
    c.insert("title", filterable_to_nbt(&book.title, |s| Tag::String(s.clone())));
    c.insert("author", Tag::String(book.author.clone()));
    if book.generation != 0 {
        c.put_int("generation", book.generation);
    }
    if !book.pages.is_empty() {
        c.insert("pages", list_tag(book.pages.iter().map(|p| filterable_to_nbt(p, Text::to_nbt)).collect()));
    }
    if book.resolved {
        c.insert("resolved", Tag::Byte(1));
    }
    c
}

fn written_book_from_nbt(c: &Compound) -> Option<WrittenBookContent> {
    // `Codec.string(0, 32)` title budget (`WrittenBookContent`), counted in characters.
    let title = filterable_from_nbt(c.get("title")?, |t| bounded_str(t, 32))?;
    let author = c.get_str("author")?.to_string();
    let generation = int_field(c, "generation", 0)?;
    if !(0..=3).contains(&generation) {
        return None;
    }
    let pages = list_of(c.get("pages"), |t| filterable_from_nbt(t, |v| Text::from_nbt(v).ok()))?;
    Some(WrittenBookContent { title, author, generation, pages, resolved: bool_field(c, "resolved")? })
}

/// `WritableBookContent.CODEC` (`WritableBookContent`): `pages`,
/// at most 100 `Filterable` strings, default empty.
fn writable_book_to_nbt(book: &WritableBookContent) -> Compound {
    let mut c = Compound::new();
    if !book.pages.is_empty() {
        c.insert(
            "pages",
            list_tag(book.pages.iter().map(|p| filterable_to_nbt(p, |s| Tag::String(s.clone()))).collect()),
        );
    }
    c
}

fn writable_book_from_nbt(c: &Compound) -> Option<WritableBookContent> {
    // `Codec.string(0, 1024)` per page (`WritableBookContent`).
    let pages = list_of(c.get("pages"), |t| filterable_from_nbt(t, |v| bounded_str(v, 1024)))?;
    if pages.len() > 100 {
        return None;
    }
    Some(WritableBookContent { pages })
}

/// `ItemEnchantments.CODEC` (`ItemEnchantments`): a flat map of
/// enchantment id → level, `intRange(1, 255)`.
fn enchantments_from_nbt(c: &Compound) -> Option<Vec<(i32, i32)>> {
    let reg = mc_rules::enchant::active_registry();
    let mut out = Vec::with_capacity(c.len());
    for (name, level) in c.iter() {
        let id = reg.id_of(&full_name(name))?;
        let level = int_of(level)?;
        if !(1..=255).contains(&level) {
            return None;
        }
        out.push((id, level));
    }
    Some(out)
}

/// `Filterable.codec(valueCodec)` on disk (`Filterable`): the full
/// record `{raw, filtered?}`, which vanilla writes.
fn filterable_to_nbt<T>(value: &Filterable<T>, encode: impl Fn(&T) -> Tag) -> Tag {
    let mut c = Compound::new();
    c.insert("raw", encode(&value.raw));
    if let Some(filtered) = &value.filtered {
        c.insert("filtered", encode(filtered));
    }
    Tag::Compound(c)
}

/// `Filterable.codec(inner)` on disk (`Filterable`):
/// `Codec.withAlternative(full, inner)` — either the full record
/// `{raw: <value>, filtered?: <value>}` (what vanilla writes) or a bare value.
/// Treating the record itself as the value put `{raw: …}` on the wire as the
/// page component, which every client fails to decode (`set_equipment` kick).
fn filterable_from_nbt<T>(tag: &Tag, value: impl Fn(&Tag) -> Option<T>) -> Option<Filterable<T>> {
    if let Tag::Compound(record) = tag {
        if let Some(raw) = record.get("raw") {
            return Some(Filterable { raw: value(raw)?, filtered: record.get("filtered").and_then(&value) });
        }
    }
    value(tag).map(Filterable::raw)
}

/// A number in `lo..=hi`.
fn int_in(tag: &Tag, lo: i32, hi: i32) -> Option<i32> {
    int_of(tag).filter(|v| (lo..=hi).contains(v))
}

/// A float in `lo..=hi`.
fn float_in(tag: &Tag, lo: f32, hi: f32) -> Option<f32> {
    let v = tag.as_f64()? as f32;
    (lo..=hi).contains(&v).then_some(v)
}

/// A string of at most `max` characters (`Codec.string(0, max)`, counted in characters as vanilla does).
fn bounded_str(tag: &Tag, max: usize) -> Option<String> {
    let s = tag.as_str()?;
    (s.chars().count() <= max).then(|| s.to_string())
}

fn int_list_tag(values: &[i32]) -> Tag {
    list_tag(values.iter().map(|v| Tag::Int(*v)).collect())
}
