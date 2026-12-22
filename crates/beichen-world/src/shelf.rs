//! `ShelfBlock` (`ShelfBlock`, 26.2) and its
//! block entity `ShelfBlockEntity`
//! (`ShelfBlockEntity`): the twelve
//! wooden shelves (`BlockTags.WOODEN_SHELVES`, `tags.json`).
//!
//! The block-state half (`ShelfBlock` as the [`SideChainPartBlock`] implementor)
//! is the side-chain accessors. The block entity is three item slots over
//! [`ListBackedContainer`] plus the `align_items_to_bottom` flag, held in
//! [`World::shelves`] (the lectern/jukebox convention) and persisted through the
//! chunk's stored BE compound. The click path (`useItemOn`, the swaps) is the
//! server host's (`beichen-server`'s `gameplay::shelf`).
//!
//! The world hooks here are the block's own `onPlace`,
//! `neighborChanged`, `affectNeighborsAfterRemoval` and
//! `updateShape`.
//!
//! Port-wide omissions: the comparator analog output
//! (`ShelfBlock.getAnalogOutputSignal`) has no comparator system to
//! feed, and the `Containers.updateNeighboursAfterDestroy` half of
//! `affectNeighborsAfterRemoval` is the comparator update too. The `CONTAINER`
//! implicit-component round trip (`ShelfBlockEntity`) waits for the
//! BlockItem block-entity-data seam. The redstone signal
//! (`Level.hasNeighborSignal`) is `blocks::misc::has_neighbor_signal`, which delegates
//! to the live `redstone::has_neighbor_signal`, so `POWERED` follows the neighbour
//! signal in the live server.

use mc_data::block::BlockState;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use crate::access::LevelAccess;
use crate::blocks::{dir, misc, prop, set};
use crate::fluid::FluidKind;
use crate::game_event::{GameEvent, GameEventCtx};
use crate::items_nbt::{empty_stack, items_from_be, items_to_be};
use crate::list_container::ListBackedContainer;
use crate::side_chain::{SideChainPart, SideChainPartBlock};
use crate::state::World;

/// `ShelfBlockEntity.MAX_ITEMS` (`ShelfBlockEntity`).
pub const MAX_ITEMS: usize = 3;

/// `ShelfBlock` as the [`SideChainPartBlock`] implementor. `getMaxChainLength`
/// is 3 (`ShelfBlock`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ShelfBlock;

/// `BlockTags.WOODEN_SHELVES` membership by block name. The `_shelf` suffix
/// gates the tag lookup, so the per-write check stays cheap for other blocks.
pub fn is_shelf(name: &str) -> bool {
    name.ends_with("_shelf")
        && mc_data::block::Block::from_name(name).is_some_and(|b| b.is_in_tag("minecraft:wooden_shelves"))
}

impl SideChainPartBlock for ShelfBlock {
    /// `getSideChainPart` (`ShelfBlock`). The property is on every
    /// shelf state (`blocks.json` `property_keys`); `unconnected` is the
    /// registered default and is only reached for a value outside the set.
    fn side_chain_part(&self, state: BlockState) -> SideChainPart {
        prop(state, "side_chain").and_then(SideChainPart::from_name).unwrap_or(SideChainPart::Unconnected)
    }

    /// `setSideChainPart` (`ShelfBlock`).
    fn set_side_chain_part(&self, state: BlockState, part: SideChainPart) -> BlockState {
        set(state, "side_chain", part.name())
    }

    /// `getFacing` (`ShelfBlock`).
    fn facing_of(&self, state: BlockState) -> u8 {
        prop(state, "facing").and_then(dir::from_name).unwrap_or(dir::NORTH)
    }

    /// `isConnectable` (`ShelfBlock`): a wooden shelf that is
    /// powered.
    fn is_connectable(&self, state: BlockState) -> bool {
        state.block().is_in_tag("minecraft:wooden_shelves") && prop(state, "powered") == Some("true")
    }

    /// `getMaxChainLength` (`ShelfBlock`).
    fn max_chain_length(&self) -> i32 {
        3
    }
}

/// `ShelfBlockEntity` runtime state (`ShelfBlockEntity`): three item
/// slots and the `align_items_to_bottom` flag.
#[derive(Clone, Debug)]
pub struct ShelfBlockEntity {
    items: Vec<ItemStack>,
    align_items_to_bottom: bool,
}

impl Default for ShelfBlockEntity {
    fn default() -> Self {
        Self::empty()
    }
}

/// A `boolean` read from an NBT byte, as `ValueInput.getBooleanOr` does.
fn tag_bool(t: &Tag) -> Option<bool> {
    match t {
        Tag::Byte(v) => Some(*v != 0),
        _ => None,
    }
}

impl ShelfBlockEntity {
    /// A fresh shelf: three empty slots (`NonNullList.withSize(3, EMPTY)`,
    /// ), the flag false.
    pub fn empty() -> Self {
        Self { items: vec![empty_stack(); MAX_ITEMS], align_items_to_bottom: false }
    }

    /// `loadAdditional` (`ShelfBlockEntity`): `items.clear()` resets
    /// the three slots to EMPTY (the list keeps its size, `NonNullList.clear`),
    /// `ContainerHelper.loadAllItems` fills the valid `Slot`s, and the flag
    /// reads `getBooleanOr(..., false)`.
    pub fn from_nbt(tag: &Compound) -> Self {
        Self {
            items: items_from_be(tag, MAX_ITEMS),
            align_items_to_bottom: tag.get("align_items_to_bottom").and_then(tag_bool).unwrap_or(false),
        }
    }

    /// `saveAdditional`, which `getUpdateTag` repeats:
    /// the `Items` list (always present, empties skipped, `ContainerHelper
    /// .saveAllItems(.., true)`) and `align_items_to_bottom` as a byte.
    pub fn to_nbt(&self) -> Compound {
        let mut tag = Compound::new();
        tag.insert("Items", Tag::List(items_to_be(&self.items)));
        tag.insert("align_items_to_bottom", Tag::Byte(self.align_items_to_bottom as i8));
        tag
    }

    /// `swapItemNoUpdate` (`ShelfBlockEntity`): the slot's stack comes
    /// out, then `held` goes in (both through the no-update paths).
    pub fn swap_item_no_update(&mut self, slot: usize, held: ItemStack) -> ItemStack {
        let retrieved = self.remove_item_no_update(slot);
        self.set_item_no_update(slot, held);
        retrieved
    }

    /// Whether slot `slot` holds an item (`ShelfBlockEntity.getItem(slot).isEmpty()` negated).
    pub fn slot_filled(&self, slot: usize) -> bool {
        self.items.get(slot).is_some_and(|s| !s.is_empty())
    }

    /// `getAlignItemsToBottom`.
    pub fn align_items_to_bottom(&self) -> bool {
        self.align_items_to_bottom
    }
}

impl ListBackedContainer for ShelfBlockEntity {
    fn items(&self) -> &Vec<ItemStack> {
        &self.items
    }

    fn items_mut(&mut self) -> &mut Vec<ItemStack> {
        &mut self.items
    }
}

/// Write `Items` + `align_items_to_bottom` into the chunk BE compound
/// (`saveAdditional`, `ShelfBlockEntity`), keeping the rest of the
/// stored compound.
fn persist(world: &mut World, pos: BlockPos, shelf: &ShelfBlockEntity, block_id: &str) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    let saved = shelf.to_nbt();
    for key in ["Items", "align_items_to_bottom"] {
        if let Some(value) = saved.get(key) {
            tag.insert(key, value.clone());
        }
    }
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register the shelf BE at `pos` if missing, loading from NBT
    /// (`ShelfBlock.newBlockEntity`, `ShelfBlock`).
    pub fn ensure_shelf(&mut self, pos: BlockPos) {
        if self.shelves.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let shelf = self.block_entity(pos).map(ShelfBlockEntity::from_nbt).unwrap_or_default();
        self.shelves.push((pos, shelf));
    }

    pub fn remove_shelf(&mut self, pos: BlockPos) {
        self.shelves.retain(|(p, _)| *p != pos);
    }

    pub fn shelf_entity(&self, pos: BlockPos) -> Option<&ShelfBlockEntity> {
        self.shelves.iter().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    pub fn shelf_entity_mut(&mut self, pos: BlockPos) -> Option<&mut ShelfBlockEntity> {
        self.shelves.iter_mut().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// `saveAdditional` into the chunk BE compound, so the level's generic
    /// `Containers.dropContents` spill (`BlockEntity.preRemoveSideEffects`,
    /// `BlockEntity`) reads the items the shelf holds right now.
    pub fn persist_shelf(&mut self, pos: BlockPos) {
        let Some(shelf) = self.shelf_entity(pos).cloned() else { return };
        persist(self, pos, &shelf, "minecraft:shelf");
    }

    /// Scan a freshly loaded chunk for shelf BEs (`minecraft:shelf`).
    pub fn register_shelves_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(|id| matches!(id, "minecraft:shelf" | "shelf")))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.shelves.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.shelves.push((p, ShelfBlockEntity::from_nbt(&tag)));
        }
    }

    /// Persist + drop shelf BEs whose chunk is about to unload.
    pub fn unload_shelves_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, ShelfBlockEntity, String)> = self
            .shelves
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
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
        self.shelves.retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

/// `ShelfBlock.onPlace` (`ShelfBlock`), run on every write: a
/// powered shelf joins the chains on either side of it, an unpowered one cuts
/// its links.
pub fn on_place(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState, old: BlockState) {
    if prop(state, "powered") == Some("true") {
        ShelfBlock.update_self_and_neighbors_on_powering_up(server, pos, state, old);
    } else {
        ShelfBlock.update_neighbors_after_powering_down(server, pos, state);
    }
}

/// `ShelfBlock.neighborChanged` (`ShelfBlock`): the powered state
/// follows the neighbour signal. Unpowering also clears the chain part; the
/// activation sound and the `BLOCK_ACTIVATE`/`BLOCK_DEACTIVATE` event follow the
/// write. The signal is the live `has_neighbor_signal` (`misc.rs` delegates to `redstone.rs`).
pub fn neighbor_changed(server: &mut impl LevelAccess, pos: BlockPos, state: BlockState) {
    let signal = misc::has_neighbor_signal(server, pos);
    if (prop(state, "powered") == Some("true")) == signal {
        return;
    }
    let mut new = set(state, "powered", if signal { "true" } else { "false" });
    if !signal {
        new = ShelfBlock.set_side_chain_part(new, SideChainPart::Unconnected);
    }
    server.set_block(pos, new, 3);
    let sound = if signal { "minecraft:block.shelf.activate" } else { "minecraft:block.shelf.deactivate" };
    server.broadcast_sound_at(pos, sound, 1.0, 1.0);
    let event = if signal { GameEvent::BLOCK_ACTIVATE } else { GameEvent::BLOCK_DEACTIVATE };
    server.game_event_at(event, pos, GameEventCtx::of_state(Some(new)));
}

/// `ShelfBlock.affectNeighborsAfterRemoval` (`ShelfBlock`): the
/// chain loses the removed shelf's two links. The comparator half
/// (`Containers.updateNeighboursAfterDestroy`) is not ported.
pub fn on_neighbors_after_removal(server: &mut impl LevelAccess, pos: BlockPos, old: BlockState) {
    ShelfBlock.update_neighbors_after_powering_down(server, pos, old);
}

/// `ShelfBlock.updateShape` (`ShelfBlock`): a waterlogged shelf
/// schedules its water retick on every neighbour update; the shape never changes.
pub fn update_shape(server: &mut impl crate::access::ShapeContext, pos: BlockPos, state: BlockState) -> BlockState {
    if prop(state, "waterlogged") == Some("true") {
        let delay = crate::fluid::tick_delay(server.dimension_spec(), FluidKind::WATER);
        server.schedule_fluid_tick(pos, FluidKind::WATER, delay);
    }
    state
}
