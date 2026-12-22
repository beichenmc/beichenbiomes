//! Campfire block entity — port of
//! `CampfireBlockEntity` (26.1).
//!
//! Persistence uses the chunk's stored BE compound (`Items`, `CookingTimes`,
//! `CookingTotalTimes`). Runtime state lives in [`World::campfires`], the
//! per-level ticking-BE list. The lit/unlit choice between `cookTick` and
//! `cooldownTick` is `CampfireBlock.getTicker` (`CampfireBlock`).

use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::ItemStack;

use crate::access::LevelAccess;
use crate::items_nbt::{empty_stack, items_from_be, items_to_be};
use crate::state::World;
use crate::update::flags;

/// `CampfireBlockEntity.NUM_SLOTS` / `BURN_COOL_SPEED`.
pub const NUM_SLOTS: usize = 4;
const BURN_COOL_SPEED: i32 = 2;

/// `RecipeManager.CachedCheck<SingleRecipeInput, CampfireCookingRecipe>` for
/// the campfire tick — implemented by the server over
/// `beichen-menu::cooking`.
pub trait CampfireRecipes {
    /// `getRecipeFor(...).map(r -> r.value().assemble(input))` — the cooked
    /// result, or `None` when no campfire recipe matches (the BE then drops
    /// the input itself).
    fn cooked_result(&self, input: &ItemStack) -> Option<ItemStack>;
    /// `CampfireCookingRecipe.cookingTime()` for `placeFood`.
    fn cooking_time(&self, input: &ItemStack) -> Option<i32>;
}

/// Runtime `CampfireBlockEntity`.
#[derive(Clone, Debug)]
pub struct Campfire {
    /// `items`, size 4.
    pub items: [ItemStack; NUM_SLOTS],
    /// `cookingProgress[4]`.
    pub cooking_progress: [i32; NUM_SLOTS],
    /// `cookingTime[4]`.
    pub cooking_time: [i32; NUM_SLOTS],
}

impl Campfire {
    pub fn empty() -> Self {
        Self {
            items: std::array::from_fn(|_| empty_stack()),
            cooking_progress: [0; NUM_SLOTS],
            cooking_time: [0; NUM_SLOTS],
        }
    }

    /// `loadAdditional` (`CampfireBlockEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut c = Self::empty();
        c.items = items_from_be(tag, NUM_SLOTS).try_into().expect("4 slots");
        if let Some(Tag::IntArray(v)) = tag.get("CookingTimes") {
            for (i, n) in v.iter().take(NUM_SLOTS).enumerate() {
                c.cooking_progress[i] = *n;
            }
        }
        if let Some(Tag::IntArray(v)) = tag.get("CookingTotalTimes") {
            for (i, n) in v.iter().take(NUM_SLOTS).enumerate() {
                c.cooking_time[i] = *n;
            }
        }
        c
    }

    /// `placeFood` (`CampfireBlockEntity`): first empty slot,
    /// recipe-gated; returns false when the campfire is full or no recipe
    /// matches.
    pub fn place_food<R: CampfireRecipes>(&mut self, stack: &ItemStack, recipes: &R) -> bool {
        for slot in 0..NUM_SLOTS {
            if self.items[slot].is_empty() {
                let Some(time) = recipes.cooking_time(stack) else { return false };
                self.cooking_time[slot] = time;
                self.cooking_progress[slot] = 0;
                let mut one = stack.clone();
                one.count = 1;
                self.items[slot] = one;
                return true;
            }
        }
        false
    }
}

/// `CampfireBlockEntity.cookTick`. Returns true when the BE's
/// NBT should be rewritten (`setChanged`).
pub fn cook_tick<A: LevelAccess, R: CampfireRecipes>(
    access: &mut A,
    pos: BlockPos,
    campfire: &mut Campfire,
    recipes: &R,
) -> bool {
    let mut changed = false;
    for slot in 0..NUM_SLOTS {
        if campfire.items[slot].is_empty() {
            continue;
        }
        changed = true;
        campfire.cooking_progress[slot] += 1;
        if campfire.cooking_progress[slot] >= campfire.cooking_time[slot] {
            let input = campfire.items[slot].clone();
            let result = recipes.cooked_result(&input).unwrap_or(input);
            // `Containers.dropItemStack(level, x, y, z, result)` — the raw
            // block coordinates, then `sendBlockUpdated(pos, state, state, 3)`.
            access.drop_item_stack_at(pos, result);
            campfire.items[slot] = empty_stack();
            let state = access.get_block(pos);
            let _ = access.set_block(pos, state, flags::UPDATE_ALL);
        }
    }
    changed
}

/// `CampfireBlockEntity.cooldownTick`.
pub fn cooldown_tick(campfire: &mut Campfire) -> bool {
    let mut changed = false;
    for slot in 0..NUM_SLOTS {
        if campfire.cooking_progress[slot] > 0 {
            changed = true;
            campfire.cooking_progress[slot] =
                (campfire.cooking_progress[slot] - BURN_COOL_SPEED).clamp(0, campfire.cooking_time[slot]);
        }
    }
    changed
}

/// `CampfireBlockEntity.preRemoveSideEffects` spills the four slots, including
/// empty ones (the container drop routine picks a position before splitting).
/// Consume the live slots directly rather than serializing them and reading
/// them back. A stored campfire may not have been promoted to a ticker yet.
pub fn pre_remove_side_effects(level: &mut impl LevelAccess, pos: BlockPos) {
    let world = level.world_mut();
    let items = if let Some(c) = world.campfire_mut(pos) {
        std::mem::replace(&mut c.items, std::array::from_fn(|_| empty_stack()))
    } else {
        world.block_entity(pos).map(Campfire::from_nbt).unwrap_or_else(Campfire::empty).items
    };
    for stack in items {
        level.drop_item_stack_at(pos, stack);
    }
}

/// Write `Items`/`CookingTimes`/`CookingTotalTimes` into the chunk BE
/// compound (`saveAdditional`).
pub fn persist(world: &mut World, pos: BlockPos, c: &Campfire) {
    let mut tag = world.block_entity(pos).cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String("minecraft:campfire".into()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    tag.insert("Items", Tag::List(items_to_be(&c.items)));
    tag.insert("CookingTimes", Tag::IntArray(c.cooking_progress.to_vec()));
    tag.insert("CookingTotalTimes", Tag::IntArray(c.cooking_time.to_vec()));
    world.set_block_entity(pos, tag);
}

/// `Items` list for the campfire (also used by the soup/`getUpdateTag` path).
pub fn items_list(c: &Campfire) -> List {
    items_to_be(&c.items)
}

impl World {
    /// Register a campfire BE at `pos` if missing, loading from NBT.
    pub fn ensure_campfire(&mut self, pos: BlockPos) {
        if self.campfires.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let c = self.block_entity(pos).map(Campfire::from_nbt).unwrap_or_else(Campfire::empty);
        self.campfires.push((pos, c));
    }

    pub fn remove_campfire(&mut self, pos: BlockPos) {
        self.campfires.retain(|(p, _)| *p != pos);
    }

    pub fn campfire(&self, pos: BlockPos) -> Option<&Campfire> {
        self.campfires.iter().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    pub fn campfire_mut(&mut self, pos: BlockPos) -> Option<&mut Campfire> {
        self.campfires.iter_mut().find(|(p, _)| *p == pos).map(|(_, c)| c)
    }

    /// Scan a freshly loaded chunk for campfire BEs.
    pub fn register_campfires_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            id == "minecraft:campfire" || id == "campfire"
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.campfires.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.campfires.push((p, Campfire::from_nbt(&tag)));
        }
    }

    /// Persist + drop campfire BEs whose chunk is about to unload.
    pub fn unload_campfires_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, Campfire)> = self
            .campfires
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, c)| (*p, c.clone()))
            .collect();
        for (p, c) in &going {
            persist(self, *p, c);
        }
        self.campfires.retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;

    struct TestRecipes;
    impl CampfireRecipes for TestRecipes {
        fn cooked_result(&self, input: &ItemStack) -> Option<ItemStack> {
            (input.item.name() == "minecraft:porkchop").then(|| ItemStack {
                item: Item::from_name("minecraft:cooked_porkchop").unwrap(),
                count: 1,
                patch: Default::default(),
            })
        }
        fn cooking_time(&self, input: &ItemStack) -> Option<i32> {
            (input.item.name() == "minecraft:porkchop").then_some(600)
        }
    }

    #[test]
    fn place_food_and_nbt_roundtrip() {
        let r = TestRecipes;
        let mut c = Campfire::empty();
        let pork = ItemStack {
            item: Item::from_name("minecraft:porkchop").unwrap(),
            count: 3,
            patch: Default::default(),
        };
        assert!(c.place_food(&pork, &r));
        assert_eq!(c.items[0].count, 1);
        assert_eq!(c.cooking_time[0], 600);
        // A non-campfire input is rejected.
        let stone = ItemStack {
            item: Item::from_name("minecraft:stone").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        let mut c2 = Campfire::empty();
        assert!(!c2.place_food(&stone, &r));
        // NBT round-trip.
        let mut tag = Compound::new();
        tag.insert("Items", Tag::List(items_to_be(&c.items)));
        tag.insert("CookingTimes", Tag::IntArray(c.cooking_progress.to_vec()));
        tag.insert("CookingTotalTimes", Tag::IntArray(c.cooking_time.to_vec()));
        let back = Campfire::from_nbt(&tag);
        assert_eq!(back.cooking_time[0], 600);
        assert_eq!(back.items[0].item.name(), "minecraft:porkchop");
    }

    #[test]
    fn cooldown_halves_progress() {
        let mut c = Campfire::empty();
        c.cooking_progress[0] = 5;
        c.cooking_time[0] = 600;
        assert!(cooldown_tick(&mut c));
        assert_eq!(c.cooking_progress[0], 3);
    }
}
