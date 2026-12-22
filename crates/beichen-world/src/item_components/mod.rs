//! Persistent data-component codec (`DataComponentPatch.CODEC`, 26.3) for item
//! NBT. Every stack the server saves (inventories, ender chests, container
//! block entities, item entities, mob equipment) goes through here, so a
//! component survives a relog, a chunk unload or a restart.
//!
//! Vanilla writes each component whose `DataComponentType` has a
//! `persistent(CODEC)` as `minecraft:<name>: <value>`, and each removed one as
//! `!minecraft:<name>: {}` (`DataComponentPatch.CODEC`, `DataComponentPatch
//!  Java`). Components without a persistent codec are network-only and never
//! reach disk (`creative_slot_lock`, `additional_trade_cost`,
//! `map_post_processing`). The codecs are split by group: `persist_a` (text,
//! identity and appearance) and `persist_b` (behaviour and containers). This
//! module dispatches by name and owns the shapes both groups share: the patch,
//! the `ItemStackTemplate` map and the scalar and list readers and writers.

mod persist_a;
mod persist_b;

use mc_data::item::Item;
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStackTemplate};

/// Encode component `name` (bare, without `minecraft:`) as its persistent
/// codec writes it. `None` for a name outside both groups, a value that does
/// not match the name, or a component vanilla never persists.
pub fn component_to_nbt(name: &str, comp: &DataComponent) -> Option<Tag> {
    persist_a::to_nbt(name, comp).or_else(|| persist_b::to_nbt(name, comp))
}

/// Decode component `name` (bare name) from its persistent NBT. `None` for a
/// name outside both groups or a value its codec rejects.
pub fn component_from_nbt(name: &str, tag: &Tag) -> Option<DataComponent> {
    persist_a::from_nbt(name, tag).or_else(|| persist_b::from_nbt(name, tag))
}

/// Give `mc-loot` this codec for `set_components` values it does not model from JSON (`mc-loot` sits below this
/// crate, so the codec cannot be called directly). The server installs it once at startup; later calls do nothing.
pub fn install_loot_component_decoder() {
    mc_loot::set_component_decoder(component_from_nbt);
}

/// `DataComponentPatch.CODEC` encode: every persistent added component under
/// `minecraft:<name>`, then each removed component as `!minecraft:<name>: {}`,
/// then the opaque components [`patch_from_nbt`] could not read, verbatim. A
/// typed entry wins over an opaque one with the same key.
pub fn patch_to_nbt(patch: &DataComponentPatch) -> Compound {
    let mut out = Compound::new();
    for (id, comp) in patch.added() {
        let Some(name) = component_name(*id) else { continue };
        if let Some(tag) = component_to_nbt(name, comp) {
            out.insert(format!("minecraft:{name}"), tag);
        }
    }
    for id in patch.removed() {
        if let Some(name) = component_name(*id) {
            out.insert(format!("!minecraft:{name}"), Tag::Compound(Compound::new()));
        }
    }
    for (key, tag) in patch.opaque() {
        if !out.contains_key(key) {
            out.insert(key.clone(), tag.clone());
        }
    }
    out
}

/// `DataComponentPatch.CODEC` decode, lossless. Vanilla rejects the whole stack
/// when one component fails to decode (`ItemStack.CODEC`); the port keeps every
/// key it cannot read (an unknown component id, a value the typed codec
/// rejects, a removal marker for an unknown id) as an opaque raw entry on the
/// patch ([`DataComponentPatch::opaque`]), and [`patch_to_nbt`] writes it back.
/// Nothing allocates when every component decodes.
pub fn patch_from_nbt(comps: &Compound) -> DataComponentPatch {
    let mut patch = DataComponentPatch::default();
    for (key, tag) in comps.iter() {
        if let Some(removed) = key.strip_prefix('!') {
            if !patch.remove_named(&full_name(removed)) {
                patch.push_opaque(key.to_string(), tag.clone());
            }
            continue;
        }
        let name = key.strip_prefix("minecraft:").unwrap_or(key);
        match component_from_nbt(name, tag) {
            Some(value) if mc_protocol::item::component_id(name).is_some() => {
                patch.set_named(name, value);
            }
            _ => patch.push_opaque(key.to_string(), tag.clone()),
        }
    }
    patch
}

/// `ItemStackTemplate.MAP_CODEC` encode (`ItemStackTemplate`):
/// `{id, count?, components?}`. `count` is omitted at its default 1 and
/// `components` when the patch is empty (`optionalFieldOf` omits defaults).
pub fn template_to_nbt(t: &ItemStackTemplate) -> Compound {
    let mut c = Compound::new();
    c.insert("id", Tag::String(Item(t.item as u16).name().to_string()));
    if t.count != 1 {
        c.put_int("count", t.count);
    }
    let comps = patch_to_nbt(&t.patch);
    if !comps.is_empty() {
        c.insert("components", Tag::Compound(comps));
    }
    c
}

/// `ItemStackTemplate.CODEC` decode (`Codec.withAlternative(MAP_CODEC,
/// Item.CODEC)`): the map form, or a bare item id meaning count 1 with no
/// components. A component the codec cannot read rides along as an opaque
/// entry of the template's patch.
pub fn template_from_nbt(tag: &Tag) -> Option<ItemStackTemplate> {
    if let Tag::String(id) = tag {
        return Some(ItemStackTemplate { item: item_id(id)?, count: 1, patch: DataComponentPatch::default() });
    }
    let c = tag.as_compound()?;
    let item = item_id(c.get_str("id")?)?;
    let count = int_field(c, "count", 1)?;
    if !(1..=99).contains(&count) {
        return None;
    }
    let patch = match c.get_compound("components") {
        Some(comps) => patch_from_nbt(comps),
        None => DataComponentPatch::default(),
    };
    Some(ItemStackTemplate { item, count, patch })
}

/// Raw `minecraft:item` protocol id of an item name.
fn item_id(name: &str) -> Option<i32> {
    Item::from_name(&full_name(name)).map(|item| item.0 as i32)
}

/// Bare name of a `minecraft:data_component_type` registry id.
fn component_name(id: i32) -> Option<&'static str> {
    let full = mc_data::registry::entry_name("minecraft:data_component_type", id)?;
    Some(full.strip_prefix("minecraft:").unwrap_or(full))
}

/// `minecraft:`-qualified registry key; a bare name gets the default namespace.
fn full_name(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

/// Entry name of a synced registry id (`RegistryDataLoader.SYNCHRONIZED_REGISTRIES`,
/// `RegistryDataLoader`): the inverse of [`synced_id`].
fn synced_name(registry: &str, id: i32) -> Option<&'static str> {
    if id < 0 {
        return None;
    }
    mc_data::synced::ALL
        .iter()
        .find(|r| r.name == registry)?
        .entries
        .get(id as usize)
        .copied()
}

/// Entry id of a synced registry key.
fn synced_id(registry: &str, name: &str) -> Option<i32> {
    mc_data::synced::entry_id(registry, name).map(i32::from)
}

/// A numeric tag as an integer. `Codec.INT` reads any numeric tag, and the
/// disk and `/give` readers have always taken numbers through `as_f64`.
fn int_of(tag: &Tag) -> Option<i32> {
    tag.as_f64().map(|v| v as i32)
}

/// `Codec.BOOL` on disk: a byte (or any numeric tag), non-zero is true.
fn bool_of(tag: &Tag) -> Option<bool> {
    tag.as_f64().map(|v| v != 0.0)
}

/// An integer field with a default when absent (`optionalFieldOf`).
fn int_field(c: &Compound, key: &str, default: i32) -> Option<i32> {
    match c.get(key) {
        None => Some(default),
        Some(t) => int_of(t),
    }
}

/// A bool field defaulting to false (`optionalFieldOf(name, false)`).
fn bool_field(c: &Compound, key: &str) -> Option<bool> {
    match c.get(key) {
        None => Some(false),
        Some(t) => bool_of(t),
    }
}

/// `listOf` reader: an absent field is the empty list, a non-list is
/// rejected, and one element the codec rejects rejects the whole list.
fn list_of<T>(tag: Option<&Tag>, element: impl Fn(&Tag) -> Option<T>) -> Option<Vec<T>> {
    match tag {
        None => Some(Vec::new()),
        Some(Tag::List(list)) => list.iter().map(element).collect(),
        Some(_) => None,
    }
}

/// `ListTag` writer for a list of already-encoded elements.
fn list_tag(items: Vec<Tag>) -> Tag {
    Tag::List(List::from_vec(items))
}

/// `DyeColor` serialized names in idMapper order (`DyeColor`,
/// `DyeColor.CODEC` = `StringRepresentable.fromEnum`).
const DYE_NAMES: [&str; 16] = [
    "white",
    "orange",
    "magenta",
    "light_blue",
    "yellow",
    "lime",
    "pink",
    "gray",
    "light_gray",
    "cyan",
    "purple",
    "blue",
    "brown",
    "green",
    "red",
    "black",
];

/// `DyeColor` serialized name of an idMapper id.
fn dye_name(id: i32) -> Option<&'static str> {
    DYE_NAMES.get(usize::try_from(id).ok()?).copied()
}

/// `DyeColor` idMapper id of a serialized name.
fn dye_id(name: &str) -> Option<i32> {
    DYE_NAMES.iter().position(|n| *n == name).map(|i| i as i32)
}
