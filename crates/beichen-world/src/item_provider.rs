//! `net.minecraft.world.item.ItemProvider` and its implementations
//! (`ArrayItemProvider`, `ArrayItemProvider.Cycled`, and
//! `ItemProvider.FallbackItemProvider`).
//!
//! An item provider is a cursor over a list of stacks that a slot-filling
//! loop consumes one stack at a time (`SlotCollection.replaceSlotItems`).
//! Vanilla's `next()` and `peek()` throw `NoSuchElementException` once the
//! provider is exhausted; here they return `None`. Callers test `has_next()`
//! first, as vanilla callers do.

use mc_protocol::item::ItemStack;

/// `ItemProvider`.
///
/// `or_else_provide` consumes `self`, so the trait is not object-safe; the
/// other methods are callable through `dyn ItemProvider`.
pub trait ItemProvider {
    fn has_next(&self) -> bool;

    fn restart(&mut self);

    /// `next()`. `None` where vanilla throws `NoSuchElementException`.
    fn next_item(&mut self) -> Option<ItemStack>;

    /// `peek()`. `None` where vanilla throws `NoSuchElementException`.
    fn peek_item(&mut self) -> Option<ItemStack>;

    /// Advances to the first stack the predicate accepts. Returns whether one
    /// was found; the cursor is left on it when it is.
    fn find_next(&mut self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool;

    fn find_next_non_empty(&mut self) -> bool {
        self.find_next(&mut |stack| !stack.is_empty())
    }

    fn or_else_provide(self, fallback_item: ItemStack) -> FallbackItemProvider<Self>
    where
        Self: Sized,
    {
        FallbackItemProvider::new(self, fallback_item)
    }
}

/// `ArrayItemProvider` (built by `of`) and `ArrayItemProvider.Cycled` (built
/// by `cycle`).
///
/// Vanilla's `Cycled` overrides three methods: `hasNext` (any non-empty array
/// suffices), `computeNextItem` (the index wraps), and `findNext` (the scan
/// wraps). The `cycled` flag selects those branches.
#[derive(Debug, Clone)]
pub struct ArrayItemProvider {
    items: Vec<ItemStack>,
    position: usize,
    peeked: Option<ItemStack>,
    cycled: bool,
}

impl ArrayItemProvider {
    /// `ItemProvider.of(ItemStack...)`.
    pub fn of(items: Vec<ItemStack>) -> Self {
        Self::new(items, false)
    }

    /// `ItemProvider.cycle(ItemStack...)`.
    pub fn cycle(items: Vec<ItemStack>) -> Self {
        Self::new(items, true)
    }

    fn new(items: Vec<ItemStack>, cycled: bool) -> Self {
        Self {
            items,
            position: 0,
            peeked: None,
            cycled,
        }
    }

    /// Callers have checked `has_next()`, so a cycled array is non-empty here.
    fn compute_next_item(&self) -> ItemStack {
        let index = if self.cycled {
            self.position % self.items.len()
        } else {
            self.position
        };
        self.items[index].clone()
    }

    /// Moving the cursor discards a peeked stack, which belonged to the old
    /// position.
    fn set_position(&mut self, new_position: usize) {
        if self.position != new_position {
            self.position = new_position;
            self.peeked = None;
        }
    }
}

impl ItemProvider for ArrayItemProvider {
    fn has_next(&self) -> bool {
        if self.cycled {
            !self.items.is_empty()
        } else {
            self.position < self.items.len()
        }
    }

    fn restart(&mut self) {
        self.set_position(0);
    }

    fn next_item(&mut self) -> Option<ItemStack> {
        if !self.has_next() {
            return None;
        }
        let next = match self.peeked.take() {
            Some(peeked) => peeked,
            None => self.compute_next_item(),
        };
        self.position += 1;
        Some(next)
    }

    fn peek_item(&mut self) -> Option<ItemStack> {
        if !self.has_next() {
            return None;
        }
        if self.peeked.is_none() {
            self.peeked = Some(self.compute_next_item());
        }
        self.peeked.clone()
    }

    fn find_next(&mut self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool {
        if self.cycled {
            let len = self.items.len();
            for offset in 0..len {
                let index = (self.position + offset) % len;
                if predicate(&self.items[index]) {
                    self.set_position(self.position + offset);
                    return true;
                }
            }
            return false;
        }
        for index in self.position..self.items.len() {
            if predicate(&self.items[index]) {
                self.set_position(index);
                return true;
            }
        }
        false
    }
}

/// `ItemProvider.FallbackItemProvider`: yields the wrapped provider's stacks,
/// then the fallback stack forever. Its `has_next()` is always true.
#[derive(Debug, Clone)]
pub struct FallbackItemProvider<P> {
    provider: P,
    fallback_item: ItemStack,
    using_fallback: bool,
}

impl<P: ItemProvider> FallbackItemProvider<P> {
    pub fn new(provider: P, fallback_item: ItemStack) -> Self {
        Self {
            provider,
            fallback_item,
            using_fallback: false,
        }
    }

    /// Inherent, so it shadows the trait default. Vanilla's
    /// `FallbackItemProvider.orElseProvide` returns `this`: the new fallback
    /// is dropped and this provider's fallback stays in force.
    pub fn or_else_provide(self, _fallback_item: ItemStack) -> Self {
        self
    }
}

impl<P: ItemProvider> ItemProvider for FallbackItemProvider<P> {
    fn has_next(&self) -> bool {
        true
    }

    fn restart(&mut self) {
        self.provider.restart();
        self.using_fallback = false;
    }

    fn next_item(&mut self) -> Option<ItemStack> {
        if !self.using_fallback {
            if self.provider.has_next() {
                return self.provider.next_item();
            }
            self.using_fallback = true;
        }
        Some(self.fallback_item.clone())
    }

    fn peek_item(&mut self) -> Option<ItemStack> {
        if !self.using_fallback {
            if self.provider.has_next() {
                return self.provider.peek_item();
            }
            self.using_fallback = true;
        }
        Some(self.fallback_item.clone())
    }

    fn find_next(&mut self, predicate: &mut dyn FnMut(&ItemStack) -> bool) -> bool {
        if self.using_fallback {
            predicate(&self.fallback_item)
        } else if self.provider.find_next(predicate) {
            true
        } else if predicate(&self.fallback_item) {
            self.using_fallback = true;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;
    use mc_protocol::item::DataComponentPatch;

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack {
            item: Item::from_name(name).expect("known item"),
            count,
            patch: DataComponentPatch::default(),
        }
    }

    fn stone(count: i32) -> ItemStack {
        stack("minecraft:stone", count)
    }

    fn dirt(count: i32) -> ItemStack {
        stack("minecraft:dirt", count)
    }

    #[test]
    fn array_provider_yields_stacks_in_order_then_stops() {
        let mut provider = ArrayItemProvider::of(vec![stone(1), dirt(2)]);
        assert!(provider.has_next());
        assert_eq!(provider.next_item(), Some(stone(1)));
        assert_eq!(provider.next_item(), Some(dirt(2)));
        assert!(!provider.has_next());
        assert_eq!(provider.next_item(), None);
    }

    #[test]
    fn peek_does_not_advance_and_next_returns_the_peeked_stack() {
        let mut provider = ArrayItemProvider::of(vec![stone(1), dirt(2)]);
        assert_eq!(provider.peek_item(), Some(stone(1)));
        assert_eq!(provider.peek_item(), Some(stone(1)));
        assert_eq!(provider.next_item(), Some(stone(1)));
        assert_eq!(provider.next_item(), Some(dirt(2)));
    }

    #[test]
    fn find_next_non_empty_skips_empty_stacks() {
        let mut provider = ArrayItemProvider::of(vec![stone(0), dirt(3)]);
        assert!(provider.find_next_non_empty());
        assert_eq!(provider.next_item(), Some(dirt(3)));
    }

    #[test]
    fn find_next_without_a_match_leaves_the_cursor_and_returns_false() {
        let mut provider = ArrayItemProvider::of(vec![stone(0), dirt(0)]);
        assert!(!provider.find_next_non_empty());
        assert_eq!(provider.next_item(), Some(stone(0)));
    }

    #[test]
    fn restart_rewinds_and_keeps_a_peek_taken_at_the_start() {
        let mut provider = ArrayItemProvider::of(vec![stone(1), dirt(2)]);
        assert_eq!(provider.peek_item(), Some(stone(1)));
        provider.restart();
        assert_eq!(provider.next_item(), Some(stone(1)));
        provider.restart();
        assert_eq!(provider.next_item(), Some(stone(1)));
    }

    #[test]
    fn cycle_wraps_and_is_never_exhausted() {
        let mut provider = ArrayItemProvider::cycle(vec![stone(1), dirt(2)]);
        let drawn: Vec<ItemStack> = (0..5).map(|_| provider.next_item().unwrap()).collect();
        assert_eq!(drawn, vec![stone(1), dirt(2), stone(1), dirt(2), stone(1)]);
        assert!(provider.has_next());
    }

    #[test]
    fn cycle_of_nothing_has_no_next() {
        let mut provider = ArrayItemProvider::cycle(Vec::new());
        assert!(!provider.has_next());
        assert_eq!(provider.next_item(), None);
        assert_eq!(provider.peek_item(), None);
        assert!(!provider.find_next(&mut |_| true));
    }

    #[test]
    fn cycle_find_next_wraps_from_the_current_position() {
        let mut provider = ArrayItemProvider::cycle(vec![stone(3), dirt(0), stack("minecraft:gravel", 1)]);
        assert_eq!(provider.next_item(), Some(stone(3)));
        // Cursor is at index 1. The scan visits 1, 2, 0 and stops on stone at 0.
        assert!(provider.find_next(&mut |s| s.count == 3));
        assert_eq!(provider.next_item(), Some(stone(3)));
    }

    #[test]
    fn fallback_yields_the_provider_then_the_fallback_forever() {
        let mut provider = ArrayItemProvider::of(vec![stone(1)]).or_else_provide(dirt(9));
        assert!(provider.has_next());
        assert_eq!(provider.next_item(), Some(stone(1)));
        assert_eq!(provider.next_item(), Some(dirt(9)));
        assert_eq!(provider.next_item(), Some(dirt(9)));
        assert!(provider.has_next());
    }

    #[test]
    fn fallback_find_next_uses_the_fallback_when_the_provider_has_no_match() {
        let mut provider = ArrayItemProvider::of(vec![stone(0)]).or_else_provide(dirt(5));
        assert!(!provider.find_next(&mut |s| s.count == 7));
        assert!(provider.find_next(&mut |s| s.count == 5));
        assert_eq!(provider.next_item(), Some(dirt(5)));
    }

    #[test]
    fn fallback_restart_rewinds_the_provider_and_leaves_the_fallback() {
        let mut provider = ArrayItemProvider::of(vec![stone(1)]).or_else_provide(dirt(9));
        assert_eq!(provider.next_item(), Some(stone(1)));
        assert_eq!(provider.next_item(), Some(dirt(9)));
        provider.restart();
        assert_eq!(provider.next_item(), Some(stone(1)));
    }

    #[test]
    fn or_else_provide_on_a_fallback_keeps_the_first_fallback() {
        let provider = ArrayItemProvider::of(Vec::new()).or_else_provide(stone(1));
        let mut chained = provider.or_else_provide(dirt(2));
        assert_eq!(chained.next_item(), Some(stone(1)));
    }
}
