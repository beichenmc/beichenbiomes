//! `ListBackedContainer` — the `Container` half shared by the shelf-style block
//! entities, backed by a fixed `NonNullList<ItemStack>`
//! (`ListBackedContainer`, 26.2).
//!
//! The Java interface's default methods are the trait's default methods; an
//! implementor supplies its list (`items`/`items_mut`), its own container cap
//! (`max_stack_size`, `Container.getMaxStackSize()`), and its item gate
//! (`accepts_item_type`). `setChanged()` is not modelled here: a block
//! entity persists through its chunk compound on unload, as the lectern and
//! jukebox ports do.
//!
//! Vanilla's `ContainerHelper.removeItem` (`ContainerHelper`) and
//! `ItemStack.split`/`limitSize` (`ItemStack`) are
//! the list primitives below.

use mc_protocol::item::{DataComponent, ItemStack};

use crate::items_nbt::empty_stack;

/// `ItemStack.getMaxStackSize()` (`ItemStack`): the `max_stack_size`
/// component override, else the item's default, clamped to `1..=99`.
pub fn stack_max_stack_size(stack: &ItemStack) -> i32 {
    match stack.patch.get(mc_data::components::MAX_STACK_SIZE) {
        Some(DataComponent::Int(v)) => *v,
        _ => stack.item.max_stack_size() as i32,
    }
    .clamp(1, 99)
}

/// `ItemStack.split(amount)` (`ItemStack`): the source shrinks by
/// `min(amount, count)` and that many come out as a copy.
fn split(stack: &mut ItemStack, amount: i32) -> ItemStack {
    let taken = amount.min(stack.count);
    let mut out = stack.clone();
    out.count = taken;
    stack.count -= taken;
    out
}

/// `ContainerHelper.removeItem(List, slot, count)` (`ContainerHelper`):
/// takes up to `amount` from `items[slot]`, or the empty stack when the slot is
/// out of range, empty, or `amount <= 0`.
pub fn take_from_list(items: &mut [ItemStack], slot: usize, amount: i32) -> ItemStack {
    match items.get_mut(slot) {
        Some(stack) if !stack.is_empty() && amount > 0 => split(stack, amount),
        _ => empty_stack(),
    }
}

/// `ListBackedContainer` (`ListBackedContainer`) over an implementor's
/// backing list.
pub trait ListBackedContainer {
    /// `getItems()`: the backing list.
    fn items(&self) -> &Vec<ItemStack>;

    /// The backing list, mutably (`getItems().set/clear`).
    fn items_mut(&mut self) -> &mut Vec<ItemStack>;

    /// `Container.getMaxStackSize()` (`Container`): the container's
    /// own cap; blocks override it (the chiseled bookshelf holds one book).
    fn max_stack_size(&self) -> i32 {
        99
    }

    /// `acceptsItemType` (`ListBackedContainer:acceptsItemType`): true
    /// unless the block gates its contents.
    fn accepts_item_type(&self, _stack: &ItemStack) -> bool {
        true
    }

    /// `Container.getMaxStackSize(ItemStack)` (`Container`):
    /// `min(container cap, stack cap)`.
    fn max_stack_size_for(&self, stack: &ItemStack) -> i32 {
        self.max_stack_size().min(stack_max_stack_size(stack))
    }

    /// `count()` (`ListBackedContainer:count`): the non-empty slots.
    fn count(&self) -> i32 {
        self.items().iter().filter(|s| !s.is_empty()).count() as i32
    }

    /// `getContainerSize()` (`ListBackedContainer:getContainerSize`).
    fn container_size(&self) -> i32 {
        self.items().len() as i32
    }

    /// `clearContent()` (`ListBackedContainer:clearContent`): clears the
    /// backing list itself, as vanilla's `getItems().clear()` does.
    fn clear_content(&mut self) {
        self.items_mut().clear();
    }

    /// `isEmpty()` (`ListBackedContainer:isEmpty`): every slot empty.
    fn is_empty(&self) -> bool {
        self.items().iter().all(|s| s.is_empty())
    }

    /// `getItem(slot)` (`ListBackedContainer:getItem`).
    fn get_item(&self, slot: usize) -> &ItemStack {
        &self.items()[slot]
    }

    /// `removeItem(slot, count)` (`ListBackedContainer:removeItem`). The
    /// `setChanged()` on a non-empty take is the host's persistence concern.
    fn remove_item(&mut self, slot: usize, count: i32) -> ItemStack {
        take_from_list(self.items_mut(), slot, count)
    }

    /// `removeItemNoUpdate(slot)` (`ListBackedContainer:removeItemNoUpdate`):
    /// takes up to the container cap.
    fn remove_item_no_update(&mut self, slot: usize) -> ItemStack {
        let max = self.max_stack_size();
        take_from_list(self.items_mut(), slot, max)
    }

    /// `canPlaceItem(slot, stack)` (`ListBackedContainer:canPlaceItem`).
    fn can_place_item(&self, slot: usize, stack: &ItemStack) -> bool {
        self.accepts_item_type(stack)
            && (self.get_item(slot).is_empty() || self.get_item(slot).count < self.max_stack_size_for(stack))
    }

    /// `setItem(slot, stack)` (`ListBackedContainer:setItem`).
    fn set_item(&mut self, slot: usize, stack: ItemStack) {
        self.set_item_no_update(slot, stack);
    }

    /// `setItemNoUpdate(slot, stack)` (`ListBackedContainer:setItemNoUpdate`):
    /// stores the stack, then `limitSize(getMaxStackSize(stack))`
    /// (`ItemStack.limitSize`, `ItemStack`).
    fn set_item_no_update(&mut self, slot: usize, mut stack: ItemStack) {
        let max = self.max_stack_size_for(&stack);
        if !stack.is_empty() && stack.count > max {
            stack.count = max;
        }
        self.items_mut()[slot] = stack;
    }

    /// `Container.canAddItem` (`SimpleContainer.canAddItem`, `SimpleContainer`):
    /// some slot is empty, or holds the same item and components below its own
    /// `getMaxStackSize()`.
    fn can_add_item(&self, stack: &ItemStack) -> bool {
        self.items().iter().any(|target| {
            target.is_empty()
                || (crate::vault::same_item_same_components(target, stack)
                    && target.count < stack_max_stack_size(target))
        })
    }

    /// `SimpleContainer.addItem` (`SimpleContainer`): fill occupied
    /// slots of the same item first (`moveItemToOccupiedSlotsWithSameType`), then
    /// empty slots (`moveItemToEmptySlots`). Returns the remainder; `EMPTY` when
    /// every item fit.
    fn add_item(&mut self, stack: &ItemStack) -> ItemStack {
        if stack.is_empty() {
            return empty_stack();
        }
        let mut remaining = stack.clone();
        for slot in 0..self.container_size() as usize {
            if self.get_item(slot).is_empty()
                || !crate::vault::same_item_same_components(self.get_item(slot), &remaining)
            {
                continue;
            }
            let max = self.max_stack_size_for(&remaining);
            let target_count = self.get_item(slot).count;
            let moved = remaining.count.min(max - target_count);
            if moved > 0 {
                self.items_mut()[slot].count = target_count + moved;
                remaining.count -= moved;
            }
            if remaining.is_empty() {
                return empty_stack();
            }
        }
        for slot in 0..self.container_size() as usize {
            if !self.get_item(slot).is_empty() {
                continue;
            }
            let moved = remaining.count.min(self.max_stack_size_for(&remaining));
            let mut placed = remaining.clone();
            placed.count = moved;
            self.items_mut()[slot] = placed;
            remaining.count -= moved;
            if remaining.is_empty() {
                return empty_stack();
            }
        }
        remaining
    }

    /// `Container.countItem` (`Container`): the total count of `item`.
    fn count_item(&self, item: mc_data::item::Item) -> i32 {
        self.items().iter().filter(|s| s.item == item).map(|s| s.count).sum()
    }

    /// `Container.hasAnyMatching` (`Container`).
    fn has_any_matching(&self, predicate: &dyn Fn(&ItemStack) -> bool) -> bool {
        self.items().iter().any(|s| predicate(s))
     }
 }

#[cfg(test)]
mod tests {
    use super::*;

    struct Slots(Vec<ItemStack>);

    impl ListBackedContainer for Slots {
        fn items(&self) -> &Vec<ItemStack> {
            &self.0
        }
        fn items_mut(&mut self) -> &mut Vec<ItemStack> {
            &mut self.0
        }
    }

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack { item: mc_data::item::Item::from_name(name).expect("item"), count, patch: Default::default() }
    }

    #[test]
    fn add_item_merges_into_occupied_slots_then_fills_empty_ones() {
        let mut c = Slots(vec![stack("minecraft:wheat_seeds", 60), empty_stack(), empty_stack()]);
        let rest = c.add_item(&stack("minecraft:wheat_seeds", 70));
        assert_eq!(c.get_item(0).count, 64, "the occupied slot tops up to 64 first");
        assert_eq!(c.get_item(1).count, 64, "the next empty slot takes a full stack");
        assert_eq!(c.get_item(2).count, 2, "the rest goes to the last slot");
        assert!(rest.is_empty(), "everything fit");
    }

    #[test]
    fn add_item_returns_the_remainder_when_full() {
        let mut c = Slots(vec![stack("minecraft:wheat_seeds", 64)]);
        let rest = c.add_item(&stack("minecraft:wheat_seeds", 5));
        assert_eq!(rest.count, 5);
        assert!(!c.can_add_item(&stack("minecraft:wheat_seeds", 1)));
    }

    #[test]
    fn count_item_sums_matching_slots() {
        let c = Slots(vec![stack("minecraft:bone_meal", 3), stack("minecraft:wheat", 9), stack("minecraft:bone_meal", 4)]);
        assert_eq!(c.count_item(mc_data::item::Item::from_name("minecraft:bone_meal").unwrap()), 7);
        assert!(c.has_any_matching(&|s: &ItemStack| s.item == mc_data::item::Item::from_name("minecraft:wheat").unwrap()));
    }
 }
