//! `ItemPredicate.test` and the 26.3 data-component predicates with fields (`core/component/predicates`).
//! The model and codecs are in `model::item_predicates`; this module matches them against a stack.
//!
//! Each component predicate reads the stack's effective component (`DataComponentGetter.get`: the
//! patch, else the item default). A missing component fails a `SingleComponentItemPredicate`
//! (`SingleComponentItemPredicate`), and a `DataComponentPredicate` that reads with
//! `getOrDefault` supplies the default (`CustomDataPredicate`'s `CustomData.EMPTY`).

use mc_data::item::Item;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{
    AttributeModifierEntry, DataComponent, FireworkExplosion, ItemStack, ItemStackTemplate,
};
use mc_protocol::text::Text;
use mc_protocol::{Decode, VarInt};

use super::{effective_component, enchantment_pairs, enchantment_subpred, has_effective_component};
use crate::model::{
    AttributeModifierPredicate, CollectionPredicate, ComponentPredicate, FireworkPredicate, ItemPredicate, ItemSet,
};

/// `ItemPredicate.test` (`ItemPredicate`): `items`, then `count`, then the
/// `DataComponentMatchers` (`DataComponentMatchers.test`: the exact map, then every partial predicate).
pub(super) fn item_matches(p: &ItemPredicate, stack: &ItemStack) -> bool {
    if let Some(items) = &p.items {
        if !holder_matches_id(items, "minecraft:item", i32::from(stack.item.0), Some(stack.item.name())) {
            return false;
        }
    }
    if !p.count.matches(stack.count) {
        return false;
    }
    for (name, want) in &p.components {
        if effective_component(stack, name).as_ref() != Some(want) {
            return false;
        }
    }
    p.predicates.iter().all(|cp| component_matches(stack, cp))
}

/// One partial component predicate against the stack (`DataComponentPredicate.matches`).
fn component_matches(stack: &ItemStack, cp: &ComponentPredicate) -> bool {
    match cp {
        ComponentPredicate::Present(name) => has_effective_component(stack, name),
        ComponentPredicate::Damage { durability, damage } => {
            // `DamagePredicate.matches` (`DamagePredicate`): no `damage` is a fail.
            let Some(DataComponent::Int(dmg)) = effective_component(stack, "damage") else { return false };
            let max = match effective_component(stack, "max_damage") {
                Some(DataComponent::Int(m)) => m,
                _ => 0,
            };
            durability.matches(max - dmg) && damage.matches(dmg)
        }
        ComponentPredicate::Enchantments(preds) => enchantments_match(stack, "minecraft:enchantments", preds),
        ComponentPredicate::StoredEnchantments(preds) => enchantments_match(stack, "minecraft:stored_enchantments", preds),
        ComponentPredicate::Potions { potions } => {
            // `PotionsPredicate.matches` without effects (`PotionsPredicate`).
            let Some(DataComponent::PotionContents(pc)) = effective_component(stack, "potion_contents") else {
                return false;
            };
            match potions {
                None => true,
                Some(set) => pc.potion.is_some_and(|id| holder_matches_id(set, "minecraft:potion", id, None)),
            }
        }
        ComponentPredicate::CustomData(expected) => {
            // `CustomDataPredicate.matches` → `NbtPredicate.matches` → `CustomData.matchedBy`
            // (`NbtUtils.compareNbt(expected, actual, true)`), `CustomData.EMPTY` when absent.
            let actual = match effective_component(stack, "custom_data") {
                Some(DataComponent::Nbt(t)) => t,
                _ => Tag::Compound(Compound::new()),
            };
            mc_nbt::compare::compare_nbt(expected, Some(&actual))
        }
        ComponentPredicate::Container(coll) => {
            // `ContainerPredicate.matches` over `nonEmptyItems` (`ContainerPredicate`).
            let Some(DataComponent::ContainerContents(slots)) = effective_component(stack, "container") else {
                return false;
            };
            let items: Vec<ItemStack> = slots.iter().flatten().map(template_stack).collect();
            coll.as_ref().is_none_or(|c| collection_matches(c, &items, &|p, s| item_matches(p, s)))
        }
        ComponentPredicate::BundleContents(coll) => {
            // `BundlePredicate.matches` over `items()` (`BundlePredicate`).
            let Some(DataComponent::ItemStackTemplates(list)) = effective_component(stack, "bundle_contents") else {
                return false;
            };
            let items: Vec<ItemStack> = list.iter().map(template_stack).collect();
            coll.as_ref().is_none_or(|c| collection_matches(c, &items, &|p, s| item_matches(p, s)))
        }
        ComponentPredicate::FireworkExplosion(fp) => match effective_component(stack, "firework_explosion") {
            Some(DataComponent::FireworkExplosion(fe)) => firework_matches(fp, &fe),
            _ => false,
        },
        ComponentPredicate::Fireworks { explosions, flight_duration } => match effective_component(stack, "fireworks") {
            Some(DataComponent::Fireworks(f)) => {
                // `FireworksPredicate.matches` (`FireworksPredicate`).
                explosions
                    .as_ref()
                    .is_none_or(|c| collection_matches(c, &f.explosions, &|p, e| firework_matches(p, e)))
                    && flight_duration.matches(f.flight_duration)
            }
            _ => false,
        },
        ComponentPredicate::WritableBook(pages) => match effective_component(stack, "writable_book_content") {
            Some(DataComponent::WritableBookContent(w)) => {
                let raw: Vec<String> = w.pages.iter().map(|p| p.raw.clone()).collect();
                pages.as_ref().is_none_or(|c| collection_matches(c, &raw, &|p, s| p == s))
            }
            _ => false,
        },
        ComponentPredicate::WrittenBook { pages, author, title, generation, resolved } => {
            match effective_component(stack, "written_book_content") {
                Some(DataComponent::WrittenBookContent(w)) => {
                    // `WrittenBookPredicate.matches` (`WrittenBookPredicate`).
                    if author.as_ref().is_some_and(|a| *a != w.author) {
                        return false;
                    }
                    if title.as_ref().is_some_and(|t| *t != w.title.raw) {
                        return false;
                    }
                    if !generation.matches(w.generation) {
                        return false;
                    }
                    if resolved.is_some_and(|r| r != w.resolved) {
                        return false;
                    }
                    let raw: Vec<Text> = w.pages.iter().map(|p| p.raw.clone()).collect();
                    pages.as_ref().is_none_or(|c| collection_matches(c, &raw, &|p, s| p == s))
                }
                _ => false,
            }
        }
        ComponentPredicate::AttributeModifiers(coll) => match effective_component(stack, "attribute_modifiers") {
            Some(DataComponent::AttributeModifiers(entries)) => {
                coll.as_ref().is_none_or(|c| collection_matches(c, &entries, &|p, e| attribute_entry_matches(p, e)))
            }
            _ => false,
        },
        ComponentPredicate::Trim { material, pattern } => match effective_component(stack, "trim") {
            Some(DataComponent::ArmorTrim(t)) => {
                // `TrimPredicate.matches` (`TrimPredicate`): `HolderSet.contains(holder)`.
                material
                    .as_ref()
                    .is_none_or(|m| holder_matches_id(m, "minecraft:trim_material", t.material.holder_id - 1, None))
                    && pattern
                        .as_ref()
                        .is_none_or(|p| holder_matches_id(p, "minecraft:trim_pattern", t.pattern.holder_id - 1, None))
            }
            _ => false,
        },
        ComponentPredicate::JukeboxPlayable(song) => match song {
            // `JukeboxPlayablePredicate.matches` with no `song` is true once the component is present.
            None => has_effective_component(stack, "minecraft:jukebox_playable"),
            Some(set) => match holder_of(stack, "jukebox_playable", "") {
                Some(h) => holder_ref_matches(set, "minecraft:jukebox_song", &h),
                None => false,
            },
        },
        ComponentPredicate::VillagerVariant(set) => match holder_of(stack, "villager/variant", "") {
            Some(h) => holder_ref_matches(set, "minecraft:villager_type", &h),
            None => false,
        },
    }
}

/// `EnchantmentsPredicate.matches` (`EnchantmentsPredicate`): the component must be
/// present, and every entry must hold.
fn enchantments_match(stack: &ItemStack, component: &str, preds: &[crate::model::EnchantmentSubPredicate]) -> bool {
    if !has_effective_component(stack, component) {
        return false;
    }
    let applied = enchantment_pairs(stack, component);
    preds.iter().all(|p| enchantment_subpred(p, &applied))
}

/// `FireworkExplosionPredicate.FireworkPredicate.test` (`FireworkExplosionPredicate`).
fn firework_matches(p: &FireworkPredicate, fe: &FireworkExplosion) -> bool {
    if p.shape.is_some_and(|s| s != fe.shape) {
        return false;
    }
    if p.twinkle.is_some_and(|t| t != fe.has_twinkle) {
        return false;
    }
    !p.trail.is_some_and(|t| t != fe.has_trail)
}

/// `AttributeModifiersPredicate.EntryPredicate.test` (`AttributeModifiersPredicate`).
fn attribute_entry_matches(p: &AttributeModifierPredicate, e: &AttributeModifierEntry) -> bool {
    if let Some(set) = &p.attribute {
        if !holder_matches_id(set, "minecraft:attribute", e.attribute, None) {
            return false;
        }
    }
    if p.id.as_ref().is_some_and(|id| *id != e.modifier_id.to_string()) {
        return false;
    }
    if !p.amount.matches(e.amount) {
        return false;
    }
    if p.operation.is_some_and(|o| o != e.operation) {
        return false;
    }
    !p.slot.is_some_and(|s| s != e.slot.to_id())
}

/// `CollectionPredicate.test` (`CollectionPredicate`) with the element predicates of
/// `CollectionContentsPredicate` (each predicate matches some element) and `CollectionCountsPredicate`
/// (each entry's matching-element count lies in its bounds), then the element count bound.
fn collection_matches<T, P>(c: &CollectionPredicate<P>, values: &[T], test: &dyn Fn(&P, &T) -> bool) -> bool {
    if !c.contains.iter().all(|p| values.iter().any(|v| test(p, v))) {
        return false;
    }
    let counts_ok = c
        .counts
        .iter()
        .all(|(p, bounds)| bounds.matches(values.iter().filter(|v| test(p, v)).count() as i32));
    counts_ok && c.size.as_ref().is_none_or(|s| s.matches(values.len() as i32))
}

/// A stack from a `ItemStackTemplate` (`ItemStackTemplate.create`).
fn template_stack(t: &ItemStackTemplate) -> ItemStack {
    ItemStack {
        item: Item(t.item.clamp(0, u16::MAX as i32) as u16),
        count: t.count,
        patch: t.patch.clone(),
    }
}

/// A holder read from a component: a protocol id, or a name (a default component's SNBT).
enum HolderRef {
    Id(i32),
    Name(String),
}

/// The holder a holder-valued component carries. A patch value is the wire form: `holderRegistry`
/// writes `id + 1` (0 is an inline value, which has no id here), as `ArmorTrim` does. A default or
/// JSON-built value is the NBT form: the holder's name, under `field`, or the string itself when
/// `field` is empty.
fn holder_of(stack: &ItemStack, name: &str, field: &str) -> Option<HolderRef> {
    let short = name;
    match stack.patch.get_named(short) {
        // `holderRegistry` wire value: the plain entry id (`DataComponents`).
        Some(DataComponent::RegistryEntry(id)) => return Some(HolderRef::Id(*id)),
        // `JukeboxSong` holder: a reference is `entry_id + 1`; a direct value has no id here.
        Some(DataComponent::JukeboxPlayable(holder)) => {
            return match holder {
                mc_protocol::item::Holder::Reference(raw) => Some(HolderRef::Id(raw - 1)),
                mc_protocol::item::Holder::Direct(_) => None,
            };
        }
        Some(DataComponent::Opaque(bytes)) => {
            let mut r: &[u8] = bytes;
            let VarInt(raw) = VarInt::decode(&mut r).ok()?;
            return (raw > 0).then(|| HolderRef::Id(raw - 1));
        }
        Some(DataComponent::Nbt(tag)) => return holder_name_of(tag, field).map(HolderRef::Name),
        Some(_) => return None,
        None => {}
    }
    let snbt = stack.item.components_snbt()?;
    let c = mc_nbt::snbt::parse_compound(snbt).ok()?;
    holder_name_of(c.get(&format!("minecraft:{short}"))?, field).map(HolderRef::Name)
}

/// The holder name in an NBT component value.
fn holder_name_of(tag: &Tag, field: &str) -> Option<String> {
    match (tag, field) {
        (Tag::String(s), "") => Some(s.clone()),
        (Tag::Compound(c), f) if !f.is_empty() => match c.get(f)? {
            Tag::String(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a holder reference is in `set` over `registry`.
fn holder_ref_matches(set: &ItemSet, registry: &str, h: &HolderRef) -> bool {
    match h {
        HolderRef::Id(id) => holder_matches_id(set, registry, *id, None),
        HolderRef::Name(n) => {
            let full = if n.contains(':') { n.clone() } else { format!("minecraft:{n}") };
            match mc_data::synced::entry_id(registry, &full).map(i32::from).or_else(|| mc_data::registry::protocol_id(registry, &full)) {
                Some(id) => holder_matches_id(set, registry, id, Some(&full)),
                None => match set {
                    ItemSet::Names(names) => names.iter().any(|x| *x == full),
                    ItemSet::Tag(_) => false,
                },
            }
        }
    }
}

/// `HolderSet.contains` for a holder of `registry` with protocol id `id`. `name` is the entry's name
/// when the caller has it; otherwise it is looked up. A `#tag` checks membership by id.
fn holder_matches_id(set: &ItemSet, registry: &str, id: i32, name: Option<&str>) -> bool {
    match set {
        ItemSet::Names(names) => {
            let entry = name.map(str::to_owned).or_else(|| entry_name(registry, id).map(str::to_owned));
            entry.is_some_and(|e| names.iter().any(|n| *n == e))
        }
        ItemSet::Tag(tag) => {
            // An item id is a `u16`; every other registry's ids fit the same table lookup.
            u16::try_from(id).is_ok_and(|i| mc_data::tags::contains(registry, tag, i))
        }
    }
}

/// The name of entry `id` in `registry`: the registry table, else the synced registries.
fn entry_name(registry: &str, id: i32) -> Option<&'static str> {
    mc_data::registry::entry_name(registry, id).or_else(|| {
        mc_data::synced::ALL
            .iter()
            .find(|r| r.name == registry)
            .and_then(|r| usize::try_from(id).ok().and_then(|i| r.entries.get(i).copied()))
    })
}

