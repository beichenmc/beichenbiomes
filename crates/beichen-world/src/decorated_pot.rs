//! Decorated pot block entity — port of
//! `DecoratedPotBlockEntity` (26.3) and
//! the sherd record `PotDecorations`.
//!
//! Runtime state lives in [`World::decorated_pots`], the per-level BE list (the
//! brushable / jukebox convention), and persists through the chunk's stored BE
//! compound: `sherds`, `item`, or the `LootTable` + `LootTableSeed` pair
//! (`DecoratedPotBlockEntity` saveAdditional, loadAdditional).
//! The insert, the wobble event and the break live in `beichen-server`'s
//! `gameplay::decorated_pot`; this module owns the sides, the single held stack, the
//! pending loot table and the NBT shape.

use mc_data::item::Item;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{ItemStack, ItemStackTemplate};

use crate::items_nbt::{stack_from_nbt, stack_to_nbt};
use crate::World;

/// `DecoratedPotBlockEntity.TAG_SHERDS` (`DecoratedPotBlockEntity`).
pub const TAG_SHERDS: &str = "sherds";
/// `DecoratedPotBlockEntity.TAG_ITEM` (`DecoratedPotBlockEntity`).
pub const TAG_ITEM: &str = "item";
/// `DecoratedPotBlockEntity.EVENT_POT_WOBBLES` (`DecoratedPotBlockEntity`): the
/// block event that starts a wobble.
pub const EVENT_POT_WOBBLES: u8 = 1;
/// `PotDecorationsComponentUnflatteningFix.unpackList` fills a missing or unreadable legacy
/// side with brick (`PotDecorationsComponentUnflatteningFix`).
pub const BRICK: &str = "minecraft:brick";
/// The side keys of `PotDecorations.CODEC`: back, left, right, front (`PotDecorations`).
const SIDE_KEYS: [&str; 4] = ["back", "left", "right", "front"];

/// `PotDecorations` (`PotDecorations`): the back, left, right and front sides,
/// each an optional `ItemStackTemplate`, kept as the stack it was set from (count and
/// patch included). `EMPTY` is all four absent (`PotDecorations`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PotDecorations {
    pub sides: [Option<ItemStack>; 4],
}

impl PotDecorations {
    /// The `minecraft:sherds` dynamic drop (`DecoratedPotBlock`): left, back,
    /// front, right, each present side as `item.create()`; an absent side drops nothing.
    pub fn dropped_sherds(&self) -> Vec<ItemStack> {
        const DROP_ORDER: [usize; 4] = [1, 0, 3, 2];
        DROP_ORDER.iter().filter_map(|&i| self.sides[i].clone()).collect()
    }

    /// The sides as the `pot_decorations` component (`createDecoratedPotTemplate`,
    /// `DecoratedPotBlockEntity`): each present side keeps its item, count and patch.
    pub fn templates(&self) -> [Option<ItemStackTemplate>; 4] {
        self.sides.each_ref().map(|side| {
            side.as_ref().map(|s| ItemStackTemplate { item: i32::from(s.item.0), count: s.count, patch: s.patch.clone() })
        })
    }

    /// `equals(PotDecorations.EMPTY)` (`DecoratedPotBlockEntity`): no side is set.
    pub fn is_empty(&self) -> bool {
        self.sides.iter().all(Option::is_none)
    }
}

/// `DecoratedPotBlockEntity.WobbleStyle` (`DecoratedPotBlockEntity`): the
/// duration in ticks and the `ordinal()` the block event carries as its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WobbleStyle {
    Positive,
    Negative,
}

impl WobbleStyle {
    /// `WobbleStyle.duration`: `POSITIVE(7)`, `NEGATIVE(10)`.
    pub fn duration(self) -> i64 {
        match self {
            Self::Positive => 7,
            Self::Negative => 10,
        }
    }

    /// `WobbleStyle.ordinal()`: the block event's `data`.
    pub fn ordinal(self) -> u8 {
        match self {
            Self::Positive => 0,
            Self::Negative => 1,
        }
    }
}

/// `DecoratedPotBlockEntity` runtime state: `decorations`, `item`, `lootTable` and
/// `lootTableSeed`, plus the wobble fields `triggerEvent` sets.
#[derive(Clone, Debug, Default)]
pub struct DecoratedPot {
    decorations: PotDecorations,
    /// The single stored stack (`ContainerSingleItem`), `None` when empty.
    item: Option<ItemStack>,
    /// The pending loot table and its seed, rolled into `item` on the first access.
    loot_table: Option<String>,
    loot_table_seed: i64,
    /// `wobbleStartedAtTick` / `lastWobbleStyle`, set by the block event's
    /// `triggerEvent` half; the client animates the wobble from them.
    wobble_started_at_tick: i64,
    last_wobble_style: Option<WobbleStyle>,
}

impl DecoratedPot {
    /// A pot with no sherds, no item and no pending table.
    pub fn empty() -> Self {
        Self::default()
    }

    /// `loadAdditional` (`DecoratedPotBlockEntity`). `sherds` is the 26.3
    /// `PotDecorations.CODEC` compound; a 26.2 `list` of item names is unpacked the way
    /// `PotDecorationsComponentUnflatteningFix.unpackList` does, a missing or unreadable
    /// entry becoming brick. A table in the compound replaces the stored item (the
    /// `tryLoadLootTable` branch).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut pot = Self::empty();
        pot.load_from_nbt(tag);
        pot
    }

    /// `loadAdditional` on the existing pot; wobble animation state is not read from NBT.
    pub fn load_from_nbt(&mut self, tag: &Compound) {
        self.decorations = PotDecorations::default();
        if let Some(sherds) = tag.get_compound(TAG_SHERDS) {
            for (side, key) in self.decorations.sides.iter_mut().zip(SIDE_KEYS) {
                *side = sherds.get_compound(key).and_then(stack_from_nbt);
            }
        } else if let Some(list) = tag.get_list(TAG_SHERDS) {
            for (i, side) in self.decorations.sides.iter_mut().enumerate() {
                let name = match list.iter().nth(i) {
                    Some(Tag::String(name)) => name.as_str(),
                    _ => BRICK,
                };
                *side = Item::from_name(name).map(|item| ItemStack { item, count: 1, patch: Default::default() });
            }
        }
        self.loot_table = tag.get_str("LootTable").map(str::to_string);
        self.loot_table_seed = match tag.get("LootTableSeed") {
            Some(Tag::Long(seed)) => *seed,
            _ => 0,
        };
        self.item = None;
        if self.loot_table.is_none() {
            if let Some(Tag::Compound(item)) = tag.get(TAG_ITEM) {
                self.item = stack_from_nbt(item).filter(|s| !s.is_empty());
            }
        }
    }

    /// `saveAdditional` (`DecoratedPotBlockEntity`). Sherds are written only
    /// when set, as the `PotDecorations.CODEC` compound with one key per present
    /// side; a pending table replaces the stored item, as `trySaveLootTable` does.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        if !self.decorations.is_empty() {
            let mut sherds = Compound::new();
            for (side, key) in self.decorations.sides.iter().zip(SIDE_KEYS) {
                if let Some(stack) = side {
                    // A sherd is an item template. Its default count is
                    // implicit, unlike an entry in a container inventory.
                    let mut template = stack_to_nbt(stack);
                    if stack.count == 1 {
                        template.remove("count");
                    }
                    sherds.insert(key, Tag::Compound(template));
                }
            }
            tag.insert(TAG_SHERDS, Tag::Compound(sherds));
        }
        if let Some(table) = &self.loot_table {
            tag.insert("LootTable", Tag::String(table.clone()));
            if self.loot_table_seed != 0 {
                tag.insert("LootTableSeed", Tag::Long(self.loot_table_seed));
            }
        } else if let Some(item) = self.item.as_ref().filter(|s| !s.is_empty()) {
            tag.insert(TAG_ITEM, Tag::Compound(stack_to_nbt(item)));
        }
        tag
    }

    /// `getDecorations` (`DecoratedPotBlockEntity`).
    pub fn decorations(&self) -> &PotDecorations {
        &self.decorations
    }

    pub fn set_decorations(&mut self, decorations: PotDecorations) {
        self.decorations = decorations;
    }

    /// `isEmpty()` of the held stack, after any pending roll (`ContainerSingleItem`).
    pub fn is_empty(&self) -> bool {
        self.item.as_ref().map_or(true, |s| s.is_empty())
    }

    /// The held stack (`getTheItem`'s value, `DecoratedPotBlockEntity`). Callers
    /// roll a pending table first.
    pub fn item(&self) -> ItemStack {
        self.item.clone().unwrap_or_else(crate::items_nbt::empty_stack)
    }

    /// `setTheItem` (`DecoratedPotBlockEntity`): replace the held stack.
    pub fn set_item(&mut self, stack: ItemStack) {
        self.item = Some(stack);
    }

    /// The insert path of `DecoratedPotBlock.useItemOn` (`DecoratedPotBlock`):
    /// one more of the held stack. Returns the new count.
    pub fn add_one(&mut self) -> i32 {
        match self.item.as_mut() {
            Some(s) => {
                s.count += 1;
                s.count
            }
            None => 0,
        }
    }

    /// `splitTheItem` (`DecoratedPotBlockEntity`): take up to `count` out of the
    /// held stack; an emptied stack is cleared.
    pub fn split_item(&mut self, count: i32) -> ItemStack {
        let Some(held) = self.item.as_mut() else {
            return crate::items_nbt::empty_stack();
        };
        let taken = count.min(held.count).max(0);
        let mut out = held.clone();
        out.count = taken;
        held.count -= taken;
        if held.count <= 0 {
            self.item = None;
        }
        out
    }

    /// The pending loot roll (`lootTable`, `lootTableSeed`), if any.
    pub fn loot_table_pending(&self) -> Option<(&str, i64)> {
        self.loot_table.as_deref().map(|t| (t, self.loot_table_seed))
    }

    /// The second half of `unpackLootTable` (`DecoratedPotBlockEntity`):
    /// the table was rolled into `rolled`; the stored table is cleared and the stack held.
    pub fn finish_loot_table(&mut self, rolled: ItemStack) {
        self.loot_table = None;
        self.item = Some(rolled).filter(|s| !s.is_empty());
    }

    /// `setLootTable` + `setLootTableSeed` (`RandomizableContainer`).
    pub fn set_loot_table(&mut self, table: &str, seed: i64) {
        self.loot_table = Some(table.to_string());
        self.loot_table_seed = seed;
    }

    /// The `triggerEvent` half of `DecoratedPotBlockEntity` for
    /// `EVENT_POT_WOBBLES`: the wobble's start tick and style.
    pub fn start_wobble(&mut self, game_time: i64, style: WobbleStyle) {
        self.wobble_started_at_tick = game_time;
        self.last_wobble_style = Some(style);
    }

    pub fn wobble_started_at_tick(&self) -> i64 {
        self.wobble_started_at_tick
    }

    pub fn last_wobble_style(&self) -> Option<WobbleStyle> {
        self.last_wobble_style
    }
}

/// `DecoratedPotBlock` registry name (`DecoratedPotBlock`, the block's `CODEC`).
pub fn is_decorated_pot(name: &str) -> bool {
    name == "minecraft:decorated_pot"
}

impl World {
    /// Register the decorated pot BE at `pos` if missing, loading from NBT.
    pub fn ensure_decorated_pot(&mut self, pos: BlockPos) {
        if self.decorated_pots.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let pot = self.block_entity(pos).map(DecoratedPot::from_nbt).unwrap_or_else(DecoratedPot::empty);
        self.decorated_pots.push((pos, pot));
    }

    pub fn remove_decorated_pot(&mut self, pos: BlockPos) {
        self.decorated_pots.retain(|(p, _)| *p != pos);
    }

    pub fn decorated_pot(&self, pos: BlockPos) -> Option<&DecoratedPot> {
        self.decorated_pots.iter().find(|(p, _)| *p == pos).map(|(_, d)| d)
    }

    pub fn decorated_pot_mut(&mut self, pos: BlockPos) -> Option<&mut DecoratedPot> {
        self.decorated_pots.iter_mut().find(|(p, _)| *p == pos).map(|(_, d)| d)
    }

    /// Use the same overlay as `/data get`: a consumed stack must disappear,
    /// but components and datapack fields outside the pot codec must survive.
    pub fn persist_decorated_pot(&mut self, pos: BlockPos) {
        let state = self.block_state(pos);
        if !is_decorated_pot(state.block().name()) {
            return;
        }
        if let Some(std::borrow::Cow::Owned(tag)) = self.live_block_entity_for_state(pos, state) {
            self.set_block_entity(pos, tag);
        }
    }

    /// Scan a freshly loaded chunk for decorated pot BEs.
    pub fn register_decorated_pots_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:decorated_pot" | "decorated_pot")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.decorated_pots.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.decorated_pots.push((p, DecoratedPot::from_nbt(&tag)));
        }
    }

    /// Persist and drop the decorated pot BEs of a chunk that is about to unload.
    pub fn unload_decorated_pots_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<BlockPos> = self
            .decorated_pots
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, _)| *p)
            .collect();
        for p in going {
            self.persist_decorated_pot(p);
        }
        self.decorated_pots.retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_nbt::List;

    fn sherd(name: &str) -> ItemStack {
        ItemStack { item: Item::from_name(name).expect(name), count: 1, patch: Default::default() }
    }

    /// `PotDecorationsComponentUnflatteningFix.unpackList`: a 26.2 list of names
    /// fills back, left, right, front in turn, and a missing side becomes brick.
    #[test]
    fn a_legacy_sherd_list_unpacks_with_brick_for_the_missing_sides() {
        let mut names = List::new();
        names.push(Tag::String("minecraft:angler_pottery_sherd".into()));
        names.push(Tag::String("minecraft:archer_pottery_sherd".into()));
        let mut tag = Compound::new();
        tag.insert(TAG_SHERDS, Tag::List(names));
        let sides = DecoratedPot::from_nbt(&tag).decorations().sides.clone();
        assert_eq!(
            sides,
            [
                Some(sherd("minecraft:angler_pottery_sherd")),
                Some(sherd("minecraft:archer_pottery_sherd")),
                Some(sherd(BRICK)),
                Some(sherd(BRICK)),
            ]
        );
    }

    /// `DecoratedPotBlock.getDrops` (`DecoratedPotBlock`): left, back, front,
    /// right, and an absent side drops nothing.
    #[test]
    fn the_sherds_drop_in_left_back_front_right_order_present_only() {
        let decorations = PotDecorations {
            sides: [
                Some(sherd("minecraft:angler_pottery_sherd")),
                Some(sherd("minecraft:archer_pottery_sherd")),
                None,
                Some(sherd("minecraft:heart_pottery_sherd")),
            ],
        };
        assert_eq!(
            decorations.dropped_sherds(),
            vec![
                sherd("minecraft:archer_pottery_sherd"),
                sherd("minecraft:angler_pottery_sherd"),
                sherd("minecraft:heart_pottery_sherd"),
            ]
        );
    }
}
