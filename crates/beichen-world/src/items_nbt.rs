//! Block-entity `Items` NBT codec — the single convention for the 26.1
//! `{Slot, id, count, components?}` list stored by containers
//! (`BaseContainerBlockEntity.saveAdditional`: `ContainerHelper.saveAllItems`)
//! and by the brewing stand (`BrewingStandBlockEntity.saveAdditional`).
//!
//! Chests, brewing stands, and the break-drop path all go through here. The
//! `components` compound is the whole `DataComponentPatch.CODEC`
//! ([`crate::item_components`]), so every persistent component survives a
//! save and a load. `ItemStack.CODEC` ([`stack_to_nbt`]) writes the same
//! compound for player inventories, item entities and mob equipment.

use mc_data::item::Item;
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::{DataComponentPatch, ItemStack};
use rustc_hash::FxHashMap;
use std::sync::{LazyLock, Mutex};

use crate::item_components;

/// Stored item ids this build does not know, with the number of stacks each has dropped. The first drop of an
/// id logs one `warn!`.
static DROPPED_UNKNOWN_IDS: LazyLock<Mutex<FxHashMap<String, u64>>> = LazyLock::new(|| Mutex::new(FxHashMap::default()));

/// `Item::from_name` for an id read from NBT. An unknown id still drops its stack (`None`), but the drop is counted
/// and logged once per id instead of vanishing silently.
fn stored_item(id: &str) -> Option<Item> {
    let item = Item::from_name(id);
    if item.is_none() {
        let mut dropped = DROPPED_UNKNOWN_IDS.lock().unwrap_or_else(|e| e.into_inner());
        let count = dropped.entry(id.to_string()).or_insert(0);
        *count += 1;
        if *count == 1 {
            tracing::warn!("stored item id {id} is unknown to this build; its stacks are dropped");
        }
    }
    item
}

/// Empty stack (`ItemStack.EMPTY`).
pub fn empty_stack() -> ItemStack {
    ItemStack {
        item: Item::AIR,
        count: 0,
        patch: DataComponentPatch::default(),
    }
}

/// One `{Slot, id, count, components?}` entry → `(slot, stack)`.
pub fn stack_from_be(tag: &Tag) -> Option<(usize, ItemStack)> {
    let Tag::Compound(c) = tag else { return None };
    let slot = c.get("Slot").and_then(|t| t.as_f64()).unwrap_or(-1.0) as i32;
    if slot < 0 {
        return None;
    }
    let id = c.get_str("id")?;
    let item = stored_item(id)?;
    let count_f = c.get("count").and_then(|t| t.as_f64()).unwrap_or(1.0);
    if !count_f.is_finite() {
        return None;
    }
    let count = count_f as i32;
    if count <= 0 {
        return None;
    }
    let patch = c
        .get_compound("components")
        .map(item_components::patch_from_nbt)
        .unwrap_or_default();
    Some((
        slot as usize,
        ItemStack {
            item,
            count: count.min(99),
            patch,
        },
    ))
}

/// `RandomizableContainer.getLootTable` + `getLootTableSeed`
/// the pending container table and its
/// seed (`0` = the level's random).
pub fn pending_loot_table(be: &Compound) -> Option<(String, i64)> {
    let table = be.get_str("LootTable")?;
    let seed = match be.get("LootTableSeed") {
        Some(Tag::Long(seed)) => *seed,
        Some(tag) => tag.as_f64().unwrap_or(0.0) as i64,
        None => 0,
    };
    Some((table.to_string(), seed))
}

/// `RandomizableContainer.setLootTable(null)` (`RandomizableContainer
/// ): clears the pending table and its seed.
pub fn clear_loot_table(be: &mut Compound) {
    be.remove("LootTable");
    be.remove("LootTableSeed");
}

/// `ContainerHelper.loadAllItems` semantics: absent slots stay empty, out-of-range slots are dropped).
pub fn items_from_be(be: &Compound, size: usize) -> Vec<ItemStack> {
    let mut out = vec![empty_stack(); size];
    let Some(list) = be.get_list("Items") else { return out };
    for tag in list.iter() {
        let Some((slot, stack)) = stack_from_be(tag) else { continue };
        if slot < size {
            out[slot] = stack;
        }
    }
    out
}

/// `ItemStack` → one `{Slot, id, count, components?}` entry (empty stacks are
/// the caller's to skip — vanilla never stores them).
pub fn stack_to_be(slot: i8, stack: &ItemStack) -> Compound {
    let mut c = Compound::new();
    c.insert("Slot", Tag::Byte(slot));
    c.insert("id", Tag::String(stack.item.name().to_string()));
    c.insert("count", Tag::Int(stack.count));
    let comps = item_components::patch_to_nbt(&stack.patch);
    if !comps.is_empty() {
        c.insert("components", Tag::Compound(comps));
    }
    c
}

/// `Items` list for a slice of slots (empties skipped).
pub fn items_to_be(items: &[ItemStack]) -> List {
    let mut out = Vec::new();
    for (i, stack) in items.iter().enumerate() {
        if stack.is_empty() {
            continue;
        }
        let Ok(slot) = i8::try_from(i) else {
            continue;
        };
        out.push(Tag::Compound(stack_to_be(slot, stack)));
    }
    List::from_vec(out)
}

/// `CrafterBlockEntity.addDisabledSlots`:
/// the grid slots (0-8) whose state is disabled, stored as an `IntArray`.
pub fn set_crafter_disabled_slots(be: &mut Compound, disabled: &[bool; 9]) {
    let indices: Vec<i32> = (0..9).filter(|&i| disabled[i]).map(|i| i as i32).collect();
    be.insert("disabled_slots", Tag::IntArray(indices));
}

/// `CrafterBlockEntity.loadAdditional` reading `disabled_slots`
/// Out-of-range entries are ignored.
pub fn crafter_disabled_slots(be: &Compound) -> [bool; 9] {
    let mut out = [false; 9];
    for &i in be.get_int_array("disabled_slots").unwrap_or(&[]) {
        if (0..9).contains(&i) {
            out[i as usize] = true;
        }
    }
    out
}

/// `CrafterBlockEntity` `triggered`: `ContainerData` slot 9, default 0.
pub fn crafter_triggered(be: &Compound) -> i32 {
    be.get_int("triggered").unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Plain `ItemStack.CODEC` (`{id, count, components?}`)
//
// `ItemStack.CODEC` is what non-container holders store: `ItemEntity`'s
// `Item`, `AbstractArrow`'s `item`/`weapon`,
// `EntityEquipment`'s slots. Same shape as a block-entity entry minus `Slot`.
// ---------------------------------------------------------------------------

/// `ItemStack.CODEC` decode, lossless: a component this build cannot decode rides along as an opaque entry of the
/// stack's patch ([`DataComponentPatch::opaque`]) and [`stack_to_nbt`] writes it back, so a stack is never
/// rewritten without it.
pub fn stack_from_nbt(tag: &Compound) -> Option<ItemStack> {
    let id = tag.get_str("id")?;
    let item = stored_item(id)?;
    let count_f = tag
        .get("count")
        .and_then(|t| t.as_f64())
        .unwrap_or(1.0);
    let count = if count_f.is_finite() {
        (count_f as i32).clamp(0, 99)
    } else {
        0
    };
    let patch = match tag.get_compound("components") {
        Some(comps) => item_components::patch_from_nbt(comps),
        None => DataComponentPatch::default(),
    };
    Some(ItemStack {
        item,
        count,
        patch,
    })
}

/// `ItemStack.CODEC` encode.
pub fn stack_to_nbt(stack: &ItemStack) -> Compound {
    let mut c = Compound::new();
    c.insert("id", Tag::String(stack.item.name().to_string()));
    c.put_int("count", stack.count);
    let comps = item_components::patch_to_nbt(&stack.patch);
    if !comps.is_empty() {
        c.insert("components", Tag::Compound(comps));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::item::{DataComponent, PotionContents};
    use mc_protocol::text::Text;

    #[test]
    fn potion_contents_round_trip() {
        let water = Item::from_name("minecraft:potion").expect("potion item");
        let id = mc_data::registry::protocol_id("minecraft:potion", "minecraft:water")
            .expect("water potion");
        let stack = ItemStack {
            item: water,
            count: 1,
            patch: {
                let mut p = DataComponentPatch::default();
                p.set_named(
                    "potion_contents",
                    DataComponent::PotionContents(PotionContents {
                        potion: Some(id),
                        custom_color: Some(0x00ff00),
                        custom_effects: Vec::new(),
                        custom_name: Some("Brew".into()),
                    }),
                );
                p
            },
        };
        let tag = Tag::Compound(stack_to_be(0, &stack));
        let (slot, back) = stack_from_be(&tag).expect("decode");
        assert_eq!(slot, 0);
        assert_eq!(back.item.name(), "minecraft:potion");
        assert_eq!(back.count, 1);
        let Some(DataComponent::PotionContents(pc)) = back.patch.get_named("potion_contents")
        else {
            panic!("potion_contents lost");
        };
        assert_eq!(pc.potion, Some(id));
        assert_eq!(pc.custom_color, Some(0x00ff00));
        assert_eq!(pc.custom_name.as_deref(), Some("Brew"));
    }

    #[test]
    fn items_list_round_trip() {
        let stone = Item::from_name("minecraft:stone").expect("stone");
        let items = vec![
            empty_stack(),
            ItemStack { item: stone, count: 12, patch: DataComponentPatch::default() },
        ];
        let mut be = Compound::new();
        be.insert("Items", Tag::List(items_to_be(&items)));
        let back = items_from_be(&be, 5);
        assert_eq!(back.len(), 5);
        assert!(back[0].is_empty());
        assert_eq!(back[1].item.name(), "minecraft:stone");
        assert_eq!(back[1].count, 12);
        assert!(back[2].is_empty());
    }

    /// Vanilla saves book text with `Filterable`'s full codec: `title: {raw:"…"}`
    /// and each page `{raw: <component>, filtered?: <component>}`. The record
    /// must be unwrapped, never kept as the component (clients reject a page
    /// `{raw:…}` in `set_equipment` and disconnect).
    #[test]
    fn written_book_reads_the_filterable_records_vanilla_saves() {
        let mut content = Compound::new();
        let mut title = Compound::new();
        title.insert("raw", Tag::String("Libro".into()));
        content.insert("title", Tag::Compound(title));
        content.insert("author", Tag::String("TryBaixi".into()));
        let mut plain = Compound::new();
        plain.insert("raw", Tag::String("hola".into()));
        let mut filtered = Compound::new();
        filtered.insert("raw", Tag::String("malo".into()));
        filtered.insert("filtered", Tag::String("****".into()));
        content.insert(
            "pages",
            Tag::List(List::from_vec(vec![Tag::Compound(plain), Tag::Compound(filtered), Tag::String("bare".into())])),
        );
        let mut comps = Compound::new();
        comps.insert("minecraft:written_book_content", Tag::Compound(content));
        let mut item = Compound::new();
        item.insert("Slot", Tag::Byte(0));
        item.insert("id", Tag::String("minecraft:written_book".into()));
        item.insert("count", Tag::Int(1));
        item.insert("components", Tag::Compound(comps));

        let (_, stack) = stack_from_be(&Tag::Compound(item)).expect("decode");
        let Some(DataComponent::WrittenBookContent(book)) = stack.patch.get_named("written_book_content") else {
            panic!("written_book_content lost");
        };
        assert_eq!(book.title.raw, "Libro");
        assert_eq!(book.pages.len(), 3);
        assert_eq!(book.pages[0].raw, Text::literal("hola"));
        assert_eq!(book.pages[1].raw, Text::literal("malo"));
        assert_eq!(book.pages[1].filtered, Some(Text::literal("****")));
        assert_eq!(book.pages[2].raw, Text::literal("bare"));
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn stack_from_be_drops_zero_or_negative_counts_and_clamps_max() {
        let mut c = Compound::new();
        c.insert("Slot", Tag::Byte(0));
        c.insert("id", Tag::String("minecraft:stone".into()));
        c.insert("count", Tag::Int(0));
        assert!(stack_from_be(&Tag::Compound(c.clone())).is_none());

        c.insert("count", Tag::Int(-5));
        assert!(stack_from_be(&Tag::Compound(c.clone())).is_none());

        c.insert("count", Tag::Int(10_000));
        let (_, st) = stack_from_be(&Tag::Compound(c)).expect("valid stack");
        assert_eq!(st.count, 99);
    }

    #[test]
    fn items_to_be_skips_slots_past_i8_max() {
        let stone = Item::from_name("minecraft:stone").unwrap();
        let mut items = vec![empty_stack(); 130];
        items[0] = ItemStack { item: stone, count: 1, patch: DataComponentPatch::default() };
        items[128] = ItemStack { item: stone, count: 1, patch: DataComponentPatch::default() };
        let list = items_to_be(&items);
        assert_eq!(list.len(), 1, "slot >= 128 must not wrap negative");
    }
}
