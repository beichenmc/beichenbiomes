//! Furnace-family block entity — port of
//! `AbstractFurnaceBlockEntity`
//! (26.1), shared by furnace / blast_furnace / smoker.
//!
//! Persistence uses the chunk's stored BE compound (`Items`,
//! `cooking_time_spent`, `cooking_total_time`, `lit_time_remaining`,
//! `lit_total_time`, `RecipesUsed`) — the same shape chests/brewing stands
//! use. Runtime state lives in [`World::furnaces`], the per-level
//! ticking-BE list.
//!
//! Recipe data (which family the entity cooks, the fuel table) lives in
//! `beichen-menu` (`cooking.rs`); the world crate calls it through the
//! [`CookingRecipes`] seam so it does not depend upward.

use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::ItemStack;

use crate::access::LevelAccess;
use crate::items_nbt::{empty_stack, items_from_be, items_to_be};
use crate::state::World;
use crate::update::flags;

/// `AbstractFurnaceBlockEntity.SLOT_*`.
pub const SLOT_INPUT: usize = 0;
pub const SLOT_FUEL: usize = 1;
pub const SLOT_RESULT: usize = 2;

/// `AbstractFurnaceBlockEntity.BURN_COOL_SPEED`.
pub const BURN_COOL_SPEED: i32 = 2;

/// One matched cooking recipe as the BE needs it
/// (`RecipeHolder<? extends AbstractCookingRecipe>`).
#[derive(Clone, Debug)]
pub struct CookingOutput {
    /// `RecipeHolder.id()` — `minecraft:<file stem>`.
    pub id: std::borrow::Cow<'static, str>,
    /// `AbstractCookingRecipe.cookingTime()`.
    pub cooking_time: i32,
    /// `AbstractCookingRecipe.experience()`.
    pub experience: f32,
    /// `AbstractCookingRecipe.assemble(input)`.
    pub result: ItemStack,
}

/// The recipe/fuel half of the furnace tick — implemented by the server
/// (`gameplay::furnace::VanillaRecipes`) over `beichen-menu::cooking`.
pub trait CookingRecipes {
    /// `RecipeManager.CachedCheck.getRecipeFor(input, level)` for this
    /// entity's `RecipeType`.
    fn find_recipe(&self, input: &ItemStack) -> Option<CookingOutput>;
    /// `FuelValues.burnDuration(stack)`.
    fn burn_duration(&self, fuel: &ItemStack) -> i32;
    /// `AbstractFurnaceBlockEntity.getSpeedMultiplier`: the
    /// fuel's `cooking_fuel` speed, 1.0 for a non-fuel stack.
    fn speed_multiplier(&self, fuel: &ItemStack) -> f32;
    /// `Item.getCraftingRemainder` (`Item`).
    fn crafting_remainder(&self, stack: &ItemStack) -> Option<ItemStack>;
}

/// Runtime `AbstractFurnaceBlockEntity` (items + timers + `recipesUsed`).
#[derive(Clone, Debug)]
pub struct Furnace {
    /// 0 input, 1 fuel, 2 result (`items`, size 3).
    pub items: [ItemStack; 3],
    /// `litTimeRemaining`.
    pub lit_time_remaining: i32,
    /// `litTotalTime`.
    pub lit_total_time: i32,
    /// `cookingTimer`.
    pub cooking_timer: i32,
    /// `cookingTotalTime`.
    pub cooking_total_time: i32,
    /// `speedMultiplier` (`AbstractFurnaceBlockEntity`): the lit fuel's
    /// cooking speed, 1.0 when nothing is burning.
    pub speed_multiplier: f32,
    /// `recipesUsed` — `ResourceKey<Recipe<?>>` → craft count, insertion
    /// order (`Reference2IntOpenHashMap` iteration order is not
    /// insertion-ordered in vanilla, but the XP sum is order-independent;
    /// keep insertion order for determinism). Ids are owned because they
    /// also round-trip through BE NBT; only the first craft of a given
    /// recipe allocates.
    pub recipes_used: Vec<(String, i32)>,
}

impl Furnace {
    pub fn empty() -> Self {
        Self {
            items: std::array::from_fn(|_| empty_stack()),
            lit_time_remaining: 0,
            lit_total_time: 0,
            cooking_timer: 0,
            cooking_total_time: 0,
            speed_multiplier: 1.0,
            recipes_used: Vec::new(),
        }
    }

    /// `loadAdditional` (`AbstractFurnaceBlockEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut f = Self::empty();
        f.items = items_from_be(tag, 3).try_into().expect("3 slots");
        f.cooking_timer = numeric_int(tag, "cooking_time_spent").unwrap_or(0);
        f.cooking_total_time = numeric_int(tag, "cooking_total_time").unwrap_or(0);
        f.lit_time_remaining = numeric_int(tag, "lit_time_remaining").unwrap_or(0);
        f.lit_total_time = numeric_int(tag, "lit_total_time").unwrap_or(0);
        f.speed_multiplier = numeric_float(tag, "speed_multiplier").unwrap_or(1.0);
        if let Some(Tag::Compound(map)) = tag.get("RecipesUsed") {
            for (id, v) in map.iter() {
                let n = match v {
                    Tag::Int(n) => *n,
                    Tag::Short(n) => *n as i32,
                    _ => continue,
                };
                f.recipes_used.push((id.to_string(), n));
            }
        }
        f
    }

    /// `recipesUsed.addTo(id, 1)` (`setRecipeUsed`).
    pub fn set_recipe_used(&mut self, id: &str) {
        match self.recipes_used.iter_mut().find(|(k, _)| k == id) {
            Some((_, n)) => *n += 1,
            None => self.recipes_used.push((id.to_string(), 1)),
        }
    }

    /// `AbstractFurnaceBlockEntity.setItem`: writes the slot,
    /// limits the size, and resets the cook timers when the input slot's
    /// stack identity changed. Returns true when `setChanged` fired.
    pub fn set_item<R: CookingRecipes>(
        &mut self,
        slot: usize,
        stack: ItemStack,
        recipes: &R,
    ) -> bool {
        let old = self.items[slot].clone();
        let same = !stack.is_empty() && same_item_same_components(&old, &stack);
        self.items[slot] = stack;
        let max = self.items[slot].item.max_stack_size() as i32;
        self.items[slot].count = self.items[slot].count.min(max.max(1));
        if slot == SLOT_INPUT && !same {
            self.cooking_total_time =
                total_cook_time(recipes, &self.items[SLOT_INPUT], self.speed_multiplier);
            self.cooking_timer = 0;
            return true;
        }
        false
    }

    /// `AbstractFurnaceBlockEntity.getRecipesToAwardAndPopExperience`
    /// : the awarded `(recipe id, experience)` pairs for the
    /// accumulated `recipesUsed` counts. The caller creates the XP orbs.
    pub fn recipes_to_award(&self) -> Vec<(&str, i32)> {
        self.recipes_used
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(id, n)| (id.as_str(), *n))
            .collect()
    }
}

/// `ItemStack.isSameItemSameComponents` — same item and identical patch.
/// (Effective components derive from the item, so equal items + equal
/// patches imply equal effective components.)
pub(crate) fn same_item_same_components(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item && a.patch == b.patch
}

/// `AbstractFurnaceBlockEntity.getTotalCookTime`: the recipe
/// time for the current input, scaled by the lit fuel's speed; the 200-tick
/// default when there is no recipe.
fn total_cook_time<R: CookingRecipes>(recipes: &R, input: &ItemStack, speed: f32) -> i32 {
    recipes
        .find_recipe(input)
        .map(|r| scaled_cook_time(r.cooking_time, speed))
        .unwrap_or(200)
}

/// `getTotalCookTime`: `speedMultiplier > 0 ? ceil(time / speed) : time`.
fn scaled_cook_time(cooking_time: i32, speed: f32) -> i32 {
    if speed > 0.0 {
        (cooking_time as f32 / speed).ceil() as i32
    } else {
        cooking_time
    }
}

/// `AbstractFurnaceBlockEntity.canBurn`.
fn can_burn(items: &[ItemStack; 3], burn_result: &ItemStack) -> bool {
    let result = &items[SLOT_RESULT];
    if result.is_empty() {
        return true;
    }
    if !same_item_same_components(result, burn_result) {
        return false;
    }
    let result_count = result.count + burn_result.count;
    // `entity.getMaxStackSize()` is the container cap (64); the item's own
    // cap is the generated `max_stack_size` component default.
    let max_result_count = 64.min(burn_result.item.max_stack_size() as i32);
    result_count <= max_result_count
}

/// `TagValueInput.getIntOr` (`TagValueInput`): any numeric tag
/// reads as an int, so a 26.2 `Short` timer still loads.
fn numeric_int(tag: &Compound, key: &str) -> Option<i32> {
    Some(match tag.get(key)? {
        Tag::Byte(v) => *v as i32,
        Tag::Short(v) => *v as i32,
        Tag::Int(v) => *v,
        Tag::Long(v) => *v as i32,
        Tag::Float(v) => *v as i32,
        Tag::Double(v) => *v as i32,
        _ => return None,
    })
}

/// `TagValueInput.getFloatOr`: any numeric tag reads as a float.
fn numeric_float(tag: &Compound, key: &str) -> Option<f32> {
    Some(match tag.get(key)? {
        Tag::Byte(v) => *v as f32,
        Tag::Short(v) => *v as f32,
        Tag::Int(v) => *v as f32,
        Tag::Long(v) => *v as f32,
        Tag::Float(v) => *v,
        Tag::Double(v) => *v as f32,
        _ => return None,
    })
}

/// `AbstractFurnaceBlockEntity.consumeFuel`. Leftover fuel
/// drops the remainder into the world; an emptied slot takes it.
fn consume_fuel<A: LevelAccess, R: CookingRecipes>(
    access: &mut A,
    pos: BlockPos,
    items: &mut [ItemStack; 3],
    recipes: &R,
) {
    let fuel_item = items[SLOT_FUEL].item;
    let remainder = recipes.crafting_remainder(&ItemStack {
        item: fuel_item,
        count: 1,
        patch: Default::default(),
    });
    shrink(&mut items[SLOT_FUEL], 1);
    if let Some(remainder) = remainder {
        if items[SLOT_FUEL].is_empty() {
            items[SLOT_FUEL] = remainder;
        } else {
            access.drop_item_stack_at(pos, remainder);
        }
    }
}

/// `AbstractFurnaceBlockEntity.canTakeItemThroughFace` on the
/// bottom face of the fuel slot: only `furnace_fuel_bottom_takeable`
/// (`water_bucket`, `bucket`) may come out.
pub fn fuel_takeable_from_bottom(stack: &ItemStack) -> bool {
    mc_data::tags::item_contains("minecraft:furnace_fuel_bottom_takeable", stack.item.0)
}

/// `AbstractFurnaceBlockEntity.burn`.
fn burn(items: &mut [ItemStack; 3], result: &ItemStack) {
    if items[SLOT_RESULT].is_empty() {
        items[SLOT_RESULT] = result.clone();
    } else {
        items[SLOT_RESULT].count += result.count;
    }
    // `inputItemStack.is(Items.WET_SPONGE) && fuel.is(Items.BUCKET)` →
    // water bucket in the fuel slot.
    if items[SLOT_INPUT].item.name() == "minecraft:wet_sponge"
        && items[SLOT_FUEL].item.name() == "minecraft:bucket"
        && !items[SLOT_FUEL].is_empty()
    {
        if let Some(wb) = mc_data::item::Item::from_name("minecraft:water_bucket") {
            items[SLOT_FUEL] = ItemStack { item: wb, count: 1, patch: Default::default() };
        }
    }
    shrink(&mut items[SLOT_INPUT], 1);
}

fn shrink(stack: &mut ItemStack, n: i32) {
    stack.count -= n;
    if stack.count <= 0 {
        *stack = empty_stack();
    }
}

/// `AbstractFurnaceBlockEntity.serverTick`. Returns true when
/// the BE's NBT should be rewritten (`setChanged`).
pub fn server_tick<A: LevelAccess, R: CookingRecipes>(
    access: &mut A,
    pos: BlockPos,
    f: &mut Furnace,
    recipes: &R,
) -> bool {
    let mut changed = false;
    let (was_lit, mut is_lit);
    if f.lit_time_remaining > 0 {
        was_lit = true;
        f.lit_time_remaining -= 1;
        is_lit = f.lit_time_remaining > 0;
    } else {
        was_lit = false;
        is_lit = false;
    }

    let has_ingredient = !f.items[SLOT_INPUT].is_empty();
    let has_fuel = !f.items[SLOT_FUEL].is_empty();
    if is_lit || (has_fuel && has_ingredient) {
        if has_ingredient {
            let recipe = recipes.find_recipe(&f.items[SLOT_INPUT]);
            if let Some(recipe) = recipe {
                if !recipe.result.is_empty() && can_burn(&f.items, &recipe.result) {
                    if !is_lit {
                        let new_lit_time = recipes.burn_duration(&f.items[SLOT_FUEL]);
                        f.lit_time_remaining = new_lit_time;
                        f.lit_total_time = new_lit_time;
                        f.speed_multiplier = recipes.speed_multiplier(&f.items[SLOT_FUEL]);
                        // : keep the progress fraction at the new speed.
                        if f.cooking_total_time > 0 && f.cooking_timer < f.cooking_total_time {
                            let completion_ratio =
                                f.cooking_timer as f32 / f.cooking_total_time as f32;
                            f.cooking_total_time =
                                scaled_cook_time(recipe.cooking_time, f.speed_multiplier);
                            f.cooking_timer =
                                (completion_ratio * f.cooking_total_time as f32).ceil() as i32;
                        }
                        if new_lit_time > 0 {
                            consume_fuel(access, pos, &mut f.items, recipes);
                            is_lit = true;
                            changed = true;
                        }
                    }
                    if is_lit {
                        f.cooking_timer += 1;
                        if f.cooking_timer >= f.cooking_total_time {
                            f.cooking_timer = 0;
                            f.cooking_total_time =
                                scaled_cook_time(recipe.cooking_time, f.speed_multiplier);
                            let result = recipe.result.clone();
                            burn(&mut f.items, &result);
                            f.set_recipe_used(&recipe.id);
                            changed = true;
                        }
                    } else {
                        f.cooking_timer = 0;
                    }
                } else {
                    f.cooking_timer = 0;
                }
            }
        } else {
            f.cooking_timer = 0;
        }
    } else if f.cooking_timer > 0 {
        f.cooking_timer = (f.cooking_timer - BURN_COOL_SPEED).clamp(0, f.cooking_total_time);
    }

    if was_lit != is_lit {
        changed = true;
        let mut state = access.get_block(pos);
        if let Some(ns) = state.with_property("lit", if is_lit { "true" } else { "false" }) {
            state = ns;
        }
        // `level.setBlock(pos, state, 3)` — UPDATE_NEIGHBORS|UPDATE_CLIENTS.
        // The stored compound must hold this state before the write: `set_block`'s arena journal snapshots
        // it, and the tick's own copy is not in `World::furnaces` while the tick runs. Lit toggles are rare
        // (one per fuel burn), so this is the only serialization the tick does.
        persist(access.world_mut(), pos, f, state.block().name());
        let _ = access.set_block(pos, state, flags::UPDATE_ALL);
    }
    changed
}

/// The compound a furnace-family block entity saves as: `Items`, the timers, the lit fuel's speed and `RecipesUsed`,
/// written over `stored` (its other keys are kept).
pub fn saved_compound(stored: Option<&Compound>, pos: BlockPos, f: &Furnace, block_id: &str) -> Compound {
    let mut tag = stored.cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String(block_id.to_string()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    tag.insert("cooking_time_spent", Tag::Int(f.cooking_timer));
    tag.insert("cooking_total_time", Tag::Int(f.cooking_total_time));
    tag.insert("lit_time_remaining", Tag::Int(f.lit_time_remaining));
    tag.insert("lit_total_time", Tag::Int(f.lit_total_time));
    tag.insert("speed_multiplier", Tag::Float(f.speed_multiplier));
    tag.insert("Items", Tag::List(items_to_be(&f.items)));
    let mut used = Compound::new();
    for (id, n) in &f.recipes_used {
        used.insert(id.as_str(), Tag::Int(*n));
    }
    tag.insert("RecipesUsed", Tag::Compound(used));
    tag
}

/// Write `Items`/timers/`RecipesUsed` into the chunk BE compound.
pub fn persist(world: &mut World, pos: BlockPos, f: &Furnace, block_id: &str) {
    let tag = saved_compound(world.block_entity(pos), pos, f, block_id);
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register a furnace-family BE at `pos` if missing, loading from NBT.
    pub fn ensure_furnace(&mut self, pos: BlockPos) {
        if self.furnaces.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let f = self.block_entity(pos).map(Furnace::from_nbt).unwrap_or_else(Furnace::empty);
        self.furnaces.push((pos, f));
    }

    pub fn remove_furnace(&mut self, pos: BlockPos) {
        self.furnaces.retain(|(p, _)| *p != pos);
    }

    pub fn furnace(&self, pos: BlockPos) -> Option<&Furnace> {
        self.furnaces.iter().find(|(p, _)| *p == pos).map(|(_, f)| f)
    }

    pub fn furnace_mut(&mut self, pos: BlockPos) -> Option<&mut Furnace> {
        self.wake_hoppers_near(pos);
        self.furnaces.iter_mut().find(|(p, _)| *p == pos).map(|(_, f)| f)
    }

    /// Scan a freshly loaded chunk for furnace-family BEs.
    pub fn register_furnaces_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id").is_some_and(|id| {
                            matches!(
                                id,
                                "minecraft:furnace"
                                    | "minecraft:blast_furnace"
                                    | "minecraft:smoker"
                                    | "furnace"
                                    | "blast_furnace"
                                    | "smoker"
                            )
                        })
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.furnaces.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.furnaces.push((p, Furnace::from_nbt(&tag)));
        }
    }

    /// Persist + drop furnace-family BEs whose chunk is about to unload.
    pub fn unload_furnaces_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, Furnace, String)> = self
            .furnaces
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, f)| {
                let id = self
                    .block_entity(*p)
                    .and_then(|t| t.get_str("id").map(|s| s.to_string()))
                    .unwrap_or_else(|| self.block_state(*p).block().name().to_string());
                (*p, f.clone(), id)
            })
            .collect();
        for (p, f, id) in &going {
            persist(self, *p, f, id);
        }
        self.furnaces.retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::item::Item;

    struct TestRecipes;
    impl CookingRecipes for TestRecipes {
        fn find_recipe(&self, input: &ItemStack) -> Option<CookingOutput> {
            if input.item.name() == "minecraft:iron_ore" {
                Some(CookingOutput {
                    id: std::borrow::Cow::Borrowed("minecraft:iron_ingot_from_smelting_iron_ore"),
                    cooking_time: 200,
                    experience: 0.7,
                    result: ItemStack {
                        item: Item::from_name("minecraft:iron_ingot").unwrap(),
                        count: 1,
                        patch: Default::default(),
                    },
                })
            } else {
                None
            }
        }
        fn burn_duration(&self, fuel: &ItemStack) -> i32 {
            if fuel.item.name() == "minecraft:coal" {
                1600
            } else {
                0
            }
        }
        fn speed_multiplier(&self, _fuel: &ItemStack) -> f32 {
            1.0
        }
        fn crafting_remainder(&self, _stack: &ItemStack) -> Option<ItemStack> {
            None
        }
    }

    fn stack(name: &str, count: i32) -> ItemStack {
        ItemStack { item: Item::from_name(name).unwrap(), count, patch: Default::default() }
    }

    #[test]
    fn nbt_roundtrip_timers() {
        let mut tag = Compound::new();
        tag.insert("cooking_time_spent", Tag::Short(37));
        tag.insert("cooking_total_time", Tag::Short(200));
        tag.insert("lit_time_remaining", Tag::Short(1200));
        tag.insert("lit_total_time", Tag::Short(1600));
        let mut used = Compound::new();
        used.insert("minecraft:iron_ingot_from_smelting_iron_ore", Tag::Int(3));
        tag.insert("RecipesUsed", Tag::Compound(used));
        let f = Furnace::from_nbt(&tag);
        assert_eq!(f.cooking_timer, 37);
        assert_eq!(f.cooking_total_time, 200);
        assert_eq!(f.lit_time_remaining, 1200);
        assert_eq!(f.recipes_used.len(), 1);
        assert_eq!(f.recipes_used[0].1, 3);
    }

    #[test]
    fn can_burn_rules() {
        let mut items: [ItemStack; 3] = std::array::from_fn(|_| empty_stack());
        let out = stack("minecraft:iron_ingot", 1);
        assert!(can_burn(&items, &out));
        items[SLOT_RESULT] = stack("minecraft:iron_ingot", 64);
        assert!(!can_burn(&items, &out));
        items[SLOT_RESULT] = stack("minecraft:gold_ingot", 1);
        assert!(!can_burn(&items, &out));
        items[SLOT_RESULT] = stack("minecraft:iron_ingot", 60);
        assert!(can_burn(&items, &out));
    }

    #[test]
    fn set_item_resets_cook_timers_on_input_change() {
        let r = TestRecipes;
        let mut f = Furnace::empty();
        f.cooking_timer = 42;
        // Same item+components re-set: no reset (`setItem`'s `same` gate).
        f.items[SLOT_INPUT] = stack("minecraft:iron_ore", 3);
        assert!(!f.set_item(SLOT_INPUT, stack("minecraft:iron_ore", 2), &r));
        assert_eq!(f.cooking_timer, 42);
        // A different input item resets the timer and recomputes the total.
        assert!(f.set_item(SLOT_INPUT, stack("minecraft:potato", 1), &r));
        assert_eq!(f.cooking_timer, 0);
        assert_eq!(f.cooking_total_time, 200);
        // Fuel slot writes never touch the timers.
        f.cooking_timer = 7;
        assert!(!f.set_item(SLOT_FUEL, stack("minecraft:coal", 1), &r));
        assert_eq!(f.cooking_timer, 7);
    }

    #[test]
    fn burn_consumes_input_and_accumulates_result() {
        let mut items: [ItemStack; 3] = std::array::from_fn(|_| empty_stack());
        items[SLOT_INPUT] = stack("minecraft:iron_ore", 2);
        burn(&mut items, &stack("minecraft:iron_ingot", 1));
        assert_eq!(items[SLOT_INPUT].count, 1);
        assert_eq!(items[SLOT_RESULT].count, 1);
        burn(&mut items, &stack("minecraft:iron_ingot", 1));
        assert!(items[SLOT_INPUT].is_empty());
        assert_eq!(items[SLOT_RESULT].count, 2);
    }

    #[test]
    fn nbt_timers_load_from_any_numeric_tag() {
        // `TagValueInput.getIntOr`/`getFloatOr` (`TagValueInput`):
        // a 26.2 `Short` timer still loads.
        let mut tag = Compound::new();
        tag.insert("cooking_time_spent", Tag::Short(42));
        tag.insert("cooking_total_time", Tag::Int(200));
        tag.insert("lit_time_remaining", Tag::Long(300));
        tag.insert("lit_total_time", Tag::Byte(7));
        tag.insert("speed_multiplier", Tag::Double(1.5));
        let f = Furnace::from_nbt(&tag);
        assert_eq!(f.cooking_timer, 42);
        assert_eq!(f.cooking_total_time, 200);
        assert_eq!(f.lit_time_remaining, 300);
        assert_eq!(f.lit_total_time, 7);
        assert_eq!(f.speed_multiplier, 1.5);
    }

    #[test]
    fn only_water_and_bucket_leave_through_the_fuel_bottom() {
        // `furnace_fuel_bottom_takeable` (`AbstractFurnaceBlockEntity`).
        assert!(fuel_takeable_from_bottom(&stack("minecraft:water_bucket", 1)));
        assert!(fuel_takeable_from_bottom(&stack("minecraft:bucket", 1)));
        assert!(!fuel_takeable_from_bottom(&stack("minecraft:coal", 1)));
    }

    /// Two offline levels smelt the same furnace for 120 ticks (mid-cook: lit, timer part-way). `old`
    /// writes the stored compound after every changed tick, as the tick did before; `new` only marks it
    /// changed. A save sweep on each must leave the same compound, and it must be the mid-cook state.
    #[test]
    fn mid_cook_save_matches_the_per_tick_persist() {
        use crate::offline::OfflineLevel;
        use mc_world::chunk::{Chunk, HeightRange};
        let pos = BlockPos::new(1, 64, 1);
        let recipes = TestRecipes;
        let run = |per_tick_persist: bool| -> (Option<Compound>, Furnace) {
            let mut level = OfflineLevel::new(HeightRange::for_dimension("overworld"), "minecraft:overworld")
                .expect("offline level");
            level
                .world
                .insert_offline_chunk(Chunk::new(ChunkPos::new(0, 0), HeightRange::OVERWORLD));
            let furnace = mc_data::block::Block::from_name("minecraft:furnace").unwrap().default_state();
            level.world.set_block(pos, furnace);
            {
                let f = level.world.furnace_mut(pos).expect("live furnace");
                f.set_item(SLOT_INPUT, stack("minecraft:iron_ore", 3), &recipes);
                f.set_item(SLOT_FUEL, stack("minecraft:coal", 2), &recipes);
            }
            for _ in 0..120 {
                // The host's tick: the list is taken out while the furnaces run.
                let mut furnaces = std::mem::take(&mut level.world.furnaces);
                for (p, f) in furnaces.iter_mut() {
                    if server_tick(&mut level, *p, f, &recipes) && per_tick_persist {
                        persist(&mut level.world, *p, f, "minecraft:furnace");
                    }
                }
                level.world.furnaces = furnaces;
            }
            let live = level.world.furnace(pos).cloned().expect("live furnace");
            level.world.persist_block_entities();
            (level.world.block_entity(pos).cloned(), live)
        };
        let (old_stored, _) = run(true);
        let (new_stored, live) = run(false);
        let new_stored = new_stored.expect("stored compound after the save sweep");
        assert_eq!(Some(new_stored.clone()), old_stored, "the save writes the same compound as the per-tick persist");
        assert!(live.lit_time_remaining > 0, "mid-cook: the fuel is still burning");
        assert!(live.cooking_timer > 0 && live.cooking_timer < live.cooking_total_time, "mid-cook: part-way through the cook");
        assert_eq!(new_stored.get_int("cooking_time_spent"), Some(live.cooking_timer));
    }
}
