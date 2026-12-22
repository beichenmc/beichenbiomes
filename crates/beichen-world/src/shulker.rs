//! Shulker-box block entity — port of
//! `ShulkerBoxBlockEntity`
//! (26.1): 27 slots, the open-count/lid animation state machine
//! (`CLOSED`/`OPENING`/`OPENED`/`CLOSING`) and the block-event contract
//! (`EVENT_SET_OPEN_COUNT = 1`).
//!
//! Persistence uses the chunk's stored BE compound (`Items`). Runtime state
//! lives in [`World::shulker_boxes`], the per-level ticking-BE list.
//!
//! Not ported here: `moveCollidedEntities` (the lid pushes entities out of
//! the opening box) — the world crate has no entity-store access; the
//! server can add it through `LevelAccess` if a mode needs it.

use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use crate::access::LevelAccess;
use crate::behavior::{update_neighbour_shapes, update_neighbors_at};
use crate::items_nbt::{empty_stack, items_from_be, items_to_be};
use crate::state::World;
use crate::update::flags;

/// `ShulkerBoxBlockEntity.CONTAINER_SIZE` / `EVENT_SET_OPEN_COUNT` /
/// `OPENING_TICK_LENGTH`.
pub const CONTAINER_SIZE: usize = 27;
pub const EVENT_SET_OPEN_COUNT: i32 = 1;
pub const OPENING_TICK_LENGTH: i32 = 10;

/// `ShulkerBoxBlockEntity.AnimationStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimationStatus {
    Closed,
    Opening,
    Opened,
    Closing,
}

/// Runtime `ShulkerBoxBlockEntity`.
#[derive(Clone, Debug)]
pub struct ShulkerBox {
    /// `itemStacks`, size 27.
    pub items: [ItemStack; CONTAINER_SIZE],
    /// `openCount`.
    pub open_count: i32,
    pub animation_status: AnimationStatus,
    /// `progress` / `progressOld`.
    pub progress: f32,
    pub progress_old: f32,
}

impl ShulkerBox {
    pub fn empty() -> Self {
        Self {
            items: std::array::from_fn(|_| empty_stack()),
            open_count: 0,
            animation_status: AnimationStatus::Closed,
            progress: 0.0,
            progress_old: 0.0,
        }
    }

    /// `loadFromTag` (`ShulkerBoxBlockEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut s = Self::empty();
        s.items = items_from_be(tag, CONTAINER_SIZE).try_into().expect("27 slots");
        s
    }

    /// `triggerEvent` (`ShulkerBoxBlockEntity`).
    pub fn trigger_event(&mut self, b0: i32, b1: i32) -> bool {
        if b0 == EVENT_SET_OPEN_COUNT {
            self.open_count = b1;
            if b1 == 0 {
                self.animation_status = AnimationStatus::Closing;
            } else if b1 == 1 {
                self.animation_status = AnimationStatus::Opening;
            }
            true
        } else {
            false
        }
    }

    /// `startOpen` (`ShulkerBoxBlockEntity`) — increments the
    /// open count and returns the new value for the `blockEvent` send.
    pub fn start_open(&mut self) -> i32 {
        if self.open_count < 0 {
            self.open_count = 0;
        }
        self.open_count += 1;
        self.open_count
    }

    /// `stopOpen` (`ShulkerBoxBlockEntity`): `openCount--`, `None` when it is already
    /// zero. Vanilla guards the whole body behind `!this.remove`, so a box whose block
    /// entity a menu outlived is never decremented; the port's fresh runtime box at the same
    /// position must stay at zero rather than wrap to `-1` — the block event carries `count as u8`
    /// so `-1` reaches the client as `255` and inverts every later open.
    pub fn stop_open(&mut self) -> Option<i32> {
        if self.open_count <= 0 {
            return None;
        }
        self.open_count -= 1;
        Some(self.open_count)
    }

    /// `getProgress(a)` — `Mth.lerp(a, progressOld, progress)`.
    pub fn get_progress(&self, a: f32) -> f32 {
        self.progress_old + a * (self.progress - self.progress_old)
    }
}

/// `ShulkerBoxBlockEntity.tick` → `updateAnimation`
/// (`ShulkerBoxBlockEntity`). Returns true when the BE changed
/// (`doNeighborUpdates` ran).
pub fn tick<A: LevelAccess>(access: &mut A, pos: BlockPos, shulker: &mut ShulkerBox) -> bool {
    shulker.progress_old = shulker.progress;
    let mut neighbors = false;
    match shulker.animation_status {
        AnimationStatus::Closed => shulker.progress = 0.0,
        AnimationStatus::Opening => {
            shulker.progress += 0.1;
            if shulker.progress_old == 0.0 {
                neighbors = true;
            }
            if shulker.progress >= 1.0 {
                shulker.animation_status = AnimationStatus::Opened;
                shulker.progress = 1.0;
                neighbors = true;
            }
        }
        AnimationStatus::Opened => shulker.progress = 1.0,
        AnimationStatus::Closing => {
            shulker.progress -= 0.1;
            if shulker.progress_old == 1.0 {
                neighbors = true;
            }
            if shulker.progress <= 0.0 {
                shulker.animation_status = AnimationStatus::Closed;
                shulker.progress = 0.0;
                neighbors = true;
            }
        }
    }
    if neighbors {
        let state = access.get_block(pos);
        // `doNeighborUpdates`: `state.updateNeighbourShapes(level, pos, 3)`
        // then `level.updateNeighborsAt(pos, block)`.
        update_neighbour_shapes(access, pos, state, 3, flags::UPDATE_LIMIT - 1);
        update_neighbors_at(access, pos, state.block());
    }
    neighbors
}

/// Write `Items` into the chunk BE compound (`saveAdditional`,
/// `ShulkerBoxBlockEntity`).
pub fn persist(world: &mut World, pos: BlockPos, s: &ShulkerBox) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String("minecraft:shulker_box".into()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    if s.items.iter().any(|item| !item.is_empty()) {
        tag.insert("Items", Tag::List(items_to_be(&s.items)));
    } else {
        tag.remove("Items");
    }
    world.set_block_entity(pos, tag);
}

/// Is this block name a shulker box (any dye variant)?
pub fn is_shulker_box(name: &str) -> bool {
    name == "minecraft:shulker_box" || name.ends_with("_shulker_box")
}

impl World {
    /// Register a shulker box at `pos` if missing, loading from NBT.
    pub fn ensure_shulker_box(&mut self, pos: BlockPos) {
        if self.shulker_boxes.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let s = self
            .block_entity(pos)
            .map(ShulkerBox::from_nbt)
            .unwrap_or_else(ShulkerBox::empty);
        self.shulker_boxes.push((pos, s));
    }

    pub fn remove_shulker_box(&mut self, pos: BlockPos) {
        self.shulker_boxes.retain(|(p, _)| *p != pos);
    }

    pub fn shulker_box(&self, pos: BlockPos) -> Option<&ShulkerBox> {
        self.shulker_boxes.iter().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    pub fn shulker_box_mut(&mut self, pos: BlockPos) -> Option<&mut ShulkerBox> {
        self.shulker_boxes.iter_mut().find(|(p, _)| *p == pos).map(|(_, s)| s)
    }

    /// Scan a freshly loaded chunk for shulker-box BEs.
    pub fn register_shulkers_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            is_shulker_box(id) || id == "shulker_box"
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.shulker_boxes.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.shulker_boxes.push((p, ShulkerBox::from_nbt(&tag)));
        }
    }

    /// Persist + drop shulker boxes whose chunk is about to unload.
    pub fn unload_shulkers_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, ShulkerBox)> = self
            .shulker_boxes
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, s)| (*p, s.clone()))
            .collect();
        for (p, s) in &going {
            persist(self, *p, s);
        }
        self.shulker_boxes
            .retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;

    #[test]
    fn animation_state_machine() {
        let mut s = ShulkerBox::empty();
        assert_eq!(s.animation_status, AnimationStatus::Closed);
        assert!(s.trigger_event(1, 1));
        assert_eq!(s.animation_status, AnimationStatus::Opening);
        assert!(!s.trigger_event(2, 0));
        // 10 opening ticks to 1.0.
        let mut ticks = 0;
        loop {
            let changed = {
                // Drive the state machine without a LevelAccess: the
                // neighbor half is what needs `A`, so inline the transition.
                s.progress_old = s.progress;
                match s.animation_status {
                    AnimationStatus::Opening => {
                        s.progress += 0.1;
                        if s.progress >= 1.0 {
                            s.animation_status = AnimationStatus::Opened;
                            s.progress = 1.0;
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            };
            ticks += 1;
            if changed || s.animation_status == AnimationStatus::Opened {
                break;
            }
            assert!(ticks < 20);
        }
        assert_eq!(s.animation_status, AnimationStatus::Opened);
        assert!((s.progress - 1.0).abs() < 1e-6);
        assert!(s.trigger_event(1, 0));
        assert_eq!(s.animation_status, AnimationStatus::Closing);
    }

    #[test]
    fn items_roundtrip() {
        let mut s = ShulkerBox::empty();
        s.items[3] = ItemStack {
            item: Item::from_name("minecraft:diamond").unwrap(),
            count: 5,
            patch: Default::default(),
        };
        let mut tag = Compound::new();
        tag.insert("Items", Tag::List(items_to_be(&s.items)));
        let back = ShulkerBox::from_nbt(&tag);
        assert_eq!(back.items[3].item.name(), "minecraft:diamond");
        assert_eq!(back.items[3].count, 5);
    }
}
