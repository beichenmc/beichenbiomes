//! Brewing-stand block entity — port of
//! `BrewingStandBlockEntity` (26.3).
//!
//! Persistence uses the chunk's stored BE compound (`Items`, `BrewTime`,
//! `total_brew_time`, `Fuel`, `total_fuel`, `speed_multiplier`), the same shape
//! chests use. Runtime state lives in
//! [`World::brewing_stands`], the per-level ticking-BE list.

use mc_data::math::{BlockPos, ChunkPos};
use mc_loot::{number_get_float_in_context, number_get_int_in_context, LootContext, LootRng, NumberProvider};
use mc_nbt::{Compound, Tag};
use mc_protocol::item::{DataComponent, ItemStack, Resolvable};

use crate::access::LevelAccess;
use crate::items_nbt::{empty_stack, items_from_be, items_to_be};
use crate::state::World;
use crate::update::flags;

/// `BrewingStandBlockEntity.DEFAULT_FUEL_USES` (`BrewingStandBlockEntity`): the
/// `total_fuel` default when the NBT key is missing.
pub const DEFAULT_FUEL_USES: i32 = 20;
/// `ceil(400 / speedMultiplier)` brew ticks (`BrewingStandBlockEntity`); 400 is
/// also the `total_brew_time` default.
pub const BREW_TIME: i32 = 400;

/// `BrewingStandBlock.HAS_BOTTLE[0..2]` property names.
const HAS_BOTTLE: [&str; 3] = ["has_bottle_0", "has_bottle_1", "has_bottle_2"];

/// Mix tables live in `beichen-menu` (`PotionBrewing`); the world crate
/// calls them through this seam so it does not depend upward.
pub trait BrewingRecipes {
    fn is_ingredient(&self, ingredient: &ItemStack) -> bool;
    fn has_mix(&self, source: &ItemStack, ingredient: &ItemStack) -> bool;
    fn mix(&self, ingredient: &ItemStack, source: &ItemStack) -> ItemStack;
    /// `Item.getCraftingRemainder` (`Item`).
    fn crafting_remainder(&self, stack: &ItemStack) -> Option<ItemStack>;
}

/// Runtime `BrewingStandBlockEntity` (items + brew timer + fuel).
#[derive(Clone, Debug)]
pub struct BrewingStand {
    /// Slots 0-2 bottles, 3 ingredient, 4 fuel (`items`, size 5).
    pub items: [ItemStack; 5],
    /// `brewTime`.
    pub brew_time: i32,
    /// `fuel` — remaining uses of the current blaze-powder charge.
    pub fuel: i32,
    /// `totalBrewTime` — brew length of the running brew, data slot 2.
    pub total_brew_time: i32,
    /// `totalFuel` — uses of the current fuel charge, data slot 3.
    pub total_fuel: i32,
    /// `speedMultiplier` — speed of the current fuel charge.
    pub speed_multiplier: f32,
    /// `ingredient` — `Item` id of slot 3 when the current brew started
    /// (`0` = air, the vanilla field default).
    pub ingredient: u16,
    /// `lastPotionCount` — `null` until the first tick so HAS_BOTTLE always
    /// writes once (`BrewingStandBlockEntity`).
    pub last_potion_count: Option<[bool; 3]>,
}

impl BrewingStand {
    pub fn empty() -> Self {
        Self {
            items: std::array::from_fn(|_| empty_stack()),
            brew_time: 0,
            fuel: 0,
            total_brew_time: 0,
            total_fuel: 0,
            speed_multiplier: 1.0,
            ingredient: 0,
            last_potion_count: None,
        }
    }

    /// `loadAdditional` (`BrewingStandBlockEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut stand = Self::empty();
        stand.items = items_from_be(tag, 5).try_into().expect("5 slots");
        stand.brew_time = tag
            .get_short("BrewTime")
            .map(|v| v as i32)
            .or_else(|| tag.get_int("BrewTime"))
            .unwrap_or(0);
        stand.fuel = tag
            .get_byte("Fuel")
            .map(|v| v as i32)
            .or_else(|| tag.get_int("Fuel"))
            .unwrap_or(0);
        stand.total_brew_time = tag.get_int("total_brew_time").unwrap_or(BREW_TIME);
        stand.total_fuel = tag.get_int("total_fuel").unwrap_or(DEFAULT_FUEL_USES);
        stand.speed_multiplier = tag.get_float("speed_multiplier").unwrap_or(1.0);
        // `if (brewTime > 0) ingredient = items.get(3).getItem()`
        // (`BrewingStandBlockEntity`).
        if stand.brew_time > 0 {
            stand.ingredient = stand.items[3].item.0;
        }
        stand
    }
}

/// `BrewingFuel` (`BrewingFuel`): the `uses` and `speed_multiplier` providers of a fuel
/// item's `minecraft:brewing_fuel` component, resolved through the `context_int_provider` and
/// `context_float_provider` registries (`ResolvableInt.fromKey`, `ResolvableFloat.fromKey`).
struct BrewingFuel {
    uses: NumberProvider,
    speed_multiplier: NumberProvider,
}

/// `ItemStack.get(DataComponents.BREWING_FUEL)` (`BrewingStandBlockEntity`): the stack's
/// effective component — a patch-added value wins over the item default, a patch removal
/// (`!minecraft:brewing_fuel`) suppresses it even on an item whose default is fuel, and an
/// opaque (undecoded) patch entry is read from its raw NBT. 26.3 moved the fuel from the
/// `#minecraft:brewing_fuel` item tag to a data component (`DataComponents`).
fn brewing_fuel(stack: &ItemStack) -> Option<BrewingFuel> {
    if stack.is_empty() {
        return None;
    }
    if let Some(component) = stack.patch.get(mc_data::components::BREWING_FUEL) {
        return match component {
            DataComponent::BrewingFuel { uses, speed_multiplier } => Some(BrewingFuel {
                uses: int_provider(uses)?,
                speed_multiplier: float_provider(speed_multiplier)?,
            }),
            _ => None,
        };
    }
    for (key, tag) in stack.patch.opaque() {
        let bare = key.strip_prefix('!').unwrap_or(key);
        let bare = bare.strip_prefix("minecraft:").unwrap_or(bare);
        if bare != "brewing_fuel" {
            continue;
        }
        if key.starts_with('!') {
            return None;
        }
        return fuel_from_compound(tag.as_compound()?);
    }
    if stack.patch.removed().contains(&mc_data::components::BREWING_FUEL) {
        return None;
    }
    let snbt = stack.item.components_snbt()?;
    let Ok(Tag::Compound(c)) = mc_nbt::snbt::parse(snbt) else { return None };
    let Some(Tag::Compound(fuel)) = c.get("minecraft:brewing_fuel") else { return None };
    fuel_from_compound(fuel)
}

/// `ResolvableInt` (`ResolvableInt`): a constant, or a context-provider reference.
fn int_provider(value: &Resolvable<i32>) -> Option<NumberProvider> {
    match value {
        Resolvable::Constant(v) => Some(NumberProvider::Constant(*v as f32)),
        Resolvable::Reference(id) => provider(&id.to_string()),
    }
}

/// `ResolvableFloat` (`ResolvableFloat`): a constant, or a context-provider reference.
fn float_provider(value: &Resolvable<f32>) -> Option<NumberProvider> {
    match value {
        Resolvable::Constant(v) => Some(NumberProvider::Constant(*v)),
        Resolvable::Reference(id) => provider(&id.to_string()),
    }
}

/// A `brewing_fuel` compound whose fields are provider references (the item-default SNBT)
/// or literal numbers (a raw patched value).
fn fuel_from_compound(fuel: &Compound) -> Option<BrewingFuel> {
    Some(BrewingFuel {
        uses: tag_provider(fuel.get("uses")?)?,
        speed_multiplier: tag_provider(fuel.get("speed_multiplier")?)?,
    })
}

fn tag_provider(tag: &Tag) -> Option<NumberProvider> {
    match tag {
        Tag::String(s) => provider(s),
        Tag::Byte(v) => Some(NumberProvider::Constant(*v as f32)),
        Tag::Short(v) => Some(NumberProvider::Constant(*v as f32)),
        Tag::Int(v) => Some(NumberProvider::Constant(*v as f32)),
        Tag::Float(v) => Some(NumberProvider::Constant(*v)),
        _ => None,
    }
}

/// Resolves a `context_int_provider`/`context_float_provider` reference through the embedded
/// registries. A reference that does not resolve yields no fuel; the 26.3 references all resolve.
fn provider(id: &str) -> Option<NumberProvider> {
    mc_loot::parse_context_provider(&serde_json::Value::String(id.to_owned())).ok()
}

/// `BrewingStandBlockEntity.getUses` and `getSpeedMultiplier`. Both
/// providers evaluate against `BaseContainerBlockEntity.getLootContext`, which carries
/// `BLOCK_STATE` (the stand's block) and `ORIGIN` at the block centre. `BLOCK_ENTITY` and `CONTAINER`
/// are not modelled; no 26.3 brewing provider reads them. The rolls come from `Level.getRandom()`: `getLootContext`
/// ends in `.create(Optional.empty())` (`BaseContainerBlockEntity`), so the level random is the source.
fn fuel_values<A: LevelAccess>(access: &mut A, pos: BlockPos, fuel: &BrewingFuel) -> (i32, f32) {
    let ctx = LootContext {
        block_state: Some(access.get_block(pos)),
        origin: Some([pos.x as f64 + 0.5, pos.y as f64 + 0.5, pos.z as f64 + 0.5]),
        ..Default::default()
    };
    crate::access::with_loot_stream(access, None, |rng| fuel_values_in(fuel, &ctx, rng))
}

/// `uses` is evaluated before `speed_multiplier` (`BrewingStandBlockEntity`).
fn fuel_values_in<R: LootRng>(fuel: &BrewingFuel, ctx: &LootContext<'_>, rng: &mut R) -> (i32, f32) {
    let uses = number_get_int_in_context(&fuel.uses, ctx, rng);
    let speed = number_get_float_in_context(&fuel.speed_multiplier, ctx, rng);
    (uses, speed)
}

/// `BrewingStandBlockEntity.serverTick` brew start: the speed multiplier is
/// used when positive, else 1.0; `ceil(400 / speed)` ticks.
pub fn brew_time_for(speed_multiplier: f32) -> i32 {
    let speed = if speed_multiplier > 0.0 { speed_multiplier } else { 1.0 };
    (BREW_TIME as f32 / speed).ceil() as i32
}

fn shrink(stack: &mut ItemStack, n: i32) {
    stack.count -= n;
    if stack.count <= 0 {
        *stack = empty_stack();
    }
}

/// `BrewingStandBlockEntity.isBrewable` (`BrewingStandBlockEntity`).
fn is_brewable<R: BrewingRecipes>(recipes: &R, items: &[ItemStack; 5]) -> bool {
    let ingredient = &items[3];
    if ingredient.is_empty() || !recipes.is_ingredient(ingredient) {
        return false;
    }
    (0..3).any(|i| !items[i].is_empty() && recipes.has_mix(&items[i], ingredient))
}

/// `BrewingStandBlockEntity.doBrew` (`BrewingStandBlockEntity`).
fn do_brew<A: LevelAccess, R: BrewingRecipes>(
    access: &mut A,
    pos: BlockPos,
    items: &mut [ItemStack; 5],
    recipes: &R,
) {
    let ingredient = items[3].clone();
    for dest in 0..3 {
        items[dest] = recipes.mix(&ingredient, &items[dest]);
    }
    let mut leftover = items[3].clone();
    shrink(&mut leftover, 1);
    if let Some(remainder) = recipes.crafting_remainder(&ingredient) {
        if leftover.is_empty() {
            leftover = remainder;
        } else {
            access.drop_item_stack_at(pos, remainder);
        }
    }
    items[3] = leftover;
    access.broadcast_level_event_at(1035, pos, 0);
}

/// `BrewingStandBlockEntity.serverTick` (`BrewingStandBlockEntity`).
/// Returns true when the stand changed (`setChanged`); its compound is written at save and unload.
pub fn server_tick<A: LevelAccess, R: BrewingRecipes>(
    access: &mut A,
    pos: BlockPos,
    stand: &mut BrewingStand,
    recipes: &R,
) -> bool {
    let mut changed = false;
    // `if (entity.fuel <= 0 && brewingFuel != null)` (`BrewingStandBlockEntity`).
    if stand.fuel <= 0 {
        if let Some(fuel) = brewing_fuel(&stand.items[4]) {
            let (uses, speed) = fuel_values(access, pos, &fuel);
            stand.fuel = uses;
            stand.total_fuel = uses;
            stand.speed_multiplier = speed;
            // `fuel.getItem().getCraftingRemainder()` is read before the shrink; the
            // remainder replaces an emptied slot or drops.
            let remainder = recipes.crafting_remainder(&stand.items[4]);
            shrink(&mut stand.items[4], 1);
            if let Some(remainder) = remainder {
                if stand.items[4].is_empty() {
                    stand.items[4] = remainder;
                } else {
                    access.drop_item_stack_at(pos, remainder);
                }
            }
            changed = true;
        }
    }

    let brewable = is_brewable(recipes, &stand.items);
    let is_brewing = stand.brew_time > 0;
    let ingredient = stand.items[3].clone();
    if is_brewing {
        stand.brew_time -= 1;
        if stand.brew_time == 0 && brewable {
            do_brew(access, pos, &mut stand.items, recipes);
        } else if !brewable || stand.ingredient != ingredient.item.0 {
            stand.brew_time = 0;
        }
        changed = true;
    } else if brewable && stand.fuel > 0 {
        stand.fuel -= 1;
        stand.brew_time = brew_time_for(stand.speed_multiplier);
        stand.total_brew_time = stand.brew_time;
        stand.ingredient = ingredient.item.0;
        changed = true;
    }

    let bits = [
        !stand.items[0].is_empty(),
        !stand.items[1].is_empty(),
        !stand.items[2].is_empty(),
    ];
    if stand.last_potion_count != Some(bits) {
        stand.last_potion_count = Some(bits);
        let mut state = access.get_block(pos);
        if state.block().name() == "minecraft:brewing_stand" {
            for (i, &has) in bits.iter().enumerate() {
                let v = if has { "true" } else { "false" };
                if let Some(ns) = state.with_property(HAS_BOTTLE[i], v) {
                    state = ns;
                }
            }
            // `level.setBlock(pos, state, 2)` — UPDATE_CLIENTS only
            // (`BrewingStandBlockEntity`).
            // The stored compound must hold the stand's state before the write: the arena journal snapshots it, and
            // the tick's own copy is not in `World::brewing_stands` while the tick runs.
            persist(access.world_mut(), pos, stand);
            let _ = access.set_block(pos, state, flags::UPDATE_CLIENTS);
        }
    }
    changed
}

/// `saveAdditional` (`BrewingStandBlockEntity`): `Items`, the brew and fuel timers and the fuel speed
/// multiplier, written over `stored` (its other keys are kept).
pub fn saved_compound(stored: Option<&Compound>, pos: BlockPos, stand: &BrewingStand) -> Compound {
    let mut tag = stored.cloned().unwrap_or_else(Compound::new);
    if tag.get_str("id").is_none() {
        tag.insert("id", Tag::String("minecraft:brewing_stand".into()));
    }
    tag.insert("x", Tag::Int(pos.x));
    tag.insert("y", Tag::Int(pos.y));
    tag.insert("z", Tag::Int(pos.z));
    tag.insert("BrewTime", Tag::Int(stand.brew_time));
    tag.insert("total_brew_time", Tag::Int(stand.total_brew_time));
    tag.insert("Fuel", Tag::Int(stand.fuel));
    tag.insert("total_fuel", Tag::Int(stand.total_fuel));
    tag.insert("speed_multiplier", Tag::Float(stand.speed_multiplier));
    tag.insert("Items", Tag::List(items_to_be(&stand.items)));
    tag
}

/// Write the stand's saved state into the chunk BE compound.
pub fn persist(world: &mut World, pos: BlockPos, stand: &BrewingStand) {
    let tag = saved_compound(world.block_entity(pos), pos, stand);
    world.set_block_entity(pos, tag);
}

impl World {
    /// Register a brewing stand at `pos` if missing, loading from NBT.
    pub fn ensure_brewing_stand(&mut self, pos: BlockPos) {
        if self.brewing_stands.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let stand = self
            .block_entity(pos)
            .map(BrewingStand::from_nbt)
            .unwrap_or_else(BrewingStand::empty);
        self.brewing_stands.push((pos, stand));
    }

    pub fn remove_brewing_stand(&mut self, pos: BlockPos) {
        self.brewing_stands.retain(|(p, _)| *p != pos);
    }

    pub fn brewing_stand(&self, pos: BlockPos) -> Option<&BrewingStand> {
        self.brewing_stands
            .iter()
            .find(|(p, _)| *p == pos)
            .map(|(_, s)| s)
    }

    pub fn brewing_stand_mut(&mut self, pos: BlockPos) -> Option<&mut BrewingStand> {
        self.wake_hoppers_near(pos);
        self.brewing_stands
            .iter_mut()
            .find(|(p, _)| *p == pos)
            .map(|(_, s)| s)
    }

    /// Scan a freshly loaded chunk for brewing-stand BEs.
    pub fn register_brewing_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| {
                        t.get_str("id")
                            .is_some_and(|id| id == "minecraft:brewing_stand" || id == "brewing_stand")
                    })
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.brewing_stands.iter().any(|(q, _)| *q == p) {
                continue;
            }
            self.brewing_stands.push((p, BrewingStand::from_nbt(&tag)));
        }
    }

    /// Persist + drop brewing stands whose chunk is about to unload.
    pub fn unload_brewing_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, BrewingStand)> = self
            .brewing_stands
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, s)| (*p, s.clone()))
            .collect();
        for (p, s) in &going {
            persist(self, *p, s);
        }
        self.brewing_stands
            .retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_data::block::Block;
    use mc_data::item::Item;
    use mc_random::GameRng;

    #[test]
    fn nbt_load_brew_time_and_fuel() {
        let mut tag = Compound::new();
        tag.insert("BrewTime", Tag::Short(400));
        tag.insert("Fuel", Tag::Byte(19));
        let stand = BrewingStand::from_nbt(&tag);
        assert_eq!(stand.brew_time, 400);
        assert_eq!(stand.fuel, 19);
        assert_eq!(DEFAULT_FUEL_USES, 20);
        assert_eq!(BREW_TIME, 400);
    }

    #[test]
    fn blaze_powder_is_fuel_with_default_uses_and_speed() {
        let stack = |name: &str| ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() };
        let fuel = brewing_fuel(&stack("blaze_powder")).expect("blaze powder is fuel");
        let stand = Block::from_name("minecraft:brewing_stand").unwrap().default_state();
        let ctx = LootContext { block_state: Some(stand), origin: Some([0.5, 64.5, 0.5]), ..Default::default() };
        assert_eq!(fuel_values_in(&fuel, &ctx, &mut GameRng::stream(1, 2)), (DEFAULT_FUEL_USES, 1.0));
        assert!(brewing_fuel(&stack("stone")).is_none());
    }

    /// A non-constant provider reads the stand's `BLOCK_STATE`, so the same fuel yields different
    /// uses for a brewing stand and for another block.
    #[test]
    fn fuel_providers_evaluate_against_the_stand_context() {
        let uses = mc_loot::parse_context_provider(&serde_json::json!({
            "type": "minecraft:number_dispatcher",
            "cases": [{"condition": {"type": "minecraft:match_block", "blocks": "minecraft:brewing_stand"}, "value": 7}],
            "default": 3
        }))
        .expect("dispatcher parses");
        let fuel = BrewingFuel { uses, speed_multiplier: NumberProvider::Constant(2.0) };
        let at = |name: &str| LootContext {
            block_state: Some(Block::from_name(name).unwrap().default_state()),
            origin: Some([0.5, 64.5, 0.5]),
            ..Default::default()
        };
        let mut rng = GameRng::stream(1, 2);
        assert_eq!(fuel_values_in(&fuel, &at("minecraft:brewing_stand"), &mut rng), (7, 2.0));
        assert_eq!(fuel_values_in(&fuel, &at("minecraft:stone"), &mut rng), (3, 2.0));
    }

    /// The `brewing_custom_fuel` fixture edge: a patched `brewing_fuel` on the stack
    /// overrides the blaze-powder default (`uses:1, speed_multiplier:4.0` ⇒ a 100-tick
    /// brew), a non-fuel item becomes fuel from the patch alone, and a patch removal
    /// strips the default fuel from blaze powder.
    #[test]
    fn patched_brewing_fuel_wins_over_default_and_removal_strips_it() {
        let stack = |name: &str| ItemStack { item: Item::from_name(name).unwrap(), count: 1, patch: Default::default() };
        let ctx = LootContext { block_state: Some(Block::from_name("minecraft:brewing_stand").unwrap().default_state()), origin: Some([0.5, 64.5, 0.5]), ..Default::default() };
        let patched_fuel = || {
            DataComponent::BrewingFuel {
                uses: Resolvable::Constant(1),
                speed_multiplier: Resolvable::Constant(4.0),
            }
        };

        let mut patched = stack("blaze_powder");
        patched.patch.set(mc_data::components::BREWING_FUEL, patched_fuel());
        let fuel = brewing_fuel(&patched).expect("patched fuel");
        let (uses, speed) = fuel_values_in(&fuel, &ctx, &mut GameRng::stream(1, 2));
        assert_eq!((uses, speed), (1, 4.0));
        assert_eq!(brew_time_for(speed), 100);

        let mut stone = stack("stone");
        stone.patch.set(mc_data::components::BREWING_FUEL, patched_fuel());
        assert!(brewing_fuel(&stone).is_some());

        let mut stripped = stack("blaze_powder");
        stripped.patch.remove(mc_data::components::BREWING_FUEL);
        assert!(brewing_fuel(&stripped).is_none());

        // An opaque (undecoded) patch entry still reads from its raw NBT.
        let mut raw = stack("stone");
        let mut compound = Compound::new();
        compound.insert("uses", Tag::Int(1));
        compound.insert("speed_multiplier", Tag::Float(4.0));
        raw.patch.push_opaque("minecraft:brewing_fuel".into(), Tag::Compound(compound));
        let fuel = brewing_fuel(&raw).expect("opaque fuel");
        assert_eq!(fuel_values_in(&fuel, &ctx, &mut GameRng::stream(1, 2)), (1, 4.0));
    }

    #[test]
    fn brew_time_is_ceil_of_400_over_speed() {
        assert_eq!(brew_time_for(1.0), 400);
        assert_eq!(brew_time_for(2.0), 200);
        assert_eq!(brew_time_for(3.0), 134);
        assert_eq!(brew_time_for(0.0), 400);
    }
}
