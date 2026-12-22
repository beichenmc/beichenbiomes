//! Lectern block entity — port of
//! `LecternBlockEntity` and the
//! book-slot half of `LecternBlock`
//! (26.2).
//!
//! Runtime state lives in [`World::lecterns`], the per-level BE list (the
//! beehive convention), and persists through the chunk's stored BE compound
//! (`Book` + `Page`, `LecternBlockEntity`). The book
//! `ItemEntity` on removal is host-side (`beichen-server`'s
//! `gameplay::lectern`); this module owns the book slot, the page counter
//! and the NBT shape. NOT modelled (port-wide / no menu): the
//! `LecternMenu` book-reading UI and its take-book button
//! (`createMenu`), the page flips that drive `setPage`
//!  + `LecternBlock.signalPageChange`
//! (`LecternBlock`, levelEvent 1043), the `POWERED` weak
//! power and the comparator page signal,
//! `WrittenBookContent.resolveForItem`, and
//! `getStateForPlacement`'s `BLOCK_ENTITY_DATA` restore (`LecternBlock
//!  Java`).

use mc_data::item::Item;
use mc_data::math::BlockPos;
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, ItemStack};

use crate::items_nbt;
use crate::state::World;

/// `LecternBlockEntity` runtime state (`book`/`page`/`pageCount`).
#[derive(Clone, Debug, Default)]
pub struct Lectern {
    /// `LecternBlockEntity.book` — the `Book` slot (max stack 1).
    pub book: Option<ItemStack>,
    /// `LecternBlockEntity.page`.
    pub page: i32,
    /// `LecternBlockEntity.pageCount`.
    pub page_count: i32,
}

/// `LecternBlockEntity.getPageCount`: the book content's page
/// list length (written first, then writable).
pub fn page_count(book: &ItemStack) -> i32 {
    match book.patch.get(mc_data::components::WRITTEN_BOOK_CONTENT) {
        Some(DataComponent::WrittenBookContent(c)) => c.pages.len() as i32,
        _ => match book.patch.get(mc_data::components::WRITABLE_BOOK_CONTENT) {
            Some(DataComponent::WritableBookContent(c)) => c.pages.len() as i32,
            _ => 0,
        },
    }
}

/// `LecternBlockEntity.hasBook`: the book carries written or writable content.
pub fn has_book(book: &ItemStack) -> bool {
    book.patch.get(mc_data::components::WRITTEN_BOOK_CONTENT).is_some() || book.patch.get(mc_data::components::WRITABLE_BOOK_CONTENT).is_some()
}

/// `LecternBlockEntity.getRedstoneSignal`: the page's progress over the book, scaled to
/// 0..=14 with `Mth.floor`, plus one while a book is in. A one-page book reads full progress.
pub fn redstone_signal(l: &Lectern) -> i32 {
    let progress = if l.page_count > 1 { l.page as f32 / (l.page_count - 1) as f32 } else { 1.0 };
    (progress * 14.0).floor() as i32 + i32::from(l.book.as_ref().is_some_and(has_book))
}

impl Lectern {
    pub fn empty() -> Self {
        Self::default()
    }

    /// `LecternBlockEntity.loadAdditional`: the `Book` stack
    /// plus `Page` clamped into `0..pageCount - 1`. The
    /// `resolveForItem` call is not modelled.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut l = Self::empty();
        if let Some(compound) = tag.get_compound("Book") {
            if let Some(stack) = items_nbt::stack_from_nbt(compound) {
                l.book = Some(stack);
            }
        }
        l.page_count = l.book.as_ref().map(page_count).unwrap_or(0);
        let page = tag.get("Page").and_then(tag_i64).unwrap_or(0) as i32;
        l.page = clamp_page(page, l.page_count);
        l
    }

    /// `LecternBlockEntity.saveAdditional`: `Book` + `Page`
    /// while the slot is filled.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        if let Some(book) = &self.book {
            tag.insert("Book", Tag::Compound(items_nbt::stack_to_nbt(book)));
            tag.insert("Page", Tag::Int(self.page));
        }
        tag
    }

    /// `LecternBlockEntity.setBook`: the slot swap resets the
    /// page and recounts. The empty path's
    /// `resetBookState(..., false)` is the host's state write.
    pub fn set_book(&mut self, book: ItemStack) {
        self.book = (!book.is_empty()).then_some(book);
        self.page = 0;
        self.page_count = self.book.as_ref().map(page_count).unwrap_or(0);
    }

    /// `LecternBlockEntity.setPage`: clamped into
    /// `0..pageCount - 1` (`Mth.clamp`).
    pub fn set_page(&mut self, page: i32) {
        self.page = clamp_page(page, self.page_count);
    }
}

/// `Mth.clamp(page, 0, pageCount - 1)` — with `pageCount == 0`
/// vanilla clamps to `max(0, -1)` territory; the stored page stays 0.
fn clamp_page(page: i32, page_count: i32) -> i32 {
    page.clamp(0, (page_count - 1).max(0))
}

fn tag_i64(t: &Tag) -> Option<i64> {
    match t {
        Tag::Int(v) => Some(*v as i64),
        Tag::Short(v) => Some(*v as i64),
        Tag::Long(v) => Some(*v),
        _ => None,
    }
}

/// Write the `Book` + `Page` pair into the chunk BE compound
/// (`saveAdditional`, `LecternBlockEntity`).
pub fn persist(world: &mut World, pos: BlockPos, l: &Lectern, block_id: &str) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    let saved = l.to_nbt();
    match saved.get_compound("Book") {
        Some(book) => {
            tag.insert("Book", Tag::Compound(book.clone()));
        }
        None => {
            tag.remove("Book");
            tag.remove("Page");
        }
    }
    if let Some(page) = saved.get("Page") {
        tag.insert("Page", page.clone());
    }
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register the lectern BE at `pos` if missing, loading from NBT.
    pub fn ensure_lectern(&mut self, pos: BlockPos) {
        if self.lecterns.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let l = self.block_entity(pos).map(Lectern::from_nbt).unwrap_or_else(Lectern::empty);
        self.lecterns.push((pos, l));
    }

    pub fn remove_lectern(&mut self, pos: BlockPos) {
        self.lecterns.retain(|(p, _)| *p != pos);
    }

    pub fn lectern(&self, pos: BlockPos) -> Option<&Lectern> {
        self.lecterns.iter().find(|(p, _)| *p == pos).map(|(_, l)| l)
    }

    pub fn lectern_mut(&mut self, pos: BlockPos) -> Option<&mut Lectern> {
        self.lecterns.iter_mut().find(|(p, _)| *p == pos).map(|(_, l)| l)
    }

    /// Scan a freshly loaded chunk for lectern BEs.
    pub fn register_lecterns_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:lectern" | "lectern")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.lecterns.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.lecterns.push((p, Lectern::from_nbt(&tag)));
        }
    }

    /// Persist + drop lectern BEs whose chunk is about to unload.
    pub fn unload_lecterns_in_chunk(&mut self, chunk: mc_data::math::ChunkPos) {
        let going: Vec<(BlockPos, Lectern, String)> = self
            .lecterns
            .iter()
            .filter(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, l)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, l.clone(), id)
            })
            .collect();
        for (p, l, id) in &going {
            persist(self, *p, l, id);
        }
        self.lecterns.retain(|(p, _)| mc_data::math::ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

/// `LecternBlock.tryPlaceBook`'s item gate (`LecternBlock`):
/// `ItemTags.LECTERN_BOOKS` (`#minecraft:lectern_books` — written and
/// writable books).
pub fn is_lectern_book(item: Item) -> bool {
    mc_data::tags::item_contains("lectern_books", item.0)
}
