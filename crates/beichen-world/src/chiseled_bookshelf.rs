//! Chiseled bookshelf block entity — port of
//! `ChiseledBookShelfBlockEntity`
//! (26.2) over `ListBackedContainer` (`list_container.rs`).
//!
//! Runtime state lives in [`World::chiseled_bookshelves`], the per-level BE list
//! (the lectern/jukebox convention), and persists through the chunk's stored
//! BE compound (`Items` + `last_interacted_slot`, `ChiseledBookShelfBlockEntity
//!  Java`). `updateState` is split like the jukebox: the book
//! slot and the last-interacted slot change here, [`ChiseledBookShelf::flush_state`]
//! computes the block state that the host writes (`setBlock` flag 3) and the
//! `BLOCK_CHANGE` game event that follows it.
//!
//! Port-wide omissions: the `CONTAINER` implicit-component round trip
//! (`applyImplicitComponents`/`collectImplicitComponents`) waits for
//! the BlockItem block-entity-data seam, and `canTakeItem` is a
//! hopper-side gate with no hopper port.

use mc_data::block::BlockState;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use crate::blocks;
use crate::items_nbt::{empty_stack, items_from_be, items_to_be};
use crate::list_container::ListBackedContainer;
use crate::state::World;

/// `ChiseledBookShelfBlockEntity.MAX_BOOKS_IN_STORAGE`.
pub const MAX_BOOKS_IN_STORAGE: usize = 6;

/// `ChiseledBookShelfBlock.SLOT_OCCUPIED_PROPERTIES` (`ChiseledBookShelfBlock`),
/// by property name; the index is the slot.
pub const SLOT_OCCUPIED: [&str; MAX_BOOKS_IN_STORAGE] =
    ["slot_0_occupied", "slot_1_occupied", "slot_2_occupied", "slot_3_occupied", "slot_4_occupied", "slot_5_occupied"];

/// `ChiseledBookShelfBlockEntity` runtime state: the six book slots and
/// `lastInteractedSlot` (`DEFAULT_LAST_INTERACTED_SLOT = -1`).
#[derive(Clone, Debug)]
pub struct ChiseledBookShelf {
    items: Vec<ItemStack>,
    last_interacted_slot: i32,
    /// `updateState(slot)` requested by a slot change (`setItem`/`removeItem`),
    /// applied by [`ChiseledBookShelf::flush_state`].
    pending_slot: Option<usize>,
}

impl Default for ChiseledBookShelf {
    fn default() -> Self {
        Self::empty()
    }
}

/// `ChiseledBookShelfBlockEntity` `Items`/`last_interacted_slot` from a chunk BE
/// compound (`loadAdditional`).
fn tag_i32(t: &Tag) -> Option<i32> {
    match t {
        Tag::Int(v) => Some(*v),
        _ => None,
    }
}

impl ChiseledBookShelf {
    /// A fresh shelf: six empty slots, no slot interacted with yet.
    pub fn empty() -> Self {
        Self {
            items: vec![empty_stack(); MAX_BOOKS_IN_STORAGE],
            last_interacted_slot: -1,
            pending_slot: None,
        }
    }

    /// `loadAdditional` (`ChiseledBookShelfBlockEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut shelf = Self::empty();
        shelf.items = items_from_be(tag, MAX_BOOKS_IN_STORAGE);
        shelf.last_interacted_slot = tag.get("last_interacted_slot").and_then(tag_i32).unwrap_or(-1);
        shelf
    }

    /// `saveAdditional`: the `Items` list (empties skipped, always
    /// present) and `last_interacted_slot`.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        tag.insert("Items", Tag::List(items_to_be(&self.items)));
        tag.insert("last_interacted_slot", Tag::Int(self.last_interacted_slot));
        tag
    }

    /// `getLastInteractedSlot`.
    pub fn last_interacted_slot(&self) -> i32 {
        self.last_interacted_slot
    }

    /// `updateState`, the block-state half: when a slot changed, the
    /// last-interacted slot is recorded and the block state with every
    /// `slot_N_occupied` flag set from the book slots is returned. `None` when
    /// nothing changed since the last flush.
    pub fn flush_state(&mut self, state: BlockState) -> Option<BlockState> {
        let slot = self.pending_slot.take()?;
        self.last_interacted_slot = slot as i32;
        let mut updated = state;
        for (i, property) in SLOT_OCCUPIED.iter().enumerate() {
            let occupied = !self.items[i].is_empty();
            updated = blocks::set(updated, property, if occupied { "true" } else { "false" });
        }
        Some(updated)
    }
}

impl ListBackedContainer for ChiseledBookShelf {
    fn items(&self) -> &Vec<ItemStack> {
        &self.items
    }

    fn items_mut(&mut self) -> &mut Vec<ItemStack> {
        &mut self.items
    }

    /// `getMaxStackSize`: one book per slot.
    fn max_stack_size(&self) -> i32 {
        1
    }

    /// `acceptsItemType`: `#minecraft:bookshelf_books`.
    fn accepts_item_type(&self, stack: &ItemStack) -> bool {
        mc_data::tags::item_contains("bookshelf_books", stack.item.0)
    }

    /// `removeItem` override: the whole slot comes out (the count is
    /// ignored), and a non-empty take requests the state update.
    fn remove_item(&mut self, slot: usize, _count: i32) -> ItemStack {
        let taken = std::mem::replace(&mut self.items[slot], empty_stack());
        if !taken.is_empty() {
            self.pending_slot = Some(slot);
        }
        taken
    }

    /// `setItem` override: an accepted book is stored and the update
    /// requested; an empty stack in a slot clears it; anything else is refused.
    fn set_item(&mut self, slot: usize, stack: ItemStack) {
        if self.accepts_item_type(&stack) {
            self.items[slot] = stack;
            self.pending_slot = Some(slot);
        } else if stack.is_empty() {
            let max = self.max_stack_size();
            self.remove_item(slot, max);
        }
    }
}

/// Write the `Items` + `last_interacted_slot` pair into the chunk BE compound
/// (`saveAdditional`, `ChiseledBookShelfBlockEntity`).
fn persist(world: &mut World, pos: BlockPos, shelf: &ChiseledBookShelf, block_id: &str) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    let saved = shelf.to_nbt();
    match saved.get("Items") {
        Some(items) => {
            tag.insert("Items", items.clone());
        }
        None => {
            tag.remove("Items");
        }
    }
    tag.insert("last_interacted_slot", Tag::Int(shelf.last_interacted_slot));
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register the chiseled bookshelf BE at `pos` if missing, loading from NBT.
    pub fn ensure_chiseled_bookshelf(&mut self, pos: BlockPos) {
        if self.chiseled_bookshelves.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let shelf = self
            .block_entity(pos)
            .map(ChiseledBookShelf::from_nbt)
            .unwrap_or_else(ChiseledBookShelf::empty);
        self.chiseled_bookshelves.push((pos, shelf));
    }

    pub fn remove_chiseled_bookshelf(&mut self, pos: BlockPos) {
        self.chiseled_bookshelves.retain(|(p, _)| *p != pos);
    }

    pub fn chiseled_bookshelf(&self, pos: BlockPos) -> Option<&ChiseledBookShelf> {
        self.chiseled_bookshelves.iter().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    pub fn chiseled_bookshelf_mut(&mut self, pos: BlockPos) -> Option<&mut ChiseledBookShelf> {
        self.wake_hoppers_near(pos);
        self.chiseled_bookshelves.iter_mut().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// Scan a freshly loaded chunk for chiseled bookshelf BEs.
    pub fn register_chiseled_bookshelves_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:chiseled_bookshelf" | "chiseled_bookshelf")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.chiseled_bookshelves.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.chiseled_bookshelves.push((p, ChiseledBookShelf::from_nbt(&tag)));
        }
    }

    /// Persist + drop chiseled bookshelf BEs whose chunk is about to unload.
    pub fn unload_chiseled_bookshelves_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, ChiseledBookShelf, String)> = self
            .chiseled_bookshelves
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, s)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, s.clone(), id)
            })
            .collect();
        for (p, s, id) in &going {
            persist(self, *p, s, id);
        }
        self.chiseled_bookshelves.retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// `ChiseledBookShelfBlockEntity.setItem` + the `updateState`
    /// flush. Stores `book` in `slot` and returns the block state the
    /// host writes (`setBlock` flag 3) before posting `BLOCK_CHANGE` for it.
    pub fn chiseled_put_book(&mut self, pos: BlockPos, slot: usize, book: ItemStack) -> Option<BlockState> {
        let state = self.block_state(pos);
        let shelf = self.chiseled_bookshelf_mut(pos)?;
        shelf.set_item(slot, book);
        shelf.flush_state(state)
    }

    /// `ChiseledBookShelfBlockEntity.removeItem` + the flush. Returns
    /// the taken book and the block state the host writes, if any.
    pub fn chiseled_take_book(&mut self, pos: BlockPos, slot: usize) -> Option<(ItemStack, Option<BlockState>)> {
        let state = self.block_state(pos);
        let shelf = self.chiseled_bookshelf_mut(pos)?;
        let taken = shelf.remove_item(slot, 1);
        Some((taken, shelf.flush_state(state)))
    }

    /// `saveAdditional` into the chunk BE compound, so the level's generic
    /// `Containers.dropContents` spill (`BlockEntity.preRemoveSideEffects`,
    /// `BlockEntity`) reads the books the shelf holds right now.
    pub fn persist_chiseled_bookshelf(&mut self, pos: BlockPos) {
        let Some(shelf) = self.chiseled_bookshelf(pos).cloned() else { return };
        let id = self
            .block_entity(pos)
            .and_then(|t| t.get_str("id").map(|s| s.to_string()))
            .unwrap_or_else(|| "minecraft:chiseled_bookshelf".to_string());
        persist(self, pos, &shelf, &id);
    }
 }

impl ChiseledBookShelf {
    /// The six slots (`ListBackedContainer.getItem`), for the hopper endpoint.
    pub fn slot_items(&self) -> &[ItemStack] {
        &self.items
    }
}
