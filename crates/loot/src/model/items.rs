//! The loot functions that write item data, parsed from their vanilla codecs
//! (`world/level/storage/loot/functions/* Java`), and the `ListOperation` they share.
//! Evaluation lives in `eval/items.rs`.

use super::*;
use mc_protocol::item::EquipmentSlotGroup;
use mc_protocol::Identifier;
use crate::eval::EntityRole;
use mc_nbt::path::NbtPath;

/// `ListOperation` (`functions/ListOperation`): how a function combines the list it writes
/// with the list already on the item. The JSON `mode` picks the variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListOp {
    /// `replace_all`: the replacement is the whole list.
    ReplaceAll,
    /// `replace_section`: the replacement takes `size` items (default: its own length) from `offset`.
    ReplaceSection { offset: usize, size: Option<usize> },
    /// `insert`: the replacement goes in before `offset`.
    Insert { offset: usize },
    /// `append`: the replacement goes after the existing items.
    Append,
}

impl ListOp {
    /// `ListOperation.apply(original, replacement, maxSize)`. An operation that would overflow
    /// `max_size`, or whose offset is past the end, keeps the original list (vanilla logs the
    /// error and returns `original`).
    pub fn apply<T: Clone>(&self, original: Vec<T>, replacement: &[T], max_size: usize) -> Vec<T> {
        let n = original.len();
        match *self {
            ListOp::ReplaceAll => replacement.to_vec(),
            ListOp::Append => {
                if n + replacement.len() > max_size {
                    original
                } else {
                    original.into_iter().chain(replacement.iter().cloned()).collect()
                }
            }
            ListOp::Insert { offset } => {
                if offset > n || n + replacement.len() > max_size {
                    original
                } else {
                    let mut out = Vec::with_capacity(n + replacement.len());
                    out.extend(original[..offset].iter().cloned());
                    out.extend(replacement.iter().cloned());
                    out.extend(original[offset..].iter().cloned());
                    out
                }
            }
            ListOp::ReplaceSection { offset, size } => {
                if offset > n {
                    return original;
                }
                let resume = offset + size.unwrap_or(replacement.len());
                let mut out = Vec::with_capacity(n + replacement.len());
                out.extend(original[..offset].iter().cloned());
                out.extend(replacement.iter().cloned());
                if resume < n {
                    out.extend(original[resume..].iter().cloned());
                }
                if out.len() > max_size {
                    original
                } else {
                    out
                }
            }
        }
    }
}

/// `ListOperation.codec(maxSize)`: the `mode` key selects the variant, and the variant's own
/// fields sit beside it in the same object.
pub(super) fn parse_list_op(v: &Value, max: usize) -> P<ListOp> {
    Ok(match req_str(v, "mode")? {
        "replace_all" => ListOp::ReplaceAll,
        "append" => ListOp::Append,
        "insert" => ListOp::Insert { offset: opt_usize(v, "offset")? },
        "replace_section" => {
            let size = match v.get("size") {
                None | Some(Value::Null) => None,
                Some(_) => Some(opt_usize(v, "size")?),
            };
            if let Some(size) = size {
                if size > max {
                    return err(format!("size value too large: {size}, max size is {max}"));
                }
            }
            ListOp::ReplaceSection { offset: opt_usize(v, "offset")?, size }
        }
        other => return err(format!("unknown list operation mode `{other}`")),
    })
}

/// `ListOperation.StandAlone.codec(elementCodec, maxSize)`: `values` plus the list operation.
fn parse_standalone<T>(v: &Value, max: usize, element: impl Fn(&Value) -> P<T>) -> P<(Vec<T>, ListOp)> {
    let values = req_arr(v, "values")?.iter().map(&element).collect::<P<Vec<T>>>()?;
    if values.len() > max {
        return err(format!("list of {} values exceeds the maximum of {max}", values.len()));
    }
    Ok((values, parse_list_op(v, max)?))
}

/// A non-negative integer field, 0 when absent.
fn opt_usize(v: &Value, key: &str) -> P<usize> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(n) => match n.as_u64() {
            Some(n) => usize::try_from(n).or_else(|_| err(format!("`{key}` is too large"))),
            None => err(format!("`{key}` must be a non-negative integer")),
        },
    }
}

/// The plain registry id of `name` in `registry`, from the full registry or the synced subset.
fn registry_entry(registry: &str, name: &str) -> P<i32> {
    let full = ns(name);
    match mc_data::registry::protocol_id(registry, &full) {
        Some(id) => Ok(id),
        None => match mc_data::synced::entry_id(registry, &full) {
            Some(id) => Ok(i32::from(id)),
            None => err(format!("unknown {registry} entry `{full}`")),
        },
    }
}

/// `Identifier` from a `minecraft:`-qualified id string.
fn identifier(name: &str) -> P<Identifier> {
    match ns(name).parse::<Identifier>() {
        Ok(id) => Ok(id),
        Err(_) => err(format!("bad identifier `{name}`")),
    }
}

/// `FireworkExplosion.Shape.CODEC`: the shape by its serialized name (ids 0-4, `FireworkExplosion`).
fn firework_shape(name: &str) -> P<i32> {
    Ok(match name {
        "small_ball" => 0,
        "large_ball" => 1,
        "star" => 2,
        "creeper" => 3,
        "burst" => 4,
        other => return err(format!("unknown firework shape `{other}`")),
    })
}

/// `FireworkExplosion.COLOR_LIST_CODEC`: a list of packed RGB ints.
fn color_list(v: &Value) -> P<Vec<i32>> {
    match v.as_array() {
        Some(list) => list
            .iter()
            .map(|c| match c.as_i64() {
                Some(c) => Ok(c as i32),
                None => err("firework colors must be integers"),
            })
            .collect(),
        None => err("firework colors must be a list"),
    }
}

/// `EquipmentSlotGroup.CODEC`, by its serialized name.
fn slot_group(name: &str) -> P<EquipmentSlotGroup> {
    Ok(match name {
        "any" => EquipmentSlotGroup::Any,
        "mainhand" => EquipmentSlotGroup::MainHand,
        "offhand" => EquipmentSlotGroup::OffHand,
        "hand" => EquipmentSlotGroup::Hand,
        "feet" => EquipmentSlotGroup::Feet,
        "legs" => EquipmentSlotGroup::Legs,
        "chest" => EquipmentSlotGroup::Chest,
        "head" => EquipmentSlotGroup::Head,
        "armor" => EquipmentSlotGroup::Armor,
        "body" => EquipmentSlotGroup::Body,
        other => return err(format!("unknown equipment slot group `{other}`")),
    })
}

/// `AttributeModifier.Operation.CODEC`, by its serialized name (ids 0-2).
fn attribute_operation(name: &str) -> P<i32> {
    Ok(match name {
        "add_value" => 0,
        "add_multiplied_base" => 1,
        "add_multiplied_total" => 2,
        other => return err(format!("unknown attribute operation `{other}`")),
    })
}

/// `Filterable.codec`: a plain string, or `{raw, filtered}` (the filtered copy is kept as given).
fn filterable_string(v: &Value) -> P<(String, Option<String>)> {
    match v {
        Value::String(s) => Ok((s.clone(), None)),
        Value::Object(_) => {
            let raw = req_str(v, "raw")?.to_owned();
            let filtered = opt_str(v, "filtered")?.map(str::to_owned);
            Ok((raw, filtered))
        }
        _ => err("a book title must be a string or {raw, filtered}"),
    }
}

/// `FireworkExplosion.CODEC` as a `set_fireworks` entry: `shape` is required.
fn firework_spec(v: &Value) -> P<FireworkSpec> {
    Ok(FireworkSpec {
        shape: firework_shape(req_str(v, "shape")?)?,
        colors: match v.get("colors") {
            None => Vec::new(),
            Some(c) => color_list(c)?,
        },
        fade_colors: match v.get("fade_colors") {
            None => Vec::new(),
            Some(c) => color_list(c)?,
        },
        trail: opt_bool(v, "has_trail", false)?,
        twinkle: opt_bool(v, "has_twinkle", false)?,
    })
}

/// `SetAttributesFunction.Modifier.CODEC`: `slot` is one group or a non-empty list of groups.
fn attribute_spec(v: &Value) -> P<AttributeSpec> {
    let slots = match req(v, "slot")? {
        Value::String(s) => vec![slot_group(s)?],
        Value::Array(list) if !list.is_empty() => list
            .iter()
            .map(|s| match s.as_str() {
                Some(s) => slot_group(s),
                None => err("attribute slots must be strings"),
            })
            .collect::<P<Vec<_>>>()?,
        _ => return err("attribute `slot` must be a group name or a non-empty list of them"),
    };
    Ok(AttributeSpec {
        id: identifier(req_str(v, "id")?)?,
        attribute: registry_entry("minecraft:attribute", req_str(v, "attribute")?)?,
        operation: attribute_operation(req_str(v, "operation")?)?,
        amount: parse_number_provider(req(v, "amount")?)?,
        slots,
    })
}

/// `BannerPatternLayers.CODEC` entry: `{pattern, color}`.
fn banner_layer(v: &Value) -> P<(i32, i32)> {
    let color = req_str(v, "color")?;
    let color = match dye_color_id(color) {
        Some(c) => c,
        None => return err(format!("unknown dye color `{color}`")),
    };
    Ok((registry_entry("minecraft:banner_pattern", req_str(v, "pattern")?)?, color))
}

/// A `set_custom_model_data` color: an RGB number, a `#rrggbb` string, or a number provider.
fn model_color(v: &Value) -> P<NumberProvider> {
    match v {
        Value::String(s) => match s.strip_prefix('#').and_then(|h| i32::from_str_radix(h, 16).ok()) {
            Some(rgb) => Ok(NumberProvider::Constant(rgb as f32)),
            None => err(format!("bad color `{s}`")),
        },
        _ => parse_number_provider(v),
    }
}

/// Parse the item-writing function `name` (a `minecraft:` id or its bare form) from `v`. `None`
/// when `name` is not one of them.
pub(super) fn parse(name: &str, v: &Value, conditions: Vec<LootCondition>) -> Option<P<LootFunction>> {
    let name = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match name {
        "set_item" => set_item(v, conditions),
        "set_custom_data" => set_custom_data(v, conditions),
        "set_custom_model_data" => set_custom_model_data(v, conditions),
        "toggle_tooltips" => toggle_tooltips(v, conditions),
        "discard" => Ok(LootFunction::Discard { conditions }),
        "set_book_cover" => set_book_cover(v, conditions),
        "set_written_book_pages" => set_written_book_pages(v, conditions),
        "set_writable_book_pages" => set_writable_book_pages(v, conditions),
        "set_lore" => set_lore(v, conditions),
        "set_attributes" => set_attributes(v, conditions),
        "set_fireworks" => set_fireworks(v, conditions),
        "set_firework_explosion" => set_firework_explosion(v, conditions),
        "set_banner_pattern" => set_banner_pattern(v, conditions),
        "set_random_dyes" => set_random_dyes(v, conditions),
        "set_random_potion" => set_random_potion(v, conditions),
        "sequence" => sequence(v, conditions),
        "filtered" => filtered(v, conditions),
        "reference" => reference(v, conditions),
        "copy_name" => copy_name(v, conditions),
        "fill_player_head" => fill_player_head(v, conditions),
        "set_loot_table" => set_loot_table(v, conditions),
        "copy_custom_data" => copy_custom_data(v, conditions),
        "set_contents" => set_contents(v, conditions),
        "modify_contents" => modify_contents(v, conditions),
        _ => return None,
    })
}

fn reference(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    Ok(LootFunction::Reference { conditions, name: ns(req_str(v, "name")?) })
}

fn set_item(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let name = ns(req_str(v, "item")?);
    match mc_data::item::Item::from_name(&name) {
        Some(item) => Ok(LootFunction::SetItem { conditions, item }),
        None => err(format!("unknown item `{name}`")),
    }
}

fn set_custom_data(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    // `TagParser.LENIENT_CODEC`: the tag is an SNBT string.
    match mc_nbt::snbt::parse_compound(req_str(v, "tag")?) {
        Ok(tag) => Ok(LootFunction::SetCustomData { conditions, tag }),
        Err(e) => err(format!("bad custom data tag: {e}")),
    }
}

fn set_custom_model_data(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let floats = match v.get("floats") {
        None => None,
        Some(o) => Some(parse_standalone(o, 2147483647, parse_number_provider)?),
    };
    let flags = match v.get("flags") {
        None => None,
        Some(o) => Some(parse_standalone(o, 2147483647, |b| match b.as_bool() {
            Some(b) => Ok(b),
            None => err("custom model flags must be booleans"),
        })?),
    };
    let strings = match v.get("strings") {
        None => None,
        Some(o) => Some(parse_standalone(o, 2147483647, |s| match s.as_str() {
            Some(s) => Ok(s.to_owned()),
            None => err("custom model strings must be strings"),
        })?),
    };
    let colors = match v.get("colors") {
        None => None,
        Some(o) => Some(parse_standalone(o, 2147483647, model_color)?),
    };
    Ok(LootFunction::SetCustomModelData { conditions, floats, flags, strings, colors })
}

fn toggle_tooltips(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let toggles = match req(v, "toggles")?.as_object() {
        Some(map) => map,
        None => return err("`toggles` must be an object"),
    };
    let mut out = Vec::with_capacity(toggles.len());
    for (name, shown) in toggles {
        let name = ns(name);
        if mc_protocol::item::component_id(&name).is_none() {
            return err(format!("unknown data component `{name}`"));
        }
        match shown.as_bool() {
            Some(shown) => out.push((name, shown)),
            None => return err("toggle values must be booleans"),
        }
    }
    Ok(LootFunction::ToggleTooltips { conditions, toggles: out })
}

fn set_book_cover(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let title = match v.get("title") {
        None | Some(Value::Null) => None,
        Some(t) => Some(filterable_string(t)?),
    };
    let author = opt_str(v, "author")?.map(str::to_owned);
    let generation = match v.get("generation") {
        None | Some(Value::Null) => None,
        Some(_) => {
            let g = opt_i32(v, "generation", 0)?;
            if !(0..=3).contains(&g) {
                return err(format!("generation must be 0..=3, got {g}"));
            }
            Some(g)
        }
    };
    Ok(LootFunction::SetBookCover { conditions, title, author, generation })
}

fn set_written_book_pages(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let pages = req_arr(v, "pages")?.iter().map(parse_text_component).collect::<P<Vec<Text>>>()?;
    let op = parse_list_op(v, 2147483647)?;
    Ok(LootFunction::SetWrittenBookPages { conditions, pages, op })
}

fn set_writable_book_pages(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let pages = req_arr(v, "pages")?
        .iter()
        .map(|p| match p.as_str() {
            Some(s) => Ok(s.to_owned()),
            None => err("writable book pages must be strings"),
        })
        .collect::<P<Vec<String>>>()?;
    let op = parse_list_op(v, 100)?;
    Ok(LootFunction::SetWritableBookPages { conditions, pages, op })
}

fn set_lore(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    if v.get("entity").is_some_and(|e| !e.is_null()) {
        // `SetLoreFunction.resolutionContext`: the entity selector resolution needs a command
        // source, which the loot evaluator does not carry.
        return err("set_lore `entity` name resolution is not supported");
    }
    let lore = req_arr(v, "lore")?.iter().map(parse_text_component).collect::<P<Vec<Text>>>()?;
    if lore.len() > 256 {
        return err(format!("lore has {} lines, maximum is 256", lore.len()));
    }
    let op = parse_list_op(v, 256)?;
    Ok(LootFunction::SetLore { conditions, lore, op })
}

fn set_attributes(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let modifiers = req_arr(v, "modifiers")?.iter().map(attribute_spec).collect::<P<Vec<AttributeSpec>>>()?;
    let replace = opt_bool(v, "replace", true)?;
    Ok(LootFunction::SetAttributes { conditions, modifiers, replace })
}

fn set_fireworks(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let explosions = match v.get("explosions") {
        None => None,
        Some(o) => Some(parse_standalone(o, 256, firework_spec)?),
    };
    let flight_duration = match v.get("flight_duration") {
        None | Some(Value::Null) => None,
        Some(_) => {
            let d = opt_i32(v, "flight_duration", 0)?;
            if !(0..=255).contains(&d) {
                return err(format!("flight_duration must be 0..=255, got {d}"));
            }
            Some(d)
        }
    };
    Ok(LootFunction::SetFireworks { conditions, explosions, flight_duration })
}

fn set_firework_explosion(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    Ok(LootFunction::SetFireworkExplosion {
        conditions,
        shape: match opt_str(v, "shape")? {
            Some(s) => Some(firework_shape(s)?),
            None => None,
        },
        colors: match v.get("colors") {
            None => None,
            Some(c) => Some(color_list(c)?),
        },
        fade_colors: match v.get("fade_colors") {
            None => None,
            Some(c) => Some(color_list(c)?),
        },
        trail: match v.get("trail") {
            None => None,
            Some(_) => Some(opt_bool(v, "trail", false)?),
        },
        twinkle: match v.get("twinkle") {
            None => None,
            Some(_) => Some(opt_bool(v, "twinkle", false)?),
        },
    })
}

fn set_banner_pattern(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let patterns = req_arr(v, "patterns")?.iter().map(banner_layer).collect::<P<Vec<(i32, i32)>>>()?;
    let append = req_bool(v, "append")?;
    Ok(LootFunction::SetBannerPattern { conditions, patterns, append })
}

fn set_random_dyes(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    Ok(LootFunction::SetRandomDyes { conditions, number_of_dyes: parse_number_provider(req(v, "number_of_dyes")?)? })
}

fn set_random_potion(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let options = match v.get("options") {
        None | Some(Value::Null) => None,
        Some(o) => Some(parse_item_set(o)?),
    };
    Ok(LootFunction::SetRandomPotion { conditions, options })
}

fn sequence(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let functions = req_arr(v, "functions")?.iter().map(parse_function).collect::<P<Vec<LootFunction>>>()?;
    Ok(LootFunction::Sequence { conditions, functions })
}

fn filtered(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let filter = parse_item_predicate(req(v, "item_filter")?)?;
    let on_pass = match v.get("on_pass") {
        None | Some(Value::Null) => None,
        Some(f) => Some(Box::new(parse_function(f)?)),
    };
    let on_fail = match v.get("on_fail") {
        None | Some(Value::Null) => None,
        Some(f) => Some(Box::new(parse_function(f)?)),
    };
    Ok(LootFunction::Filtered { conditions, filter, on_pass, on_fail })
}

/// One `FireworkExplosion` of a `set_fireworks` list.
#[derive(Debug)]
pub struct FireworkSpec {
    pub shape: i32,
    pub colors: Vec<i32>,
    pub fade_colors: Vec<i32>,
    pub trail: bool,
    pub twinkle: bool,
}

/// One `SetAttributesFunction.Modifier`: the attribute modifier to add, its slot group(s) (one is
/// picked at random per application) and its amount.
#[derive(Debug)]
pub struct AttributeSpec {
    pub id: Identifier,
    pub attribute: i32,
    pub operation: i32,
    pub amount: NumberProvider,
    pub slots: Vec<EquipmentSlotGroup>,
}

/// `CopyNameFunction.NameSource`: an entity role, or the block entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameSource {
    Entity(EntityRole),
    BlockEntity,
}

/// An entity role by its `LootContext.EntityTarget` name.
fn entity_role(name: &str) -> P<EntityRole> {
    match name {
        "this" => Ok(EntityRole::This),
        "killer" => Ok(EntityRole::Killer),
        "killer_player" => Ok(EntityRole::KillerPlayer),
        "direct_killer" => Ok(EntityRole::DirectKiller),
        other => err(format!("unknown entity target `{other}`")),
    }
}

fn copy_name(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let source = match req_str(v, "source")? {
        "block_entity" => NameSource::BlockEntity,
        // `NameSource.CODEC` has no direct killer.
        "direct_killer" => return err("copy_name source `direct_killer` is not a name source"),
        other => NameSource::Entity(entity_role(other)?),
    };
    Ok(LootFunction::CopyName { conditions, source })
}

fn fill_player_head(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    Ok(LootFunction::FillPlayerHead { conditions, entity: entity_role(req_str(v, "entity")?)? })
}

/// `SetContainerLootTable.MAP_CODEC` (`SetContainerLootTable`): `loot_table_id` and an
/// optional `seed`. 26.3 dropped the block-entity `type` field and renamed `name`;
/// 26.2's (and this crate's fixtures') `name` + `type` are still accepted.
fn set_loot_table(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let name = ns(match opt_str(v, "loot_table_id")? {
        Some(id) => id,
        None => req_str(v, "name")?,
    });
    let table = match name.parse::<mc_protocol::Identifier>() {
        Ok(id) => id,
        Err(_) => return err(format!("bad loot table id `{name}`")),
    };
    let seed = match v.get("seed") {
        None | Some(Value::Null) => 0,
        Some(s) => match s.as_i64() {
            Some(s) => s,
            None => return err("seed must be an integer"),
        },
    };
    // 26.3 has no `type` field; when a 26.2-shaped file carries one it must still resolve.
    if let Some(ty) = opt_str(v, "type")? {
        registry_entry("minecraft:block_entity_type", ty)?;
    }
    Ok(LootFunction::SetContainerLootTable { conditions, table, seed })
}

/// `CopyCustomDataFunction.NbtProvider`: a context entity's save NBT, or the block entity's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NbtSource {
    Entity(EntityRole),
    BlockEntity,
}

/// `CopyCustomDataFunction.MergeStrategy`: how a matched value lands at its target path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStrategy {
    /// `replace`: the last match replaces the target.
    Replace,
    /// `append`: every match is added to the target list.
    Append,
    /// `merge`: matched compounds are deep-merged into the target compound.
    Merge,
}

/// `CopyCustomDataFunction.CopyOperation`: the `source` path's matches go to the `target` path.
#[derive(Debug, Clone, PartialEq)]
pub struct CopyOp {
    pub source: NbtPath,
    pub target: NbtPath,
    pub merge: MergeStrategy,
}

/// `CopyCustomDataFunction.MAP_CODEC`: `source` (a context name or `block_entity`) and `ops`.
/// Storage sources are not supported: the loot context carries no command storage.
fn copy_custom_data(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let source = match req(v, "source")?.as_str() {
        Some("block_entity") => NbtSource::BlockEntity,
        Some(name) => NbtSource::Entity(entity_role(name)?),
        None => return err("copy_custom_data `source` must be a context name (storage is not supported)"),
    };
    let ops = req_arr(v, "ops")?.iter().map(copy_op).collect::<P<Vec<CopyOp>>>()?;
    Ok(LootFunction::CopyCustomData { conditions, source, ops })
}

/// `CopyCustomDataFunction.CopyOperation.CODEC`: the `source` and `target` NBT paths and the `op`.
fn copy_op(v: &Value) -> P<CopyOp> {
    let path = |key: &str| -> P<NbtPath> {
        let raw = req_str(v, key)?;
        NbtPath::of(raw).or_else(|e| err(format!("bad NBT path `{raw}` in `{key}`: {e}")))
    };
    let merge = match req_str(v, "op")? {
        "replace" => MergeStrategy::Replace,
        "append" => MergeStrategy::Append,
        "merge" => MergeStrategy::Merge,
        other => return err(format!("unknown copy_custom_data op `{other}`")),
    };
    Ok(CopyOp { source: path("source")?, target: path("target")?, merge })
}

/// `ContainerComponentManipulators.CODEC` (`ContainerComponentManipulators`): a
/// `minecraft:data_component_type` id, resolved against `ALL_MANIPULATORS`. Any other id is
/// vanilla's `"No items in component"`.
pub(super) fn container_kind(v: &Value) -> P<ContainerKind> {
    let name = ns(req_str(v, "component")?);
    Ok(match name.as_str() {
        "minecraft:container" => ContainerKind::Container,
        "minecraft:bundle_contents" => ContainerKind::BundleContents,
        "minecraft:charged_projectiles" => ContainerKind::ChargedProjectiles,
        _ => return err(format!("no items in component `{name}`")),
    })
}

/// `SetContainerContents.MAP_CODEC`: `component` plus `entries` (`LootPoolEntries.CODEC` list).
fn set_contents(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let kind = container_kind(v)?;
    let entries = req_arr(v, "entries")?
        .iter()
        .map(parse_entry)
        .collect::<P<Vec<Entry>>>()?;
    Ok(LootFunction::SetContents { conditions, kind, entries })
}

/// `ModifyContainerContents.MAP_CODEC`: `component` plus one `modifier` function.
fn modify_contents(v: &Value, conditions: Vec<LootCondition>) -> P<LootFunction> {
    let kind = container_kind(v)?;
    let modifier = Box::new(parse_function(req(v, "modifier")?)?);
    Ok(LootFunction::ModifyContents { conditions, kind, modifier })
}
