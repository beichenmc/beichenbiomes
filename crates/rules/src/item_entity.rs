//! `ItemEntity` stack rules: the merge, timer and lifetime decisions of the item entity, shared by the server's item
//! tick and `parity-probe item`, so the differential harness runs the code the server runs.
//!
//! Vanilla: `ItemEntity` (26.3). Physics (gravity, friction, buoyancy) is
//! `mc_physics::step_item_lane`; the scan box and the spawn motion are in `beichen-server`'s `gameplay::entities`.

/// `ItemEntity.LIFETIME` (`ItemEntity`): the age at which the item is discarded.
pub const LIFETIME: i32 = 6000;
/// `ItemEntity.INFINITE_PICKUP_DELAY`: never picked up, never counts down, never merges.
pub const INFINITE_PICKUP_DELAY: i32 = 32767;
/// `ItemEntity.INFINITE_LIFETIME`: never ages, never despawns, never merges.
pub const INFINITE_LIFETIME: i32 = -32768;
/// `ItemEntity.setDefaultPickUpDelay`.
pub const DEFAULT_PICKUP_DELAY: i32 = 10;

/// The merge-relevant state of one `ItemEntity`: its stack, its timers and whether it is alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stack {
    /// `getItem().getCount()`.
    pub count: i32,
    /// `getItem().getMaxStackSize()`.
    pub max_stack: i32,
    /// `pickupDelay` (`ItemEntity`).
    pub pickup_delay: i32,
    /// `age` (`ItemEntity`).
    pub age: i32,
    /// `isAlive()`: a discarded entity is never mergable.
    pub alive: bool,
}

/// `ItemEntity.isMergable()` (`ItemEntity`): alive, not never-pickup, not infinite-lifetime, younger
/// than the lifespan, and not a full stack.
pub fn is_mergable(s: &Stack, lifespan: i32) -> bool {
    s.alive
        && s.pickup_delay != INFINITE_PICKUP_DELAY
        && s.age != INFINITE_LIFETIME
        && s.age < lifespan
        && s.count < s.max_stack
}

/// `ItemEntity.areMergable` (`ItemEntity`): the combined count must fit the OTHER stack's max, and the
/// two must be the same item with the same components.
pub fn are_mergable(this: &Stack, other: &Stack, same_item_same_components: bool) -> bool {
    if other.count + this.count > other.max_stack {
        false
    } else {
        same_item_same_components
    }
}

/// The count `ItemEntity.merge(toStack, fromStack, 64)` moves (`ItemEntity`): the target's room up to
/// `min(maxStack, 64)`, capped by the source's count.
pub fn merge_count(to_count: i32, to_max_stack: i32, from_count: i32) -> i32 {
    (to_max_stack.min(64) - to_count).min(from_count)
}

/// `ItemEntity.tryToMerge(other)` (`ItemEntity`) for one pair. `same_target` is
/// `Objects.equals(this.target, other.target)`. The bigger count is the target only when the other count is strictly
/// smaller: on a tie `other` is the target. Returns whether a merge was attempted.
pub fn try_merge(this: &mut Stack, other: &mut Stack, same_target: bool, same_item_same_components: bool) -> bool {
    if !(same_target && are_mergable(this, other, same_item_same_components)) {
        return false;
    }
    if other.count < this.count {
        merge(this, other);
    } else {
        merge(other, this);
    }
    true
}

/// `ItemEntity.merge(toItem, toStack, fromItem, fromStack)` (`ItemEntity`): the count moves, the
/// target's pickup delay becomes the max and its age the min. The source is discarded by the caller when it empties.
fn merge(to: &mut Stack, from: &mut Stack) {
    let delta = merge_count(to.count, to.max_stack, from.count);
    to.count += delta;
    from.count -= delta;
    to.pickup_delay = to.pickup_delay.max(from.pickup_delay);
    to.age = to.age.min(from.age);
}

/// `ItemEntity.tick` merge gate (`ItemEntity`): `tickCount % (moved ? 2 : 40) == 0`, where `moved` is
/// whether the block cell changed during this tick's move and `tick_count` is the post-increment tick count.
pub fn merge_due(tick_count: i32, moved: bool) -> bool {
    let rate = if moved { 2 } else { 40 };
    tick_count % rate == 0
}

/// `ItemEntity.tick` despawn (`ItemEntity`): `age >= LIFETIME` (here the spigot lifespan), unless the
/// age is infinite.
pub fn despawns(age: i32, lifespan: i32) -> bool {
    age != INFINITE_LIFETIME && age >= lifespan
}

/// The pickup countdown (`ItemEntity`): decrements unless zero or never-pickup.
pub fn count_down_pickup(pickup_delay: i32) -> i32 {
    if pickup_delay > 0 && pickup_delay != INFINITE_PICKUP_DELAY {
        pickup_delay - 1
    } else {
        pickup_delay
    }
}

/// The age step (`ItemEntity`): increments unless infinite.
pub fn age_step(age: i32) -> i32 {
    if age != INFINITE_LIFETIME {
        age + 1
    } else {
        age
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(count: i32, pickup_delay: i32, age: i32) -> Stack {
        Stack { count, max_stack: 64, pickup_delay, age, alive: true }
    }

    #[test]
    fn tie_makes_the_other_stack_the_target() {
        // ItemEntity: `other.count < this.count` picks `this` as the target; a tie picks `other`.
        let mut this = s(10, 0, 0);
        let mut other = s(10, 0, 0);
        assert!(try_merge(&mut this, &mut other, true, true));
        assert_eq!((this.count, other.count), (0, 20), "tie: other is the target and takes this's stack");
    }

    #[test]
    fn smaller_other_is_merged_into_this() {
        let mut this = s(40, 0, 0);
        let mut other = s(5, 0, 0);
        assert!(try_merge(&mut this, &mut other, true, true));
        assert_eq!((this.count, other.count), (45, 0));
    }

    #[test]
    fn merge_takes_max_pickup_and_min_age() {
        // ItemEntity: pickup delay max, age min, on the target.
        let mut to = s(2, 0, 900);
        let mut from = s(1, 10, 100);
        assert!(try_merge(&mut to, &mut from, true, true));
        assert_eq!((to.count, to.pickup_delay, to.age, from.count), (3, 10, 100, 0));
    }

    #[test]
    fn combined_count_must_fit_the_other_max() {
        // ItemEntity: `other.count + this.count > other.max` refuses the merge.
        let mut this = s(40, 0, 0);
        let mut other = s(30, 0, 0);
        assert!(!try_merge(&mut this, &mut other, true, true));
        assert_eq!((this.count, other.count), (40, 30));
    }

    #[test]
    fn different_target_never_merges() {
        let mut this = s(1, 0, 0);
        let mut other = s(1, 0, 0);
        assert!(!try_merge(&mut this, &mut other, false, true));
    }

    #[test]
    fn merge_moves_at_most_the_target_room_capped_at_64() {
        // ItemEntity: min(min(toMax, 64) - toCount, fromCount).
        assert_eq!(merge_count(10, 64, 100), 54);
        assert_eq!(merge_count(10, 16, 100), 6);
        assert_eq!(merge_count(10, 64, 3), 3);
    }

    #[test]
    fn merge_gate_cadence() {
        // ItemEntity: a moving item merges every 2 ticks, a resting one every 40.
        assert!(merge_due(4, true));
        assert!(!merge_due(3, true));
        assert!(merge_due(40, false));
        assert!(!merge_due(20, false));
    }

    #[test]
    fn infinite_lifetime_never_despawns_or_merges() {
        assert!(!despawns(INFINITE_LIFETIME, LIFETIME));
        assert!(despawns(LIFETIME, LIFETIME));
        let never = Stack { count: 1, max_stack: 64, pickup_delay: 0, age: INFINITE_LIFETIME, alive: true };
        assert!(!is_mergable(&never, LIFETIME));
    }

    #[test]
    fn pickup_countdown_skips_never_pickup() {
        assert_eq!(count_down_pickup(10), 9);
        assert_eq!(count_down_pickup(0), 0);
        assert_eq!(count_down_pickup(INFINITE_PICKUP_DELAY), INFINITE_PICKUP_DELAY);
    }
}
