//! Evaluation: `LootTable.getRandomItems` → `Vec<ItemStack>`.
//!
//! Ported from `net.minecraft.world.level.storage.loot.LootTable`,
//! `LootPool`, `entries/*`, `predicates/*`, `functions/*`.
//!
//! Vanilla composes function lists as decorated `Consumer<ItemStack>` chains;
//! a produced stack flows through, in order: leaf functions → pool functions →
//! table functions → (outer context for nested tables). We model that chain as
//! an explicit `pipeline: &[&[LootFunction]]` of function lists applied in
//! order — `emit` runs the pipeline then pushes the stack, and a nested
//! `loot_table` entry prepends its leaf functions to the parent pipeline.
//!
//! Context params (`LootContext`) cover the block-drop set vanilla fills in
//! `Block.getDrops` / `BlockBehaviour.onExplosionHit`.

use mc_data::block::BlockState;
use mc_data::item::Item;
use mc_data::{registry, synced, tags};
use mc_protocol::item::{DataComponent, DataComponentPatch, ItemStack, PotionContents};
use rand::Rng;
use smallvec::SmallVec;

use crate::model::*;
use crate::{ns_of, LootTables};

mod items;
mod predicates;
mod arith;

/// `rand::Rng` adapter exposing the Java `RandomSource` calls loot code uses.
pub trait LootRng {
    /// `RandomSource.nextFloat()` ∈ [0,1).
    fn next_f32(&mut self) -> f32;
    /// `RandomSource.nextInt(bound)` ∈ [0,bound). `bound <= 0` → 0 (vanilla
    /// throws `IllegalArgumentException` for `bound <= 0`; callers in loot
    /// code guard via `Mth.nextInt`'s `min >= max` short-circuit, so this is
    /// unreachable for vanilla data — we clamp instead of panicking).
    fn next_i32(&mut self, bound: i32) -> i32;
    /// `RandomSource.nextBoolean()` — `Util.shuffle` and `LootTable
    /// .shuffleAndSplitItems` draw it. Port-exact drivers override it; the
    /// generic `rand` fallback is only used where vanilla draws are not
    /// observable.
    fn next_bool(&mut self) -> bool;
}
impl<T: Rng> LootRng for T {
    #[inline]
    fn next_f32(&mut self) -> f32 {
        self.random::<f32>()
    }
    #[inline]
    fn next_i32(&mut self, bound: i32) -> i32 {
        if bound <= 0 {
            0
        } else {
            self.random_range(0..bound)
        }
    }
    #[inline]
    fn next_bool(&mut self) -> bool {
        self.random::<bool>()
    }
}

/// [`mc_rules::enchant::Rand`] over a [`LootRng`] — the shared enchantment
/// selection only draws `nextFloat()` / `nextInt(bound)`, which map onto
/// `LootRng::next_f32` / `next_i32` (the port-exact drivers implement both
/// through `LegacyRandomSource`).
pub(crate) struct EnchantRand<'a, R: LootRng + ?Sized>(pub &'a mut R);

impl<R: LootRng + ?Sized> mc_rules::enchant::Rand for EnchantRand<'_, R> {
    fn next_float(&mut self) -> f32 {
        self.0.next_f32()
    }
    fn next_int_bound(&mut self, bound: i32) -> i32 {
        self.0.next_i32(bound)
    }
}
/// `NumberProvider.getFloat` — the free-function form, so trade generation
/// (`mc_loot::trade`) can roll a provider outside a table context.
/// `enchantment_level` is the `minecraft:enchantment_level` provider input
/// (0 where no enchantment context exists).
pub fn number_get_float(np: &NumberProvider, enchantment_level: i32, rng: &mut impl LootRng) -> f32 {
    // No loot context: every condition a provider embeds tests false, exactly as vanilla's
    // `MatchBlock.test`/`LootItemEntityPropertyCondition.test` answer with the parameter
    // missing.
    number_get_float_with(np, enchantment_level, rng, &mut |_| false)
}

/// `NumberProvider.getFloat` with a condition tester for the providers that embed loot
/// conditions (`conditional`, `number_dispatcher`).
pub fn number_get_float_with(
    np: &NumberProvider,
    enchantment_level: i32,
    rng: &mut impl LootRng,
    test: &mut dyn FnMut(&LootCondition) -> bool,
) -> f32 {
    match np {
        // `environment_attribute`: replaced by a constant before evaluation (`resolve_environment`); a node
        // only survives inside a loot condition's own providers, which are resolved on their own roll.
        NumberProvider::EnvironmentAttribute(_) => 0.0,
        NumberProvider::Constant(v) => *v,
        // UniformGenerator.getFloat (Mth.nextFloat)
        NumberProvider::Uniform(min, max) => {
            let a = number_get_float_with(min, enchantment_level, rng, test);
            let b = number_get_float_with(max, enchantment_level, rng, test);
            if a >= b {
                a
            } else {
                rng.next_f32() * (b - a) + a
            }
        }
        NumberProvider::Binomial(..) => number_get_int_with(np, enchantment_level, rng, test) as f32,
        NumberProvider::Sum(summands) => summands
            .iter()
            .map(|s| number_get_float_with(s, enchantment_level, rng, test))
            .sum(),
        NumberProvider::EnchantmentLevel(lbv) => lbv.calculate(enchantment_level),
        // `Quotient.getFloat` — plain division.
        NumberProvider::Div(left, right) => {
            let l = number_get_float_with(left, enchantment_level, rng, test);
            let r = number_get_float_with(right, enchantment_level, rng, test);
            if r == 0.0 { 0.0 } else { l / r }
        }
        NumberProvider::Prod(inputs) => inputs
            .iter()
            .map(|s| number_get_float_with(s, enchantment_level, rng, test))
            .product(),
        // `ConditionalProvider`: the `on_true`/`on_false` branch by the embedded condition.
        NumberProvider::Conditional { condition, on_true, on_false } => {
            let branch = if test(condition) { on_true } else { on_false };
            number_get_float_with(branch, enchantment_level, rng, test)
        }
        // `WeightedListValue`: one `WeightedList.Entry` by weight, then its value.
        NumberProvider::WeightedList(entries) => {
            let total: i32 = entries.iter().map(|(w, _)| (*w).max(0)).sum();
            let pick = if total <= 0 {
                entries.len() - 1
            } else {
                let mut roll = rng.next_i32(total);
                let mut idx = entries.len() - 1;
                for (i, (w, _)) in entries.iter().enumerate() {
                    roll -= (*w).max(0);
                    if roll < 0 {
                        idx = i;
                        break;
                    }
                }
                idx
            };
            number_get_float_with(&entries[pick].1, enchantment_level, rng, test)
        }
        // `DispatcherProvider.selectValue`: first matching case, else `default`.
        NumberProvider::Dispatcher { cases, default } => {
            for (condition, value) in cases {
                if test(condition) {
                    return number_get_float_with(value, enchantment_level, rng, test);
                }
            }
            match default {
                Some(d) => number_get_float_with(d, enchantment_level, rng, test),
                None => 0.0,
            }
        }
        // 26.3 `UnaryProvider` shapes. `from_int` reads its input in int mode
        // `from_float` exists only in int context, so it is the identity.
        NumberProvider::Unary(UnaryOp::FromInt, input) => number_get_int_with(input, enchantment_level, rng, test) as f32,
        NumberProvider::Unary(UnaryOp::FromFloat, input) => number_get_float_with(input, enchantment_level, rng, test),
        NumberProvider::Unary(op, input) => {
            let x = number_get_float_with(input, enchantment_level, rng, test);
            arith::float_unary(*op, x)
        }
        // `BinaryProvider`/`PowerProvider`: the left operand is drawn first.
        NumberProvider::Binary(op, left, right) => {
            let l = number_get_float_with(left, enchantment_level, rng, test);
            let r = number_get_float_with(right, enchantment_level, rng, test);
            arith::float_binary(*op, l, r)
        }
        // `AggregateProvider`: every input is drawn in order, then reduced.
        NumberProvider::Aggregate(op, inputs) => {
            let values: Vec<f32> = inputs.iter().map(|s| number_get_float_with(s, enchantment_level, rng, test)).collect();
            arith::float_aggregate(*op, &values)
        }
        NumberProvider::Length(inputs) => {
            let values: Vec<f32> = inputs.iter().map(|s| number_get_float_with(s, enchantment_level, rng, test)).collect();
            arith::float_length(&values)
        }
    }
}

/// `NumberProvider.getInt` — per-type overrides (default =
/// `Math.round(getFloat())` — `f32::round` matches `Math.round` for the
/// non-negative values loot tables use).
pub fn number_get_int(np: &NumberProvider, enchantment_level: i32, rng: &mut impl LootRng) -> i32 {
    number_get_int_with(np, enchantment_level, rng, &mut |_| false)
}

/// `NumberProvider.getInt` against a composter `BLOCK_INTERACT` context that carries only the
/// `BLOCK_STATE` (`ComposterBlock.addLayer`). The composter
/// providers embed only `match_block`; other conditions test
/// false.
pub fn number_get_int_for_block_state(np: &NumberProvider, state: BlockState, rng: &mut impl LootRng) -> i32 {
    let ctx = LootContext { block_state: Some(state), ..Default::default() };
    Eval::new(&ctx, None, rng).get_int(np)
}

/// `NumberProvider.getInt` against a full [`LootContext`] (`BrewingStandBlockEntity.getUses`): embedded conditions test against `ctx` through
/// [`Eval::test`], and the rolls draw from `rng`.
pub fn number_get_int_in_context<R: LootRng>(np: &NumberProvider, ctx: &LootContext<'_>, rng: &mut R) -> i32 {
    Eval::new(ctx, None, rng).get_int(np)
}

/// `NumberProvider.getFloat` against a full [`LootContext`] (`BrewingStandBlockEntity.getSpeedMultiplier`,
/// ). See [`number_get_int_in_context`].
pub fn number_get_float_in_context<R: LootRng>(np: &NumberProvider, ctx: &LootContext<'_>, rng: &mut R) -> f32 {
    Eval::new(ctx, None, rng).get_float(np)
}

/// `NumberProvider.getInt` with a condition tester (see [`number_get_float_with`]).
pub fn number_get_int_with(
    np: &NumberProvider,
    enchantment_level: i32,
    rng: &mut impl LootRng,
    test: &mut dyn FnMut(&LootCondition) -> bool,
) -> i32 {
    match np {
        NumberProvider::EnvironmentAttribute(_) => 0,
        NumberProvider::Constant(v) => v.round() as i32,
        // UniformGenerator.getInt (Mth.nextInt, inclusive bounds)
        NumberProvider::Uniform(min, max) => {
            let a = number_get_int_with(min, enchantment_level, rng, test);
            let b = number_get_int_with(max, enchantment_level, rng, test);
            if a >= b {
                a
            } else {
                rng.next_i32(b - a + 1) + a
            }
        }
        // BinomialDistributionGenerator.getInt
        NumberProvider::Binomial(n, p) => {
            let n = number_get_int_with(n, enchantment_level, rng, test);
            let p = number_get_float_with(p, enchantment_level, rng, test);
            let mut res = 0;
            for _ in 0..n.max(0) {
                if rng.next_f32() < p {
                    res += 1;
                }
            }
            res
        }
        // SumGenerator.getInt — sum of the summands (the binomial draws are
        // integer-typed, so the float sum is integral here).
        NumberProvider::Sum(summands) => summands
            .iter()
            .map(|s| number_get_int_with(s, enchantment_level, rng, test))
            .sum(),
        NumberProvider::EnchantmentLevel(lbv) => lbv.calculate(enchantment_level).round() as i32,
        // `Quotient.getIntUnsafe`: integer division.
        NumberProvider::Div(left, right) => {
            let l = number_get_int_with(left, enchantment_level, rng, test);
            let r = number_get_int_with(right, enchantment_level, rng, test);
            arith::int_div(l, r)
        }
        // `Product.getIntUnsafe`: a long product, then `longToIntSafe`.
        NumberProvider::Prod(inputs) => {
            let product = inputs.iter().fold(1_i64, |acc, s| {
                acc.wrapping_mul(number_get_int_with(s, enchantment_level, rng, test) as i64)
            });
            arith::long_to_int_safe(product)
        }
        // `Unary` int forms: `abs`/`negate`, `from_int`
        // (input in int mode), `from_float`. The float-only operators have
        // no int registry entry, so they round their float value.
        NumberProvider::Unary(UnaryOp::Abs, input) => arith::int_abs(number_get_int_with(input, enchantment_level, rng, test)),
        NumberProvider::Unary(UnaryOp::Negate, input) => arith::int_negate(number_get_int_with(input, enchantment_level, rng, test)),
        NumberProvider::Unary(UnaryOp::FromInt, input) => number_get_int_with(input, enchantment_level, rng, test),
        NumberProvider::Unary(UnaryOp::FromFloat, input) => {
            arith::float_to_int(number_get_float_with(input, enchantment_level, rng, test))
        }
        NumberProvider::Unary(..) => arith::round_half_up(number_get_float_with(np, enchantment_level, rng, test)),
        NumberProvider::Binary(op, left, right) => {
            let l = number_get_int_with(left, enchantment_level, rng, test);
            let r = number_get_int_with(right, enchantment_level, rng, test);
            arith::int_binary(*op, l, r)
        }
        NumberProvider::Aggregate(op, inputs) => {
            let values: Vec<i32> = inputs.iter().map(|s| number_get_int_with(s, enchantment_level, rng, test)).collect();
            arith::int_aggregate(*op, &values)
        }
        // `Length` is float-only: its float value, rounded.
        NumberProvider::Length(..) => arith::round_half_up(number_get_float_with(np, enchantment_level, rng, test)),
        // `AggregateProvider` overrides (`Maximum`/`Minimum`/`Sum`); the two modelled here
        // take the max/min of their inputs. `WeightedListValue.getInt` = rounded float.
        NumberProvider::Conditional { .. }
        | NumberProvider::WeightedList(..)
        | NumberProvider::Dispatcher { .. } => {
            number_get_float_with(np, enchantment_level, rng, test).round() as i32
        }
    }
}
/// The provider tree with every `environment_attribute` node replaced by its level value at `origin`
/// (`EnvironmentAttributeLookup::value`), as a constant. The context carries no level (`env` is `None`) or
/// the level does not resolve the attribute: the node reads 0.0. Loot conditions a provider embeds are
/// copied unchanged, so an attribute inside a condition is not resolved here.
pub(crate) fn resolve_environment(
    np: &NumberProvider,
    env: Option<&dyn EnvironmentAttributeLookup>,
    origin: Option<[f64; 3]>,
) -> NumberProvider {
    let r = |p: &NumberProvider| resolve_environment(p, env, origin);
    let rb = |p: &NumberProvider| Box::new(resolve_environment(p, env, origin));
    match np {
        NumberProvider::EnvironmentAttribute(name) => {
            NumberProvider::Constant(env.and_then(|e| e.value(name, origin)).unwrap_or(0.0))
        }
        NumberProvider::Uniform(a, b) => NumberProvider::Uniform(rb(a), rb(b)),
        NumberProvider::Binomial(a, b) => NumberProvider::Binomial(rb(a), rb(b)),
        NumberProvider::Sum(v) => NumberProvider::Sum(v.iter().map(r).collect()),
        NumberProvider::Div(a, b) => NumberProvider::Div(rb(a), rb(b)),
        NumberProvider::Prod(v) => NumberProvider::Prod(v.iter().map(r).collect()),
        NumberProvider::Conditional { condition, on_true, on_false } => NumberProvider::Conditional {
            condition: condition.clone(),
            on_true: rb(on_true),
            on_false: rb(on_false),
        },
        NumberProvider::WeightedList(v) => {
            NumberProvider::WeightedList(v.iter().map(|(w, p)| (*w, r(p))).collect())
        }
        NumberProvider::Dispatcher { cases, default } => NumberProvider::Dispatcher {
            cases: cases.iter().map(|(c, p)| (c.clone(), r(p))).collect(),
            default: default.as_ref().map(|d| rb(d)),
        },
        NumberProvider::Unary(op, a) => NumberProvider::Unary(*op, rb(a)),
        NumberProvider::Binary(op, a, b) => NumberProvider::Binary(*op, rb(a), rb(b)),
        NumberProvider::Aggregate(op, v) => NumberProvider::Aggregate(*op, v.iter().map(r).collect()),
        NumberProvider::Length(v) => NumberProvider::Length(v.iter().map(r).collect()),
        other => other.clone(),
    }
}

/// Every loot condition a number provider embeds, in the order
/// [`number_get_float_with`] evaluates them (`ConditionalValue`/`ConditionalProvider` one,
/// `DispatcherProvider` one per case, in order).
fn collect_conditions<'a>(np: &'a NumberProvider, out: &mut Vec<&'a LootCondition>) {
    match np {
        NumberProvider::Constant(_) | NumberProvider::EnchantmentLevel(_) | NumberProvider::EnvironmentAttribute(_) => {}
        NumberProvider::Unary(_, a) => collect_conditions(a, out),
        NumberProvider::Binary(_, a, b) => {
            collect_conditions(a, out);
            collect_conditions(b, out);
        }
        NumberProvider::Aggregate(_, items) | NumberProvider::Length(items) => {
            for i in items {
                collect_conditions(i, out);
            }
        }
        NumberProvider::Uniform(a, b) | NumberProvider::Div(a, b) => {
            collect_conditions(a, out);
            collect_conditions(b, out);
        }
        NumberProvider::Binomial(n, p) => {
            collect_conditions(n, out);
            collect_conditions(p, out);
        }
        NumberProvider::Sum(items) | NumberProvider::Prod(items) => {
            for i in items {
                collect_conditions(i, out);
            }
        }
        NumberProvider::Conditional { condition, on_true, on_false } => {
            out.push(condition);
            collect_conditions(on_true, out);
            collect_conditions(on_false, out);
        }
        NumberProvider::WeightedList(entries) => {
            for (_, v) in entries {
                collect_conditions(v, out);
            }
        }
        NumberProvider::Dispatcher { cases, default } => {
            for (c, v) in cases {
                out.push(c);
                collect_conditions(v, out);
            }
            if let Some(d) = default {
                collect_conditions(d, out);
            }
        }
    }
}

/// The positional tester for a value check's embedded conditions: the n-th condition the evaluator
/// asks about gets the n-th answer computed by `Eval::value_check_answers` (the pool rolls' convention).
fn positional(answers: Vec<bool>) -> impl FnMut(&LootCondition) -> bool {
    let mut i = 0usize;
    move |_| {
        let a = answers.get(i).copied().unwrap_or(false);
        i += 1;
        a
    }
}

/// The entity side of a loot context (`THIS_ENTITY` / `ATTACKING_ENTITY` /
/// `DIRECT_ATTACKING_ENTITY` / `LAST_DAMAGE_PLAYER`, plus the entities inside
/// `DamageSource` and `vehicle`/`passenger` graphs). `EntityPredicate`
/// observes `entity_type`, `flags`, `equipment`, `type_specific/<kind>`,
/// `vehicle`, `location`, `effects` and `components`; enchantment queries
/// (`random_chance_with_enchanted_bonus`, `enchanted_count_increase`) read
/// `enchantment_level`.
#[derive(Default)]
pub struct EntityInfo<'a> {
    /// Entity type name (`minecraft:zombie`), if known. An empty
    /// `EntityPredicate` matches purely on presence, so `None` still counts
    /// as present.
    pub type_name: Option<&'a str>,
    /// `EnchantmentHelper.getEnchantmentLevel(ench, entity)` — best level of
    /// the named enchantment across the entity's equipment (0 = absent).
    pub enchantment_level: Option<&'a dyn Fn(&str) -> i32>,
    /// `entity instanceof LivingEntity` — `EntityEquipmentPredicate.matches`
    /// returns false outright for non-living entities, and
    /// `EntityFlagsPredicate`'s baby/fall_flying checks early-return true.
    /// Default `false` = "not known to be living" (conservative).
    pub is_living: bool,
    /// Flag snapshot for `EntityFlagsPredicate` (`flags` predicate key).
    /// `is_flying` must be pre-composed by the caller as vanilla does:
    /// `isFallFlying || (player && abilities.flying)`.
    pub flags: EntityFlagsState,
    /// Equipment slots for `EntityEquipmentPredicate` and the
    /// `Mob.getBaseExperienceReward` bonus. Missing slot ⇒ `ItemStack.EMPTY`
    /// for predicates, no XP bonus contribution.
    pub equipment: EntityEquipment<'a>,
    /// `Entity.getVehicle()` — the entity this one is riding (`vehicle`
    /// predicate).
    pub vehicle: Option<&'a EntityInfo<'a>>,
    /// `Entity.getPassengers()` (`passenger` predicate support — unused by
    /// vanilla entity tables but cheap to expose).
    pub passengers: &'a [EntityInfo<'a>],
    /// `Mob.getTarget()` (`targeted_entity`; unused by vanilla entity tables).
    pub targeted_entity: Option<&'a EntityInfo<'a>>,
    /// `AbstractCubeMob.getSize()` (`type_specific/cube_mob: {size}`); also
    /// drives `slime`/`magma_cube` XP. `None` = not a cube-mob entity.
    pub slime_size: Option<i32>,
    /// `Raider` state (`type_specific/raider`). `None` = not a raider.
    pub raider: Option<RaiderState>,
    /// `Sheep.isSheared()` (`type_specific/sheep: {sheared}`).
    /// `None` = not a sheep.
    pub sheared: Option<bool>,
    /// `FishingHook.isOpenWaterFishing()`
    /// (`type_specific/fishing_hook: {in_open_water}`).
    /// `None` = not a fishing hook.
    pub fishing_open_water: Option<bool>,
    /// `LightningBolt.blocksSetOnFire` (`type_specific/lightning`).
    /// `None` = not a lightning bolt.
    pub lightning_fire: Option<i32>,
    /// `LightningBolt.getHitEntities` (`LightningBoltPredicate.entity_struck`): the entities this bolt struck.
    pub struck_entities: &'a [EntityInfo<'a>],
    /// `type_specific/player`'s `looking_at` half
    /// the entity the view ray hits within
    /// [`PlayerPredicate::LOOKING_AT_RANGE`](100) — computed lazily by the
    /// caller (a world ray cast), so predicates that never ask pay nothing.
    /// `None` = the ray cast is not modelled for this subject (the predicate
    /// fails); `Some(None)` = the ray hit nothing.
    pub looking_at: Option<&'a dyn Fn() -> Option<EntityInfo<'static>>>,
    /// `Chicken.isChickenJockey` — only consulted for `minecraft:chicken` XP.
    pub is_jockey: bool,
    /// `Player.experienceLevel` — only consulted for `minecraft:player` XP.
    pub xp_level: i32,
    /// `Player.isSpectator()` — player XP gate.
    pub spectator: bool,
    /// Entity position (`position()`/`getX/Y/Z`) for `location`-family
    /// predicates (`position`, `block` at feet/below) — `None` = no position.
    pub pos: Option<[f64; 3]>,
    /// `level().dimension()` resource name (`minecraft:overworld`…) for the
    /// `location.dimension` predicate.
    pub dimension: Option<&'a str>,
    /// Entity component lookup (`minecraft:sheep/color`, `minecraft:frog/
    /// variant`, …): name → the component's value as its encoded JSON.
    /// `components` predicates compare the serialized form exactly, so the
    /// provider supplies vanilla's codec output (e.g. `"white"`, not
    /// `"minecraft:white"`, for `sheep/color`; `"minecraft:warm"` for
    /// `frog/variant`).
    pub components: Option<&'a dyn Fn(&str) -> Option<serde_json::Value>>,
    /// `LivingEntity.getActiveEffectsMap()` — effect name → instance for the
    /// `effects` predicate.
    pub effects: Option<&'a dyn Fn(&str) -> Option<ActiveEffect>>,
}

/// `EntityFlagsPredicate` target values — the entity-side boolean snapshot the
/// `flags` predicate compares against ( fields in
/// codec order).
#[derive(Debug, Default, Clone, Copy)]
pub struct EntityFlagsState {
    pub is_on_ground: bool,
    pub is_on_fire: bool,
    pub is_sneaking: bool,
    pub is_sprinting: bool,
    pub is_swimming: bool,
    /// `isFallFlying || abilities.flying` (vanilla composes this inside
    /// `EntityFlagsPredicate.matches`).
    pub is_flying: bool,
    /// `LivingEntity.isBaby()`
    pub is_baby: bool,
    pub is_in_water: bool,
    /// `LivingEntity.isFallFlying` only (the `is_fall_flying` key).
    pub is_fall_flying: bool,
}

/// `Raider` state for `RaiderPredicate` (`has_raid`, `is_captain`).
#[derive(Debug, Clone, Copy)]
pub struct RaiderState {
    pub has_raid: bool,
    pub is_captain: bool,
}

/// `LivingEntity.getActiveEffectsMap()` entry — one `MobEffectInstance`.
#[derive(Debug, Clone, Copy)]
pub struct ActiveEffect {
    pub amplifier: i32,
    /// `MobEffectInstance.getDuration` (ticks; `INFINITE` = -1… `i32::MAX`,
    /// caller's choice — predicates only bound-check).
    pub duration: i32,
    pub ambient: bool,
    pub visible: bool,
}

/// An equipped item for `EntityEquipment` — the stack plus the mob's
/// `EquipmentDropChances.byEquipment(slot)` for the XP bonus gate
/// (`Mob.getBaseExperienceReward` adds `1 + nextInt(3)` per slot with a
/// non-empty stack whose drop chance is ≤ 1.0; vanilla's `EquipmentDropChances
/// .DEFAULT` is 0.085).
#[derive(Clone, Copy)]
pub struct EquippedItem<'a> {
    pub stack: &'a ItemStack,
    /// `dropChances.byEquipment(slot)` — `2.0` (guaranteed/kept) vs `0.085`
    /// natural equipment. XP bonus only counts `<= 1.0`.
    pub drop_chance: f32,
}

/// `EntityEquipmentPredicate`/`Mob.getBaseExperienceReward` slot map. Fields
/// not supplied count as `ItemStack.EMPTY` (predicates that inspect the slot
/// then fail; the XP bonus skips them).
#[derive(Default)]
pub struct EntityEquipment<'a> {
    pub head: Option<EquippedItem<'a>>,
    pub chest: Option<EquippedItem<'a>>,
    pub legs: Option<EquippedItem<'a>>,
    pub feet: Option<EquippedItem<'a>>,
    /// `EquipmentSlot.BODY` — animal armor (wolf armor, horse armor).
    pub body: Option<EquippedItem<'a>>,
    pub mainhand: Option<EquippedItem<'a>>,
    pub offhand: Option<EquippedItem<'a>>,
    /// `EquipmentSlot.SADDLE` — only used by `Mob.getBaseExperienceReward`;
    /// `EquipmentSlot.canIncreaseExperience()` excludes it, so it never
    /// contributes. Kept for completeness of the slot map.
    pub saddle: Option<EquippedItem<'a>>,
}

impl<'a> EntityEquipment<'a> {
    /// Simple `Option<&ItemStack>` slot constructor (drop chance = vanilla's
    /// `EquipmentDropChances.DEFAULT` 0.085 — natural-pickup equipment, so the
    /// XP bonus applies).
    pub fn of(
        head: Option<&'a ItemStack>,
        chest: Option<&'a ItemStack>,
        legs: Option<&'a ItemStack>,
        feet: Option<&'a ItemStack>,
        body: Option<&'a ItemStack>,
        mainhand: Option<&'a ItemStack>,
        offhand: Option<&'a ItemStack>,
        saddle: Option<&'a ItemStack>,
    ) -> Self {
        let wrap = |s: Option<&'a ItemStack>| {
            s.map(|stack| EquippedItem { stack, drop_chance: 0.085 })
        };
        EntityEquipment {
            head: wrap(head),
            chest: wrap(chest),
            legs: wrap(legs),
            feet: wrap(feet),
            body: wrap(body),
            mainhand: wrap(mainhand),
            offhand: wrap(offhand),
            saddle: wrap(saddle),
        }
    }

    fn slot(&self, s: EquipSlot) -> Option<&ItemStack> {
        match s {
            EquipSlot::Head => self.head,
            EquipSlot::Chest => self.chest,
            EquipSlot::Legs => self.legs,
            EquipSlot::Feet => self.feet,
            EquipSlot::Body => self.body,
            EquipSlot::Mainhand => self.mainhand,
            EquipSlot::Offhand => self.offhand,
        }
        .map(|e| e.stack)
    }
}

/// `DamageSource` — the `DAMAGE_SOURCE` context param as data. Vanilla's
/// `LootContextParamSets.ENTITY` path fills this in `Entity.dropFromLootTable`
/// via `withParameter(DAMAGE_SOURCE, damageSource)`,
/// `withOptionalParameter(ATTACKING_ENTITY, damageSource.getEntity())`,
/// `withOptionalParameter(DIRECT_ATTACKING_ENTITY, getDirectEntity())` and
/// `withOptionalParameter(LAST_DAMAGE_PLAYER, lastHurtByPlayer())`.
#[derive(Default)]
pub struct DamageSourceInfo<'a> {
    /// Damage type name (`minecraft:mob_attack`, `minecraft:arrow`, …) — the
    /// `tags` predicate looks it up in the `minecraft:damage_type` synced
    /// registry. `None` = unknown type (any `tags` check fails).
    pub damage_type: Option<&'a str>,
    /// `DamageSource.getDirectEntity()` — the projectile/immediate entity.
    /// Feeds the `direct_entity` predicate AND `direct_attacker` targets
    /// (when `LootContext::direct_attacker` is unset we read this, matching
    /// vanilla's param wiring).
    pub direct_entity: Option<&'a EntityInfo<'a>>,
    /// `DamageSource.getEntity()` — the responsible entity (e.g. the frog
    /// eating the magma cube, or the shooter). Feeds `source_entity`.
    pub source_entity: Option<&'a EntityInfo<'a>>,
    /// `DamageSource.isDirect()` — direct hit vs. indirect/environmental.
    pub is_direct: bool,
}

/// A present-but-propertyless entity ("something broke this"): matches
/// `entity_properties` with an empty predicate, fails `type` checks.
pub const PRESENT_ENTITY: EntityInfo<'static> = EntityInfo {
    type_name: None,
    enchantment_level: None,
    is_living: false,
    flags: EntityFlagsState {
        is_on_ground: false,
        is_on_fire: false,
        is_sneaking: false,
        is_sprinting: false,
        is_swimming: false,
        is_flying: false,
        is_baby: false,
        is_in_water: false,
        is_fall_flying: false,
    },
    equipment: EntityEquipment {
        head: None,
        chest: None,
        legs: None,
        feet: None,
        body: None,
        mainhand: None,
        offhand: None,
        saddle: None,
    },
    vehicle: None,
    passengers: &[],
    targeted_entity: None,
    slime_size: None,
    raider: None,
    sheared: None,
    fishing_open_water: None,
    lightning_fire: None,
    struck_entities: &[],
    looking_at: None,
    is_jockey: false,
    xp_level: 0,
    spectator: false,
    pos: None,
    dimension: None,
    components: None,
    effects: None,
};

/// Minimal `DataComponentGetter` for `copy_components` (`block_entity`
/// source): name → decoded component value, if present.
pub type ComponentSource<'a> = &'a dyn Fn(&str) -> Option<DataComponent>;

/// The entity roles an entity-sourced loot function reads (`LootContext.EntityTarget`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityRole {
    This,
    Killer,
    KillerPlayer,
    DirectKiller,
}

/// `(role, component name) → the entity's component`. `minecraft:custom_name` (copy_name),
/// `minecraft:profile` (fill_player_head) are asked for. `None` means the role has no such
/// component.
pub type EntityComponentSource<'a> = &'a dyn Fn(EntityRole, &str) -> Option<DataComponent>;

/// Pseudo component name a context answers with an entity's (or block entity's) save NBT as
/// `DataComponent::Nbt` (`copy_custom_data`'s `NbtProvider.get`). Not a real component name.
pub const ENTITY_SAVE_NBT: &str = "save_nbt";

/// `ItemStack.EMPTY` addressable as `&'static` — a bare `&EMPTY_STACK`
/// reference to the `const` would create a temporary.
pub(crate) static EMPTY_STACK_REF: ItemStack = EMPTY_STACK;

/// The level's environment-attribute lookup (`EnvironmentAttributes`, read as
/// `context.getLevel().environmentAttributes().getValue(context, attribute)`).
/// The server implements it over its environment layers.
pub trait EnvironmentAttributeLookup {
    /// The attribute's value at `origin` (the context's ORIGIN, `None` when the context has none), as
    /// a number: a boolean attribute reads 1.0 or 0.0. `None` when the level does not resolve the
    /// attribute, in which case the provider reads 0.0 (see `Eval::resolve_environment`).
    fn value(&self, attribute: &str, origin: Option<[f64; 3]>) -> Option<f32>;
}

/// `LootParams` subset covering `LootContextParamSets.BLOCK` (block drops)
/// and `LootContextParamSets.ENTITY` (mob drops).
#[derive(Default)]
pub struct LootContext<'a> {
    /// `BLOCK_STATE` — the state being broken.
    pub block_state: Option<BlockState>,
    /// `TOOL` — the item used (`LootContextParams.TOOL`). `None` behaves like
    /// vanilla's `ItemStack.EMPTY` for every predicate that inspects it
    /// (`items`/`count` fail on the empty stack, enchantment lookups are 0);
    /// it differs only for a predicate-less `match_tool`, which vanilla
    /// evaluates `true` against `ItemStack.EMPTY` — pass `Some(&EMPTY_STACK)`
    /// for that exact case.
    pub tool: Option<&'a ItemStack>,
    /// `THIS_ENTITY` — the breaker (`Block.getDrops(..., breaker, tool)`) or,
    /// in an entity context, the dying mob (`Entity.dropFromLootTable`).
    /// `entity_properties` conditions match on presence unless they check
    /// `type`. Vanilla omits it for piston/decay breaks → those yield no
    /// snow/chorus-fruit-style drops gated on `entity_properties`.
    pub this_entity: Option<&'a EntityInfo<'a>>,
    /// `TARGET_ENTITY` — the `/compute entity` target (`LootContextParams.TARGET_ENTITY`,
    /// `LootContextParamSets.COMMAND_COMPUTE_ENTITY`). Read by `target_entity` conditions.
    pub target_entity: Option<&'a EntityInfo<'a>>,
    /// `INTERACTING_ENTITY` — the player or mob that used the item on the block
    /// (`Block.dropFromBlockInteractLootTable`'s `interactingEntity`,;
    /// `LootContextParamSets.BLOCK_INTERACT`). `interacting_entity` targets read it.
    pub interacting_entity: Option<&'a EntityInfo<'a>>,
    /// `ATTACKING_ENTITY` — vanilla fills it with `damageSource.getEntity()`
    /// (the killer: the player behind an arrow, the frog eating a magma
    /// cube). `random_chance_with_enchanted_bonus` (looting) and
    /// `enchanted_count_increase` read this entity's enchantment levels.
    pub attacker: Option<&'a EntityInfo<'a>>,
    /// `DIRECT_ATTACKING_ENTITY` — vanilla fills it with
    /// `damageSource.getDirectEntity()` (the projectile). `None` falls back
    /// to `damage_source.direct_entity` when evaluating `direct_attacker`
    /// entity targets, mirroring vanilla's param wiring.
    pub direct_attacker: Option<&'a EntityInfo<'a>>,
    /// `LAST_DAMAGE_PLAYER` — the last player that hurt the entity
    /// (`lastHurtByPlayer()`). `killed_by_player` tests presence;
    /// `attacking_player` entity targets read it.
    pub attacking_player: Option<&'a EntityInfo<'a>>,
    /// `DAMAGE_SOURCE` — the killing blow (`damage_source_properties`
    /// predicate: `tags`, `direct_entity`, `source_entity`, `is_direct`).
    pub damage_source: Option<&'a DamageSourceInfo<'a>>,
    /// `ORIGIN` — the death/block position. `damage_source_properties` fails
    /// outright when absent (vanilla `DamageSourceCondition.test` requires
    /// both ORIGIN and DAMAGE_SOURCE).
    pub origin: Option<[f64; 3]>,
    /// `EXPLOSION_RADIUS` — `Some(radius)` for the `DESTROY_WITH_DECAY`
    /// explosion interaction (`BlockBehaviour.onExplosionHit`).
    pub explosion_radius: Option<f32>,
    /// `BLOCK_ENTITY` component getter (`block_entity` copy source).
    pub block_entity_components: Option<ComponentSource<'a>>,
    /// `LootParams.dynamicDrops` — e.g. `minecraft:sherds` for
    /// `decorated_pot`. Called with the dynamic-drop id; push produced stacks.
    pub dynamic_drop: Option<&'a dyn Fn(&str, &mut Vec<ItemStack>)>,
    /// `block_at(dx,dy,dz)` → state at `ORIGIN + (dx,dy,dz)`; needed by
    /// `location_check` (tall fern/grass half matching). `None` makes
    /// `location_check` evaluate `false` (≈ no world access).
    pub block_at: Option<&'a dyn Fn(i32, i32, i32) -> Option<BlockState>>,
    /// `block_at_pos(x,y,z)` → state at absolute block position — used by
    /// entity `location`/`stepping_on`/`movement_affected_by` predicates,
    /// whose sample point is the *predicate entity's* position (not
    /// necessarily ORIGIN). `None` makes `block` sub-checks fail.
    pub block_at_pos: Option<&'a dyn Fn(i32, i32, i32) -> Option<BlockState>>,
    /// `biome_at(x,y,z)` → the `minecraft:worldgen/biome` synced id at an
    /// absolute block position (`ServerLevel.getBiome`, `LocationPredicate
    /// ). `None`, or no chunk at the position, is vanilla's
    /// `!level.isLoaded(pos)`: the `biomes`/`structures`/`smokey` checks fail
    pub biome_at: Option<&'a dyn Fn(i32, i32, i32) -> Option<u16>>,
    /// `structures_at(x,y,z, match)` — `StructureManager
    /// .getStructureWithPieceAt(pos, set)`:
    /// whether any structure piece covering the position belongs to a
    /// structure `match` accepts (the holder-set name test `LocationPredicate
    ///  applies).
    pub structures_at: Option<&'a dyn Fn(i32, i32, i32, &dyn Fn(&str) -> bool) -> bool>,
    /// `context.getLevel().dimension()` ( and
    ///  compare against it). `None` = the
    /// level's dimension is not modelled in this context; a `dimension`
    /// half then fails.
    pub dimension: Option<&'a str>,
    /// The level's environment attributes (`context.getLevel().environmentAttributes().getValue(context,
    /// attribute)`), supplied by the server. `None` means the
    /// context has no level; an `environment_attribute` provider then has no value to read.
    pub environment: Option<&'a dyn EnvironmentAttributeLookup>,
    /// `ExplorationMapFunction`'s world half: the structure search + map
    /// creation for `minecraft:exploration_map`. `None` matches vanilla's
    /// missing `ORIGIN` parameter (the stack is returned unchanged).
    pub exploration_map: Option<&'a dyn Fn(&crate::trade::ExplorationMap, mc_data::item::Item) -> Option<ItemStack>>,
    /// `LootParams.luck` (Luck attribute; block contexts: 0).
    pub luck: f32,
    /// `ADDITIONAL_COST_COMPONENT_ALLOWED` — presence of the
    /// param, not its value: vanilla only tests it with `hasParameter`
    /// Only
    /// `LootContextParamSets.VILLAGER_TRADE` carries it, and
    /// the only write is `AbstractVillager.addOffersFromTradeSet`.
    /// `false` (the default) is vanilla's "param absent", so the chest/block/entity paths — whose
    /// param sets do not list it — write no `additional_trade_cost`.
    pub additional_cost_component_allowed: bool,
    /// `ENCHANTMENT_LEVEL` param (for the `enchantment_level` number
    /// provider; vanilla `getParameter` throws when unset — we return 0).
    pub enchantment_level: i32,
    /// `GameRules.KEEP_INVENTORY` — only consulted by
    /// [`base_experience_reward`] for `minecraft:player`
    /// (`Player.getBaseExperienceReward`).
    pub keep_inventory: bool,
    /// The datapack item-modifier registry that `reference` functions resolve against. `None` when
    /// the caller has no registry, and `reference` then keeps the stack.
    pub item_modifiers: Option<&'a dyn ItemModifierLookup>,
    /// The datapack predicate registry that `reference` conditions (and bare-id
    /// predicate holders) resolve against before falling back to embedded vanilla
    /// predicates.
    pub predicates: Option<&'a dyn PredicateLookup>,
    /// Whether it is currently raining in the context's level (`weather_check`).
    pub raining: Option<bool>,
    /// Whether it is currently thundering in the context's level (`weather_check`).
    pub thundering: Option<bool>,
    /// Current level day time in ticks (`time_check`).
    pub day_time: Option<i64>,
    /// Scoreboard objective lookup for `(entity_target, objective)` (`entity_scores`).
    pub entity_score: Option<&'a dyn Fn(EntityTarget, &str) -> Option<i32>>,
    /// Entity components for the `this`/`killer`/`killer_player`/`direct_killer` roles, read by
    /// `copy_name` and `fill_player_head`. `None` when the caller has no entity
    /// data, and those functions keep the stack.
    pub entity_components: Option<EntityComponentSource<'a>>,
    /// `ContainerComponentManipulators.BUNDLE_CONTENTS.setContents` (`ContainerComponentManipulators
    /// ): replace the bundle's contents with `(stack, stacks)`'s `stacks`, in order,
    /// through `BundleContents.Mutable.tryInsert` — the weight-limited insert (`1/maxStackSize` per
    /// item, a nested bundle adds `1/16`, at most weight 1). The weight model reads item default
    /// components, which this crate does not own, so the host supplies it; `None` leaves the stack
    /// unchanged (the `container` and `charged_projectiles` manipulators need no host data).
    pub bundle_set_contents: Option<&'a dyn Fn(&ItemStack, &[ItemStack]) -> ItemStack>,
}

/// `ItemStack.EMPTY` — air, count 0. Equivalent to the `TOOL` param vanilla
/// sets for non-player breaks (`Block.getDrops(state, level, pos, be)`).
pub const EMPTY_STACK: ItemStack = ItemStack {
    item: Item::AIR,
    count: 0,
    patch: DataComponentPatch::EMPTY,
};

impl std::fmt::Debug for LootContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LootContext")
            .field("block_state", &self.block_state)
            .field("tool", &self.tool.map(|t| t.item.name()))
            .field("explosion_radius", &self.explosion_radius)
            .field("luck", &self.luck)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Enchantment/component helpers
// ---------------------------------------------------------------------------

/// Enchantment index in the `minecraft:enchantment` synced registry — the wire
/// value stored in `DataComponent::Enchantments` is this plain index
/// (`Enchantment.STREAM_CODEC` = `ByteBufCodecs.holderRegistry`, which writes
/// the raw id).
#[inline]
fn enchantment_id(name: &str) -> Option<u16> {
    let reg = mc_rules::enchant::active_registry();
    let id = if name.contains(':') {
        reg.id_of(name)?
    } else {
        reg.id_of(&ns_of(name))?
    };
    u16::try_from(id).ok()
}

fn enchantment_name(entry_id: i32) -> Option<&'static str> {
    mc_rules::enchant::active_registry().name_of(entry_id)
}

/// `ItemEnchantments` map from a stack's patch: `(enchantment name, level)`.
/// Empty if the component is absent (patch holds only diffs from defaults —
/// no vanilla item has default enchantments).
fn enchantment_pairs(stack: &ItemStack, component: &str) -> Vec<(String, i32)> {
    let Some(DataComponent::Enchantments(list)) = stack.patch.get_named(&ns_of(component)) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|(entry_id, level)| {
            enchantment_name(*entry_id).map(|n| (n.to_string(), *level))
        })
        .collect()
}

/// `EnchantmentHelper.getItemEnchantmentLevel(ench, tool)` — reads the
/// `minecraft:enchantments` component.
pub fn enchantment_level(stack: &ItemStack, enchantment: &str) -> i32 {
    if stack.patch.is_empty() {
        return 0;
    }
    stack
        .patch
        .get(mc_data::components::ENCHANTMENTS)
        .and_then(|c| match c {
            DataComponent::Enchantments(list) if !list.is_empty() => Some(list),
            _ => None,
        })
        .and_then(|list| {
            let want = enchantment_id(enchantment)? as i32;
            list.iter().find(|(h, _)| *h == want).map(|(_, l)| *l)
        })
        .unwrap_or(0)
}

/// `ItemStack.addUnsafeEnchantment(enchantment, level)` — sets (or
/// raises) an entry in the `minecraft:enchantments` component.
/// Returns the new level (`0` when the enchantment does not exist
/// in the synced registry — the write is a no-op then, matching
/// Bukkit's silent miss on an unknown key). The list order is the
/// write order; the wire codec sorts by entry id on encode.
pub fn add_enchantment(
    stack: &mut ItemStack,
    enchantment: &str,
    level: i32,
) -> i32 {
    let Some(id) = enchantment_id(enchantment) else {
        return 0;
    };
    let id = id as i32;
    let existing = stack
        .patch
        .get(mc_data::components::ENCHANTMENTS)
        .and_then(|c| match c {
            DataComponent::Enchantments(list) => Some(list.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let mut list = existing;
    if let Some(entry) = list.iter_mut().find(|(h, _)| *h == id) {
        entry.1 = level;
    } else {
        list.push((id, level));
    }
    set_component(stack, "minecraft:enchantments", DataComponent::Enchantments(list));
    level
}

fn holder_set_matches(set: &ItemSet, registry_name: &str, name: &str, id: u16) -> bool {
    match set {
        ItemSet::Tag(tag) => tags::contains(registry_name, tag, id),
        ItemSet::Names(names) => names.iter().any(|n| n == name),
    }
}

/// `MobEffectsPredicate.matches(entity)`: every listed effect must be active and satisfy its
/// instance predicate (`null` instance fails outright). `get` reads the entity's active effects.
pub fn mob_effects_match(
    pred: &[(String, EffectInstancePredicate)],
    get: &dyn Fn(&str) -> Option<ActiveEffect>,
) -> bool {
    pred.iter().all(|(effect, p)| {
        let Some(inst) = get(effect) else { return false };
        p.amplifier.matches(inst.amplifier)
            && p.duration.matches(inst.duration)
            && !p.ambient.is_some_and(|a| a != inst.ambient)
            && !p.visible.is_some_and(|v| v != inst.visible)
    })
}

/// `StatePropertiesPredicate.matches(state)` — exact matchers; ranged matchers compare
/// numerically (only reachable via datapack, never in vanilla block data).
pub fn state_properties_match(state: BlockState, props: &[PropertyMatcher]) -> bool {
    props.iter().all(|m| {
        let Some(actual) = state.property(&m.name) else {
            return false;
        };
        match &m.value {
            PropValue::Exact(v) => actual == v,
            PropValue::Ranged { min, max } => {
                let Ok(a) = actual.parse::<i64>() else { return false };
                let lo_ok = match min.as_deref().map(str::parse::<i64>) {
                    None => true,
                    Some(Ok(l)) => a >= l,
                    Some(Err(_)) => false,
                };
                let hi_ok = match max.as_deref().map(str::parse::<i64>) {
                    None => true,
                    Some(Ok(h)) => a <= h,
                    Some(Err(_)) => false,
                };
                lo_ok && hi_ok
            }
        }
    })
}

/// `LocationPredicate.BlockPredicate.matches(state)`: the holder set, then the state properties.
/// Shared by `location_check` and the `enter_block` trigger.
pub fn block_predicate_matches(p: &BlockPredicate, state: BlockState) -> bool {
    let blocks_ok = match &p.blocks {
        None => true,
        Some(set) => holder_set_matches(set, "minecraft:block", state.block().name(), state.block().0),
    };
    blocks_ok && state_properties_match(state, &p.state)
}

/// `CampfireBlock.isSmokeyPos`: the five cells
/// below the point, a lit campfire (`BlockTags.CAMPFIRES` + `LIT`) smokes it, and a cell whose collision shape
/// blocks the smoke post decides via the cell under it.
pub fn is_smokey_at(x: i32, y: i32, z: i32, block_at: &dyn Fn(i32, i32, i32) -> Option<BlockState>) -> bool {
    for i in 1..=5 {
        let Some(state) = block_at(x, y - i, z) else {
            return false;
        };
        if is_lit_campfire(state) {
            return true;
        }
        if smoke_post_blocked(state) {
            return block_at(x, y - i - 1, z).is_some_and(is_lit_campfire);
        }
    }
    false
}

/// `CampfireBlock.isLitCampfire`.
fn is_lit_campfire(state: BlockState) -> bool {
    state.property("lit") == Some("true") && tags::contains("minecraft:block", "campfires", state.block().0)
}

/// `Shapes.joinIsNotEmpty(SHAPE_VIRTUAL_POST, collisionShape, AND)`
/// the post is `Block.column(4.0, 0.0, 16.0)`
/// the central 4×4 column over the full height (x/z
/// 6..16ths) — so any collision AABB crossing x/z 6..10 blocks the smoke.
fn smoke_post_blocked(state: BlockState) -> bool {
    state.collision_shape().iter().any(|bb| {
        bb.max_x > 6.0 / 16.0
            && bb.min_x < 10.0 / 16.0
            && bb.max_z > 6.0 / 16.0
            && bb.min_z < 10.0 / 16.0
            && bb.max_y > 0.0
            && bb.min_y < 1.0
    })
}

/// Item ids of an item tag (`BuiltInRegistries.ITEM.getTagOrEmpty`, tag order).
fn tag_items(tag: &str) -> Vec<Item> {
    tags::get("minecraft:item", tag)
        .map(|ids| ids.iter().map(|id| Item(*id as u16)).collect())
        .unwrap_or_default()
}

/// `ItemMeta.removeEnchant` / `removeStoredEnchant` over registry names
/// (`COLD_WEAPONS`'s fire-aspect sweep, the KNOCKBACK_OFF kit sweep): every
/// entry of `minecraft:enchantments` / `minecraft:stored_enchantments` whose
/// registry name is in `names` is dropped. An emptied `stored_enchantments`
/// on an `ENCHANTED_BOOK` downgrades it to a plain `BOOK` (Java rule).
/// Returns whether any entry was removed.
pub fn strip_named_enchants(stack: &mut ItemStack, names: &[&str]) -> bool {
    let hit = |id: i32| {
        if id < 0 {
            return false;
        }
        let entry = mc_data::synced::ALL
            .iter()
            .find(|r| r.name == "minecraft:enchantment")
            .and_then(|r| r.entries.get(id as usize))
            .copied()
            .unwrap_or("");
        let bare = entry.strip_prefix("minecraft:").unwrap_or(entry);
        names
            .iter()
            .any(|n| n.strip_prefix("minecraft:").unwrap_or(n) == bare)
    };
    let mut touched = false;
    for comp_name in ["minecraft:enchantments", "minecraft:stored_enchantments"] {
        let cleaned = match stack.patch.get_named(comp_name) {
            Some(DataComponent::Enchantments(list)) => {
                let keep: Vec<(i32, i32)> =
                    list.iter().copied().filter(|(id, _)| !hit(*id)).collect();
                if keep.len() != list.len() {
                    touched = true;
                    Some(keep)
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(keep) = cleaned {
            if keep.is_empty() {
                stack.patch.clear_named(comp_name);
                if comp_name == "minecraft:stored_enchantments"
                    && stack.item.name() == "minecraft:enchanted_book"
                {
                    if let Some(item) = mc_data::item::Item::from_name("minecraft:book") {
                        stack.item = item;
                    }
                }
            } else {
                set_component(stack, comp_name, DataComponent::Enchantments(keep));
            }
        }
    }
    touched
}

/// `EnchantmentPredicate.containedIn` over resolved `(name, level)` pairs.
fn enchantment_subpred(p: &EnchantmentSubPredicate, applied: &[(String, i32)]) -> bool {
    match &p.enchantments {
        Some(set) => applied.iter().any(|(name, level)| {
            if *level == 0 || !p.levels.matches(*level) {
                return false;
            }
            match set {
                ItemSet::Tag(tag) => enchantment_id(name)
                    .is_some_and(|id| tags::contains("minecraft:enchantment", tag, id)),
                ItemSet::Names(names) => names.iter().any(|n| n == name),
            }
        }),
        None => {
            if p.levels.min.is_none() && p.levels.max.is_none() {
                !applied.is_empty()
            } else {
                applied.iter().any(|(_, l)| p.levels.matches(*l))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// Weight-bearing leaf produced by `expand` — vanilla `LootPoolEntry`
/// (`LootPoolSingletonContainer.EntryBase` + the anonymous expanded-tag
/// entries in `TagEntry.expandTag`).
struct Leaf<'m> {
    weight: i32,
    quality: i32,
    /// The entry's `modifier`: vanilla applies it to every leaf the container
    /// emits, expanded or not (`LootPoolEntryContainer.adjustOutput`).
    functions: &'m [LootFunction],
    /// The `modifier` of every composite entry above this leaf, innermost first (`adjustOutput` runs
    /// once per enclosing container). Applied after the leaf's own functions and before the pool's.
    ancestors: SmallVec<[&'m [LootFunction]; 2]>,
    kind: LeafKind<'m>,
}

/// The composite `modifier` chain a child of a composite entry sees (`LootPoolEntryContainer.adjustOutput`): the composite's own functions in front of the chain it sits in,
/// innermost first. `None` when the composite has no modifier, so its children keep the chain they have.
fn child_ancestors<'e>(
    functions: &'e [LootFunction],
    anc: &[&'e [LootFunction]],
) -> Option<SmallVec<[&'e [LootFunction]; 2]>> {
    if functions.is_empty() {
        return None;
    }
    let mut chain = SmallVec::with_capacity(anc.len() + 1);
    chain.push(functions);
    chain.extend_from_slice(anc);
    Some(chain)
}

enum LeafKind<'m> {
    /// `minecraft:item` — pre-resolved `Item`, produces `new ItemStack(item)`.
    Item(Option<Item>),
    /// `minecraft:empty` — produces nothing (still consumes the roll).
    Empty,
    /// `minecraft:dynamic` — `context.addDynamicDrops(name, output)`.
    Dynamic(&'m str),
    /// `minecraft:tag` with `expand:false` — one stack per item in the tag.
    Tag(&'m str),
    /// `expand:true` — a single pre-resolved item.
    ExpandedItem(Item),
    /// `minecraft:loot_table` — recurse into the named/inline table.
    TableRef(&'m NestedTable),
}

/// The tables of a `HolderSet<LootTable>` (`NestedLootTable.value`): a list yields its members,
/// a single table yields itself.
fn holder_set_members(table: &NestedTable) -> &[NestedTable] {
    match table {
        NestedTable::List(list) => list.as_slice(),
        single => std::slice::from_ref(single),
    }
}

/// The item modifiers a `reference` function resolves against (`FunctionReference`): the server's
/// `item_modifier` registry.
pub trait ItemModifierLookup {
    /// The item modifier registered under `name` (`minecraft:`-qualified), if any.
    fn item_modifier(&self, name: &str) -> Option<&LootFunction>;
}

/// Resolution outcome for a datapack `minecraft:predicate` lookup.
pub enum PredicateResolve<'a> {
    /// Found a pack-defined or pack-overridden predicate.
    Found(&'a LootCondition),
    /// Explicitly masked out by a pack's `pack.mcmeta` `filter.block` (do not
    /// fall back to vanilla).
    Masked,
    /// Not provided by any pack; caller may fall back to embedded vanilla
    /// predicates.
    NotOverridden,
}

/// The datapack `minecraft:predicate` registry resolved by `LootCondition::Reference`.
pub trait PredicateLookup {
    fn resolve_predicate(&self, name: &str) -> PredicateResolve<'_>;
}

pub fn vanilla_predicate(name: &str) -> Option<&'static LootCondition> {
    static VANILLA_PREDICATES: std::sync::LazyLock<rustc_hash::FxHashMap<String, LootCondition>> =
        std::sync::LazyLock::new(|| {
            let mut map = rustc_hash::FxHashMap::default();
            if let Ok(preds) = crate::tables_data::load_predicates() {
                for (id, json) in preds {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&json) {
                        if let Ok(cond) = crate::model::parse_condition(&v) {
                            map.insert(id, cond);
                        }
                    }
                }
            }
            map
        });
    VANILLA_PREDICATES.get(name)
}

/// Evaluation state (a `LootContext` + RNG + visited set + output).
pub struct Eval<'m, 'c, R: LootRng> {
    ctx: &'c LootContext<'c>,
    rng: &'m mut R,
    tables: Option<&'m LootTables>,
    /// `LootContext.visitedElements` — recursion guard on table identity.
    visited: Vec<usize>,
    /// Final output — stacks after their full function pipeline, split by
    /// `createStackSplitter` rules.
    out: Vec<ItemStack>,
    /// `minecraft:enchantment` registry the loot functions read: the vanilla
    /// set by default, a borrowed per-server registry (with pack entries) when
    /// the caller uses [`Eval::with_enchantments`]. A borrow, so the hot path
    /// pays no copy.
    enchantments: &'m mc_rules::enchant::Enchantments,
    /// The item modifiers `reference` functions resolve against; `None` when the caller has none.
    modifiers: Option<&'c dyn ItemModifierLookup>,
    /// `LootTable.createStackSplitter` has no empty check: a count-0 stack reaches the output.
    /// The `dropResources` / `dropFromBlockInteractLootTable` callers keep those stacks (their `popResource` still
    /// draws the scatter); the default drop lists skip them.
    keep_empty: bool,
}

impl<'m, 'c, R: LootRng> Eval<'m, 'c, R> {
    pub fn new(ctx: &'c LootContext<'c>, tables: Option<&'m LootTables>, rng: &'m mut R) -> Self {
        Eval {
            ctx,
            rng,
            tables,
            visited: Vec::new(),
            out: Vec::new(),
            enchantments: mc_rules::enchant::active_registry(),
            modifiers: ctx.item_modifiers,
            keep_empty: false,
        }
    }

    /// Install the server's enchantment registry (vanilla set + pack entries)
    /// for this evaluation — the loot functions resolve ids against it.
    pub fn with_enchantments(mut self, reg: &'m mc_rules::enchant::Enchantments) -> Self {
        self.enchantments = reg;
        self
    }

    /// Keep the count-0 stacks the splitter accepts (see the `keep_empty` field).
    pub fn with_keep_empty(mut self) -> Self {
        self.keep_empty = true;
        self
    }

    /// Run a whole table; returns the stacks (borrowed out of `self.out`).
    pub fn eval(mut self, table: &'m LootTable) -> Vec<ItemStack> {
        self.eval_table(table, &[]);
        self.out
    }

    fn mth_floor(f: f32) -> i32 {
        f.floor() as i32
    }

    // -- number providers ---------------------------------------------------

    /// `NumberProvider.getFloat`. The providers that embed loot conditions
    /// (`conditional`, `number_dispatcher`) are resolved against this evaluator's context in
    /// two passes: the conditions are collected first, answered by [`Eval::test`], and the
    /// provider then rolled with those answers.
    fn get_float(&mut self, np: &NumberProvider) -> f32 {
        let np = &resolve_environment(np, self.ctx.environment, self.ctx.origin);
        let level = self.ctx.enchantment_level;
        let answers = self.condition_answers(np);
        let mut i = 0usize;
        let mut test = |_: &LootCondition| {
            let a = answers.get(i).copied().unwrap_or(false);
            i += 1;
            a
        };
        number_get_float_with(np, level, &mut *self.rng, &mut test)
    }

    /// `NumberProvider.getInt` — per-type overrides (default =
    /// `Math.round(getFloat())` — `f32::round` matches `Math.round` for the
    /// non-negative values loot tables use).
    fn get_int(&mut self, np: &NumberProvider) -> i32 {
        let np = &resolve_environment(np, self.ctx.environment, self.ctx.origin);
        let level = self.ctx.enchantment_level;
        let answers = self.condition_answers(np);
        let mut i = 0usize;
        let mut test = |_: &LootCondition| {
            let a = answers.get(i).copied().unwrap_or(false);
            i += 1;
            a
        };
        number_get_int_with(np, level, &mut *self.rng, &mut test)
    }

    /// Answers for every condition the provider tree embeds, in the order
    /// [`number_get_float_with`] walks them.
    fn condition_answers(&mut self, np: &NumberProvider) -> Vec<bool> {
        let mut conds: Vec<&LootCondition> = Vec::new();
        collect_conditions(np, &mut conds);
        conds.into_iter().map(|c| self.test(c)).collect()
    }

    /// Answers for every condition a value check embeds: the `value` provider, then the range
    /// bounds (`min` before `max`), in the order `number_get_int_with` and `range_matches_int` draw them.
    fn value_check_answers(&mut self, value: &NumberProvider, range: &RangePredicate) -> Vec<bool> {
        let mut conds: Vec<&LootCondition> = Vec::new();
        collect_conditions(value, &mut conds);
        match range {
            RangePredicate::Point(v) => collect_conditions(v, &mut conds),
            RangePredicate::Line { min, max } => {
                for bound in [min, max].into_iter().flatten() {
                    collect_conditions(bound, &mut conds);
                }
            }
        }
        conds.into_iter().map(|c| self.test(c)).collect()
    }

    // -- tables/pools ---------------------------------------------------------

    /// `LootTable.getRandomItemsRaw` — visited guard + pool loop. `outer` is
    /// the function pipeline that runs after this table's own pool/table
    /// functions (non-empty only for nested `loot_table` entries).
    fn eval_table<'e>(&mut self, table: &'e LootTable, outer: &[&'e [LootFunction]]) {
        let key = table as *const LootTable as usize;
        if self.visited.contains(&key) {
            return; // vanilla logs "Detected infinite loop in loot tables"
        }
        self.visited.push(key);
        for pool in &table.pools {
            self.eval_pool(pool, &table.functions, outer);
        }
        self.visited.pop();
    }

    /// `LootPool.addRandomItems`: condition check, then
    /// `rolls.getInt + floor(bonusRolls.getFloat * luck)` weighted picks.
    fn eval_pool<'e>(
        &mut self,
        pool: &'e LootPool,
        table_fns: &'e [LootFunction],
        outer: &[&'e [LootFunction]],
    ) {
        if !self.test_all(&pool.conditions) {
            return;
        }
        let count =
            self.get_int(&pool.rolls) + Self::mth_floor(self.get_float(&pool.bonus_rolls) * self.ctx.luck);
        // pipeline for this pool: pool fns → table fns → outer
        let mut pipeline: SmallVec<[&'e [LootFunction]; 4]> =
            SmallVec::with_capacity(outer.len() + 2);
        pipeline.push(pool.functions.as_slice());
        pipeline.push(table_fns);
        pipeline.extend_from_slice(outer);
        for _ in 0..count.max(0) {
            self.add_random_item(pool, &pipeline);
        }
    }

    /// `LootPool.addRandomItem`: expand entries, collect positive weights,
    /// pick weighted, create.
    fn add_random_item<'e>(&mut self, pool: &'e LootPool, pipeline: &[&'e [LootFunction]]) {
        let mut valid: SmallVec<[Leaf<'e>; 4]> = SmallVec::new();
        for entry in &pool.entries {
            self.expand(entry, &mut valid);
        }
        let mut total = 0i32;
        for leaf in &valid {
            total = total.saturating_add(self.weight(leaf));
        }
        if valid.is_empty() || total == 0 {
            return;
        }
        let chosen = if valid.len() == 1 {
            &valid[0]
        } else {
            let mut index = self.rng.next_i32(total);
            let mut pick = &valid[0];
            for leaf in &valid {
                index -= self.weight(leaf);
                if index < 0 {
                    pick = leaf;
                    break;
                }
            }
            pick
        };
        self.create(chosen, pipeline);
    }

    /// `EntryBase.getWeight`: `max(floor(weight + quality*luck), 0)`.
    fn weight<'e>(&self, leaf: &Leaf<'e>) -> i32 {
        Self::mth_floor(leaf.weight as f32 + leaf.quality as f32 * self.ctx.luck).max(0)
    }

    // -- entries -------------------------------------------------------------

    fn test_all(&mut self, conditions: &[LootCondition]) -> bool {
        conditions.iter().all(|c| self.test(c))
    }

    /// `ComposableEntryContainer.expand`.
    fn expand<'e>(&mut self, entry: &'e Entry, out: &mut SmallVec<[Leaf<'e>; 4]>) {
        self.expand_check(entry, out, &[]);
    }

    /// expand + returns whether this entry contributed (composite `or`/`and`
    /// semantics: `AlternativesEntry`/`SequentialEntry` compose children with
    /// short-circuit; `EntryGroup` ignores results and is always true). `anc` is the chain of
    /// composite `modifier`s above `entry`, innermost first (see [`child_ancestors`]).
    fn expand_check<'e>(
        &mut self,
        entry: &'e Entry,
        out: &mut SmallVec<[Leaf<'e>; 4]>,
        anc: &[&'e [LootFunction]],
    ) -> bool {
        match entry {
            Entry::Item(s) => self.leaf(s, LeafKind::Item(s.inner.item), out, anc),
            Entry::Empty(s) => self.leaf(s, LeafKind::Empty, out, anc),
            Entry::Dynamic(s) => self.leaf(s, LeafKind::Dynamic(s.inner.as_str()), out, anc),
            Entry::Tag(s) => {
                if !self.test_all(&s.conditions) {
                    return false;
                }
                if s.inner.expand {
                    // TagEntry.expandTag: one entry per item, each with the
                    // tag entry's weight/quality; the modifier wraps every one (`adjustOutput`).
                    for item in tag_items(&s.inner.tag) {
                        out.push(Leaf {
                            weight: s.weight,
                            quality: s.quality,
                            functions: s.functions.as_slice(),
                            ancestors: SmallVec::from_slice(anc),
                            kind: LeafKind::ExpandedItem(item),
                        });
                    }
                    true
                } else {
                    out.push(Leaf {
                        weight: s.weight,
                        quality: s.quality,
                        functions: s.functions.as_slice(),
                        ancestors: SmallVec::from_slice(anc),
                        kind: LeafKind::Tag(&s.inner.tag),
                    });
                    true
                }
            }
            Entry::TableRef(s) => {
                if !self.test_all(&s.conditions) {
                    return false;
                }
                if s.inner.expand {
                    // NestedLootTable.addExpandedEntries: one entry
                    // per table of the set, each with the container's weight/quality.
                    for table in holder_set_members(&s.inner.table) {
                        out.push(Leaf {
                            weight: s.weight,
                            quality: s.quality,
                            functions: s.functions.as_slice(),
                            ancestors: SmallVec::from_slice(anc),
                            kind: LeafKind::TableRef(table),
                        });
                    }
                } else {
                    // NestedLootTable.addUnexpandedEntry: one entry
                    // rolling every table of the set.
                    out.push(Leaf {
                        weight: s.weight,
                        quality: s.quality,
                        functions: s.functions.as_slice(),
                        ancestors: SmallVec::from_slice(anc),
                        kind: LeafKind::TableRef(&s.inner.table),
                    });
                }
                true
            }
            // `SlotLoot` emits the items the slot source provides; the
            // slot collections are runtime state the embedded registries never reference, so the
            // entry contributes nothing here (vanilla with no such slots does the same).
            Entry::Slot(s) => self.leaf(s, LeafKind::Empty, out, anc),
            Entry::Alternatives { children, conditions, functions } => {
                if !self.test_all(conditions) {
                    return false;
                }
                let chain = child_ancestors(functions, anc);
                let anc = chain.as_deref().unwrap_or(anc);
                for c in children {
                    if self.expand_check(c, out, anc) {
                        return true;
                    }
                }
                false
            }
            Entry::Group { children, conditions, functions } => {
                if !self.test_all(conditions) {
                    return false;
                }
                let chain = child_ancestors(functions, anc);
                let anc = chain.as_deref().unwrap_or(anc);
                for c in children {
                    self.expand_check(c, out, anc);
                }
                true
            }
            Entry::Sequence { children, conditions, functions } => {
                if !self.test_all(conditions) {
                    return false;
                }
                let chain = child_ancestors(functions, anc);
                let anc = chain.as_deref().unwrap_or(anc);
                for c in children {
                    if !self.expand_check(c, out, anc) {
                        return false;
                    }
                }
                true
            }
        }
    }

    /// `LootPoolSingletonContainer.expand` — conditions then push.
    fn leaf<'e, T>(
        &mut self,
        s: &'e Singleton<T>,
        kind: LeafKind<'e>,
        out: &mut SmallVec<[Leaf<'e>; 4]>,
        anc: &[&'e [LootFunction]],
    ) -> bool {
        if self.test_all(&s.conditions) {
            out.push(Leaf {
                weight: s.weight,
                quality: s.quality,
                functions: s.functions.as_slice(),
                ancestors: SmallVec::from_slice(anc),
                kind,
            });
            true
        } else {
            false
        }
    }

    /// `LootPoolEntry.createItemStack` — produce the base stack(s), then push
    /// each through `leaf_fns → pipeline`.
    fn create<'e>(&mut self, leaf: &Leaf<'e>, pipeline: &[&'e [LootFunction]]) {
        match leaf.kind {
            LeafKind::Item(Some(item)) => {
                self.produce(leaf, pipeline, fresh_stack(item));
            }
            LeafKind::Item(None) | LeafKind::Empty => {}
            LeafKind::Dynamic(name) => {
                if let Some(f) = self.ctx.dynamic_drop {
                    let mut produced = Vec::new();
                    f(name, &mut produced);
                    for stack in produced {
                        self.produce(leaf, pipeline, stack);
                    }
                }
            }
            LeafKind::Tag(tag) => {
                for item in tag_items(tag) {
                    self.produce(leaf, pipeline, fresh_stack(item));
                }
            }
            LeafKind::ExpandedItem(item) => {
                self.produce(leaf, pipeline, fresh_stack(item));
            }
            LeafKind::TableRef(nested) => {
                // NestedLootTable.createItemStack → getRandomItemsRaw(ctx,
                // output) where output already wraps this leaf's functions.
                let mut p2: Vec<&'e [LootFunction]> =
                    Vec::with_capacity(pipeline.len() + 1);
                p2.push(leaf.functions);
                p2.extend_from_slice(&leaf.ancestors);
                p2.extend_from_slice(pipeline);
                match nested {
                    NestedTable::Ref(name) => {
                        if let Some(t) = self.tables.and_then(|t| t.get(name)) {
                            self.eval_table(t, &p2);
                        }
                    }
                    NestedTable::Inline(t) => self.eval_table(t, &p2),
                    // `HolderSet<LootTable>`: every table of the set is nested, in order.
                    NestedTable::List(list) => {
                        for nested in list {
                            match nested {
                                NestedTable::Ref(name) => {
                                    if let Some(t) = self.tables.and_then(|t| t.get(name)) {
                                        self.eval_table(t, &p2);
                                    }
                                }
                                NestedTable::Inline(t) => self.eval_table(t, &p2),
                                NestedTable::List(inner) => {
                                    let _ = inner; // lists of lists do not occur in vanilla data
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Apply `leaf.functions` then `pipeline`, then `emit` (stack-split).
    fn produce<'e>(&mut self, leaf: &Leaf<'e>, pipeline: &[&'e [LootFunction]], mut stack: ItemStack) {
        stack = self.apply_all(leaf.functions, stack);
        for functions in &leaf.ancestors {
            stack = self.apply_all(functions, stack);
        }
        self.emit(stack, pipeline);
    }

    /// `LootPoolEntry.createItemStack(output, context)` with `output` a plain collector — the shape
    /// `SetContainerContents.run` uses (`LootTable.createStackSplitter(level, contents::add)`): leaf
    /// functions run, then the splitter, and no pool pipeline is applied.
    fn create_into(&mut self, leaf: &Leaf<'_>, out: &mut Vec<ItemStack>) {
        let keep = self.keep_empty;
        let mut collect = |this: &mut Self, mut stack: ItemStack| {
            stack = this.apply_all(leaf.functions, stack);
            for functions in &leaf.ancestors {
                stack = this.apply_all(functions, stack);
            }
            split_stack(stack, out, keep);
        };
        match leaf.kind {
            LeafKind::Item(Some(item)) => {
                collect(self, fresh_stack(item));
            }
            LeafKind::Item(None) | LeafKind::Empty => {}
            LeafKind::Dynamic(name) => {
                if let Some(f) = self.ctx.dynamic_drop {
                    let mut produced = Vec::new();
                    f(name, &mut produced);
                    for stack in produced {
                        collect(self, stack);
                    }
                }
            }
            LeafKind::Tag(tag) => {
                for item in tag_items(tag) {
                    collect(self, fresh_stack(item));
                }
            }
            LeafKind::ExpandedItem(item) => collect(self, fresh_stack(item)),
            LeafKind::TableRef(nested) => {
                // `NestedLootTable.createItemStack` → `getRandomItems(ctx, output)`: the nested
                // table's stacks go to the same collector, under this leaf's functions.
                let mut pipeline: Vec<&[LootFunction]> = vec![leaf.functions];
                pipeline.extend_from_slice(&leaf.ancestors);
                let saved = std::mem::take(&mut self.out);
                match nested {
                    NestedTable::Ref(name) => {
                        if let Some(t) = self.tables.and_then(|t| t.get(name)) {
                            self.eval_table(t, &pipeline);
                        }
                    }
                    NestedTable::Inline(t) => self.eval_table(t, &pipeline),
                    NestedTable::List(list) => {
                        for nested in list {
                            match nested {
                                NestedTable::Ref(name) => {
                                    if let Some(t) = self.tables.and_then(|t| t.get(name)) {
                                        self.eval_table(t, &pipeline);
                                    }
                                }
                                NestedTable::Inline(t) => self.eval_table(t, &pipeline),
                                NestedTable::List(_) => {}
                            }
                        }
                    }
                }
                out.extend(std::mem::replace(&mut self.out, saved));
            }
        }
    }

    /// `LootItemFunction.decorate` chain: run each list in order.
    fn emit(&mut self, mut stack: ItemStack, pipeline: &[&[LootFunction]]) {
        for fns in pipeline {
            stack = self.apply_all(fns, stack);
        }
        split_stack(stack, &mut self.out, self.keep_empty);
    }

    fn apply_all(&mut self, fns: &[LootFunction], mut stack: ItemStack) -> ItemStack {
        for f in fns {
            stack = self.apply_function(f, stack);
        }
        stack
    }

    // -- functions ------------------------------------------------------------

    /// `LootItemConditionalFunction.apply`: conditions gate `run`.
    fn apply_function(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        let (conditions, run): (&[LootCondition], fn(&mut Self, &LootFunction, ItemStack) -> ItemStack) = match f {
            LootFunction::SetCount { conditions, .. } => (conditions, Self::run_set_count),
            LootFunction::ApplyBonus { conditions, .. } => (conditions, Self::run_apply_bonus),
            LootFunction::ExplosionDecay { conditions } => (conditions, Self::run_explosion_decay),
            LootFunction::LimitCount { conditions, .. } => (conditions, Self::run_limit_count),
            LootFunction::CopyComponents { conditions, .. } => (conditions, Self::run_copy_components),
            LootFunction::CopyState { conditions, .. } => (conditions, Self::run_copy_state),
            LootFunction::SetComponents { conditions, .. } => (conditions, Self::run_set_components),
            LootFunction::EnchantedCountIncrease { conditions, .. } => {
                (conditions, Self::run_enchanted_count_increase)
            }
            LootFunction::FurnaceSmelt { conditions, .. } => (conditions, Self::run_furnace_smelt),
            LootFunction::SetPotion { conditions, .. } => (conditions, Self::run_set_potion),
            LootFunction::SetDamage { conditions, .. } => (conditions, Self::run_set_damage),
            LootFunction::SetStewEffect { conditions, .. } => (conditions, Self::run_set_stew_effect),
            LootFunction::EnchantWithLevels { conditions, .. } => {
                (conditions, Self::run_enchant_with_levels)
            }
            LootFunction::SetOminousBottleAmplifier { conditions, .. } => {
                (conditions, Self::run_set_ominous_bottle_amplifier)
            }
            LootFunction::EnchantRandomly { conditions, .. } => {
                (conditions, Self::run_enchant_randomly)
            }
            LootFunction::SetName { conditions, .. } => (conditions, Self::run_set_name),
            LootFunction::ExplorationMapFn { conditions, .. } => {
                (conditions, Self::run_exploration_map)
            }
            LootFunction::SetInstrument { conditions, .. } => (conditions, Self::run_set_instrument),
            LootFunction::SetEnchantments { conditions, .. } => {
                (conditions, Self::run_set_enchantments)
            }
            LootFunction::SetItem { conditions, .. }
            | LootFunction::SetCustomData { conditions, .. }
            | LootFunction::SetCustomModelData { conditions, .. }
            | LootFunction::ToggleTooltips { conditions, .. }
            | LootFunction::Discard { conditions }
            | LootFunction::SetBookCover { conditions, .. }
            | LootFunction::SetWrittenBookPages { conditions, .. }
            | LootFunction::SetWritableBookPages { conditions, .. }
            | LootFunction::SetLore { conditions, .. }
            | LootFunction::SetAttributes { conditions, .. }
            | LootFunction::SetFireworks { conditions, .. }
            | LootFunction::SetFireworkExplosion { conditions, .. }
            | LootFunction::SetBannerPattern { conditions, .. }
            | LootFunction::SetRandomDyes { conditions, .. }
            | LootFunction::SetRandomPotion { conditions, .. }
            | LootFunction::Sequence { conditions, .. }
            | LootFunction::Filtered { conditions, .. }
            | LootFunction::Reference { conditions, .. }
            | LootFunction::CopyName { conditions, .. }
            | LootFunction::FillPlayerHead { conditions, .. }
            | LootFunction::SetContainerLootTable { conditions, .. }
            | LootFunction::CopyCustomData { conditions, .. }
            | LootFunction::SetContents { conditions, .. }
            | LootFunction::ModifyContents { conditions, .. } => (conditions, Self::run_item_function),
        };
        if !self.test_all(conditions) {
            return stack;
        }
        run(self, f, stack)
    }

    /// `SetItemCountFunction.run`.
    fn run_set_count(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetCount { count, add, .. } = f else { return stack };
        let base = if *add { vanilla_get_count(&stack) } else { 0 };
        stack.count = base + self.get_int(count);
        stack
    }

    /// `SetItemDamageFunction.run`: only an `isDamageableItem` stack is touched
    /// (`max_damage` present and no `unbreakable`).
    fn run_set_damage(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetDamage { damage, add, .. } = f else { return stack };
        let Some(max_damage) = stack_max_damage(&stack) else { return stack };
        if max_damage <= 0 || effective_component(&stack, "unbreakable").is_some() {
            return stack;
        }
        let current = stack_damage_value(&stack);
        let base = if *add { 1.0 - current as f32 / max_damage as f32 } else { 0.0 };
        let pct = 1.0 - (self.get_float(damage) + base).clamp(0.0, 1.0);
        let value = Self::mth_floor(pct * max_damage as f32);
        set_component(&mut stack, "damage", DataComponent::Int(value.max(0)));
        stack
    }

    /// `minecraft:enchant_with_levels` placeholder: the level draw is
    /// validated at parse time but the enchant application is not modelled
    /// (see `LootFunction::EnchantWithLevels`).
    /// `ApplyBonusCount.run` + the three `Formula`s.
    fn run_apply_bonus(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::ApplyBonus { enchantment, formula, .. } = f else { return stack };
        // vanilla only applies when the TOOL param exists; EMPTY tool → level 0
        // → all formulas are no-ops anyway.
        let level = self
            .ctx
            .tool
            .map(|t| enchantment_level(t, enchantment))
            .unwrap_or(0);
        stack.count = match formula {
            // OreDrops.calculateNewCount
            BonusFormula::OreDrops => {
                if level > 0 {
                    let bonus = (self.rng.next_i32(level + 2) - 1).max(0);
                    stack.count * (bonus + 1)
                } else {
                    stack.count
                }
            }
            // UniformBonusCount.calculateNewCount
            BonusFormula::UniformBonusCount { bonus_multiplier } => {
                stack.count + self.rng.next_i32(bonus_multiplier * level + 1)
            }
            // BinomialWithBonusCount.calculateNewCount
            BonusFormula::BinomialWithBonusCount { extra_rounds, probability } => {
                let mut count = stack.count;
                for _ in 0..(level + extra_rounds).max(0) {
                    if self.rng.next_f32() < *probability {
                        count += 1;
                    }
                }
                count
            }
        };
        stack
    }

    /// `ApplyExplosionDecay.run`: per-item `nextFloat() <= 1/radius` survival.
    fn run_explosion_decay(&mut self, _f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        if let Some(radius) = self.ctx.explosion_radius {
            let probability = 1.0 / radius;
            let mut result = 0;
            for _ in 0..stack.count.max(0) {
                if self.rng.next_f32() <= probability {
                    result += 1;
                }
            }
            stack.count = result;
        }
        stack
    }

    /// `LimitCount.run` — `IntLimit.clamp` over `Mth.clamp`.
    fn run_limit_count(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::LimitCount { min, max, .. } = f else { return stack };
        stack.count = match (min, max) {
            (Some(mn), Some(mx)) => {
                let lo = self.get_int(mn);
                let hi = self.get_int(mx);
                // Mth.clamp is min(max(v, lo), hi), so lo > hi yields hi rather than panicking.
                stack.count.max(lo).min(hi)
            }
            (Some(mn), None) => stack.count.max(self.get_int(mn)),
            (None, Some(mx)) => stack.count.min(self.get_int(mx)),
            (None, None) => stack.count,
        };
        stack
    }

    /// `CopyComponentsFunction.run` — `block_entity` source only; `include`
    /// list required (copy-all needs source enumeration the getter API
    /// doesn't provide; no vanilla block table uses it).
    fn run_copy_components(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        let LootFunction::CopyComponents { include, exclude, .. } = f else { return stack };
        let mut stack = stack;
        let (Some(get), Some(list)) = (self.ctx.block_entity_components, include) else {
            return stack;
        };
        for name in list {
            if exclude.iter().any(|e| e == name) {
                continue;
            }
            if let Some(v) = get(name) {
                set_component(&mut stack, name, v);
            }
        }
        stack
    }

    /// `CopyBlockState.run` — merges listed properties into the
    /// `minecraft:block_state` component (`BlockItemStateProperties`,
    /// wire: map<string,string>).
    fn run_copy_state(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::CopyState { block, properties, .. } = f else { return stack };
        let Some(state) = self.ctx.block_state else {
            return stack;
        };
        if state.block().name() != *block {
            return stack;
        }
        let mut entries = block_state_base(&stack);
        for prop in properties {
            if let Some(val) = state.property(prop) {
                match entries.iter_mut().find(|(k, _)| k == prop) {
                    Some(e) => e.1 = val.to_string(),
                    None => entries.push((prop.to_string(), val.to_string())),
                }
            }
        }
        // `ItemStack.set`: a `block_state` equal to the item's
        // default clears the patch entry ( gives the copper statue
        // `{copper_golem_pose: standing}`, so its drop carries no patch entry).
        set_component(&mut stack, "minecraft:block_state", block_state_component(&entries));
        stack
    }

    /// `SetComponentsFunction.run` — `applyComponentsAndValidate`. Components the port models from JSON are
    /// stored typed. Any other component is decoded with the server's persistent codec
    /// ([`set_component_decoder`]) into its typed form, and only a value that codec cannot decode is kept raw, as
    /// an opaque component of the patch (`DataComponentPatch::opaque`: saved unchanged, never sent). A value
    /// the JSON arms reject is skipped (vanilla refuses the whole table at load).
    fn run_set_components(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetComponents { components, .. } = f else { return stack };
        for (name, value) in components {
            match json_to_component(name, value) {
                Some(SetComponent::Typed(c)) => set_component(&mut stack, name, c),
                Some(SetComponent::Raw(nbt)) => {
                    let short = name.strip_prefix("minecraft:").unwrap_or(name);
                    let decoded = COMPONENT_DECODER.get().and_then(|decode| decode(short, &nbt));
                    match decoded {
                        Some(c) if mc_protocol::item::component_id(short).is_some() => set_component(&mut stack, name, c),
                        _ if name.contains(':') => stack.patch.push_opaque(name.clone(), nbt),
                        _ => stack.patch.push_opaque(format!("minecraft:{name}"), nbt),
                    }
                }
                None => {}
            }
        }
        stack
    }

    /// `EnchantedCountIncreaseFunction.run` — `stack.count +=
    /// round(attacker_enchantment_level * count.getFloat)`, clamped to
    /// `limit` when `limit > 0`. Reads `ATTACKING_ENTITY` (the killer);
    /// non-living/absent attackers contribute level 0 → no-op
    fn run_enchanted_count_increase(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::EnchantedCountIncrease { enchantment, count, limit, .. } = f else {
            return stack;
        };
        let level = self
            .ctx
            .attacker
            .filter(|e| e.is_living)
            .and_then(|e| e.enchantment_level)
            .map(|get| get(enchantment))
            .unwrap_or(0);
        if level == 0 {
            return stack;
        }
        let addition = level as f32 * self.get_float(count);
        // `Math.round(float)`: floor(x + 0.5), so -2.5 rounds to -2.
        stack.count = vanilla_get_count(&stack) + (f64::from(addition) + 0.5).floor() as i32;
        if *limit > 0 {
            stack.count = stack.count.min(*limit);
        }
        stack
    }

    /// `SmeltItemFunction.run` — swap the stack for its smelting result.
    /// `RecipeManager.getRecipeFor(SMELTING, …)` resolves to our static map
    /// extracted from the vanilla recipe corpus (assets/smelting.json); no
    /// recipe → stack returned unchanged (vanilla logs a warning).
    /// `use_input_count` (26.1 default true) multiplies the result count by
    /// the input count, clamped to the result's max stack size.
    fn run_furnace_smelt(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        let LootFunction::FurnaceSmelt { use_input_count, .. } = f else { return stack };
        if stack.is_empty() {
            return stack;
        }
        let Some(mut out) = (if let Some(lookup) = SMELTING_LOOKUP.get() {
            lookup(&stack)
        } else {
            smelt_result(stack.item).map(|(item, count)| {
                let mut s = fresh_stack(item);
                s.count = count;
                s
            })
        }) else {
            return stack;
        };
        let result_count = out.count.max(1);
        let new_count = (if *use_input_count { stack.count } else { 1 }) * result_count;
        out.count = new_count.min(out.item.max_stack_size() as i32);
        out
    }

    /// `SetStewEffectFunction.run`: a suspicious
    /// stew takes one random entry (`Util.getRandom` = `nextInt(size)`), its duration
    /// from the entry's provider, times 20 unless the effect is instantaneous. Any
    /// other item PASSes through.
    fn run_set_stew_effect(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetStewEffect { effects, .. } = f else { return stack };
        if stack.item.name() != "minecraft:suspicious_stew" || effects.is_empty() {
            return stack;
        }
        let pick = &effects[self.rng.next_i32(effects.len() as i32).max(0) as usize];
        let mut duration = self.get_int(&pick.duration);
        // `MobEffect.isInstantaneous()`: `instant_health`, `instant_damage` and
        // `SaturationMobEffect`.
        if !matches!(pick.effect.as_str(), "minecraft:instant_health" | "minecraft:instant_damage" | "minecraft:saturation") {
            duration *= 20;
        }
        crate::trade::set_stew_effect(&mut stack, &pick.effect, duration);
        stack
    }

    /// `SetPotionFunction.run` — `potion_contents.withPotion(id)`: sets the
    /// `potion` field (potion registry id), preserving custom color/effects/
    /// name. Unknown potion id → no-op.
    fn run_set_potion(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetPotion { potion, .. } = f else { return stack };
        let Some(potion_id) = registry::protocol_id("minecraft:potion", potion) else {
            return stack;
        };
        let mut contents = match stack.patch.get(mc_data::components::POTION_CONTENTS) {
            Some(DataComponent::PotionContents(p)) => p.clone(),
            _ => PotionContents {
                potion: None,
                custom_color: None,
                custom_effects: Vec::new(),
                custom_name: None,
            },
        };
        contents.potion = Some(potion_id);
        set_component(&mut stack, "minecraft:potion_contents", DataComponent::PotionContents(contents));
        stack
    }

    /// `SetOminousBottleAmplifierFunction.run` — `ominous_bottle_amplifier =
    /// Mth.clamp(amplifier.getInt, 0, 4)` (OminousBottleAmplifier is a VarInt).
    fn run_set_ominous_bottle_amplifier(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetOminousBottleAmplifier { amplifier, .. } = f else { return stack };
        let v = self.get_int(amplifier).clamp(0, 4);
        set_component(&mut stack, "minecraft:ominous_bottle_amplifier", DataComponent::Int(v));
        stack
    }

    /// `EnchantRandomlyFunction.run` + `enchantItem`
    /// one implementation shared
    /// with the trade corpus ([`crate::trade::enchant_randomly`]): the
    /// `options` stream (or the whole registry) filtered by
    /// `Enchantment.canEnchant`, `Util.getRandomSafe`, then
    /// `Mth.nextInt(1, maxLevel)`. No compatible candidate leaves the stack
    /// untouched (vanilla logs and returns `itemStack`).
    fn run_enchant_randomly(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        let LootFunction::EnchantRandomly {
            options,
            only_compatible,
            include_additional_cost_component,
            ..
        } = f
        else {
            return stack;
        };
        let names = options
            .as_ref()
            .map(|set| Self::holder_set_names(set, "minecraft:enchantment"));
        // `includeAdditionalCostComponent && context.hasParameter(
        // ADDITIONAL_COST_COMPONENT_ALLOWED)`.
        let include_cost = *include_additional_cost_component && self.ctx.additional_cost_component_allowed;
        match crate::trade::enchant_randomly(
            self.enchantments,
            stack.clone(),
            names.as_deref(),
            *only_compatible,
            include_cost,
            &mut *self.rng,
        ) {
            Some(out) => out,
            None => stack,
        }
    }

    /// `SetNameFunction.run`: `name.ifPresent(
    /// name -> itemStack.set(target.component(), name))`. The `entity`
    /// name-resolution target needs a command source; without one vanilla's
    /// resolver is the identity (`createResolver` `).
    fn run_set_name(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetName {
            name: Some(name),
            item_name_target,
            ..
        } = f
        else {
            return stack;
        };
        if *item_name_target {
            stack.patch.item_name(name.clone());
        } else {
            stack.patch.custom_name(name.clone());
        }
        stack
    }

    /// `ExplorationMapFunction.run`:
    /// only a `minecraft:map` is replaced; with no `ORIGIN` (or no structure
    /// found) vanilla returns the stack unchanged.
    fn run_exploration_map(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        let LootFunction::ExplorationMapFn { spec, .. } = f else {
            return stack;
        };
        // 26.3 checks only `isEmpty()`; the 26.2
        // `is(Items.MAP)` guard is gone, so the item keeps its id and only gains `MAP_ID`.
        if stack.item.name() == "minecraft:air" {
            return stack;
        }
        match self.ctx.exploration_map.map(|make| make(spec, stack.item)).flatten() {
            Some(map) => map,
            None => stack,
        }
    }

    /// `SetInstrumentFunction.run`:
    /// `options.getRandomElement(random)` then
    /// `itemStack.set(DataComponents.INSTRUMENT, …)`.
    fn run_set_instrument(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetInstrument { options, .. } = f else {
            return stack;
        };
        let names = Self::holder_set_names(options, "minecraft:instrument");
        if names.is_empty() {
            return stack;
        }
        let pick = self.rng.next_i32(names.len() as i32).max(0) as usize;
        let Some(name) = names.get(pick.min(names.len() - 1)) else {
            return stack;
        };
        let Some(id) = synced::entry_id("minecraft:instrument", name) else {
            return stack;
        };
        // `Instrument.STREAM_CODEC` is a holder over the synced
        // `minecraft:instrument` registry; the patch stores the plain id.
        set_component(&mut stack, "instrument", DataComponent::Instrument(id as i32));
        stack
    }

    /// `SetEnchantmentsFunction.run`:
    /// a book becomes an `enchanted_book` (`transmuteCopy`, components kept); each entry is
    /// clamped to `0..=255` and written with `EnchantmentHelper.updateEnchantments`
    /// (replace, or add to the current level when `add`).
    fn run_set_enchantments(&mut self, f: &LootFunction, mut stack: ItemStack) -> ItemStack {
        let LootFunction::SetEnchantments { enchantments, add, .. } = f else {
            return stack;
        };
        if stack.item.name() == "minecraft:book" {
            let Some(book) = Item::from_name("minecraft:enchanted_book") else {
                return stack;
            };
            stack.item = book;
        }
        let component = if stack.item.name() == "minecraft:enchanted_book" {
            "stored_enchantments"
        } else {
            "enchantments"
        };
        // `EnchantmentHelper.updateEnchantments` reads the full
        // component map and returns without running the consumer only when the component is
        // absent. Every item's prototype carries an empty `enchantments`
        // (`DataComponents.COMMON_ITEM_COMPONENTS`; all 1658 rows of `crates/data/assets/items.json`)
        // and the enchanted book an empty `stored_enchantments`, so the only
        // absent case is a patch that removed the component.
        let mut list = match stack.patch.get_named(component) {
            Some(DataComponent::Enchantments(list)) => list.clone(),
            _ if mc_protocol::item::component_id(component).is_some_and(|id| stack.patch.removed().contains(&id)) => {
                return stack;
            }
            _ => Vec::new(),
        };
        for (name, provider) in enchantments {
            let Some(id) = enchantment_id(name) else { continue };
            let level = self.get_int(provider);
            let new_level = if *add {
                let current = list
                    .iter()
                    .find(|(h, _)| *h == id as i32)
                    .map(|(_, l)| *l)
                    .unwrap_or(0);
                (current + level).clamp(0, 255)
            } else {
                level.clamp(0, 255)
            };
            list.retain(|(h, _)| *h != id as i32);
            // `ItemEnchantments.Mutable.set` removes an entry
            // whose level is `<= 0`, so a clamped-to-zero level erases the enchantment.
            if new_level > 0 {
                list.push((id as i32, new_level));
            }
        }
        set_component(&mut stack, component, DataComponent::Enchantments(list));
        stack
    }

    /// `EnchantWithLevelsFunction.run`
    /// `EnchantmentHelper.enchantItem(random, stack, levels.getInt, options)`, then
    /// when the function asks for it and the context allows it — the
    /// `additional_trade_cost` write.
    fn run_enchant_with_levels(&mut self, f: &LootFunction, stack: ItemStack) -> ItemStack {
        let LootFunction::EnchantWithLevels {
            levels,
            options,
            include_additional_cost_component,
            ..
        } = f
        else {
            return stack;
        };
        let cost = self.get_int(levels);
        let mut result = self.enchant_item(stack, cost, options.as_ref());
        // `includeAdditionalCostComponent && hasParameter(ADDITIONAL_COST_COMPONENT_ALLOWED)
        // &&!result.isEmpty() && enchantmentCost > 0`
        // the component carries the
        // pre-jitter cost, not the jittered one `EnchantmentHelper.selectEnchantment` rolls.
        if *include_additional_cost_component
            && self.ctx.additional_cost_component_allowed
            && !result.is_empty()
            && cost > 0
        {
            set_component(&mut result, "additional_trade_cost", DataComponent::Int(cost));
        }
        result
    }

    /// `EnchantmentHelper.enchantItem`
    /// over this context's registry — one implementation shared with the trade
    /// corpus ([`crate::trade::enchant_item`]).
    fn enchant_item(&mut self, stack: ItemStack, cost: i32, options: Option<&ItemSet>) -> ItemStack {
        let names = options.as_ref().map(|set| Self::holder_set_names(set, "minecraft:enchantment"));
        crate::trade::enchant_item(self.enchantments, stack, cost, names.as_deref(), &mut *self.rng)
    }

/// Element names of a `HolderSet` in its stream order (`HolderSet.stream`):
/// a tag streams in its bound (tag-file) order — `tags::get`, the network
/// order the extractor recorded, not the sorted membership table — and a
/// direct list keeps its own order.
fn holder_set_names(set: &ItemSet, registry: &str) -> Vec<String> {
    match set {
        ItemSet::Names(list) => list.clone(),
        ItemSet::Tag(tag) => {
            let short = tag.strip_prefix("minecraft:").unwrap_or(tag);
            let Some(ids) = tags::get(registry, short) else {
                return Vec::new();
            };
            ids.iter()
                .filter_map(|id| Self::synced_entry_name(registry, *id))
                .map(str::to_owned)
                .collect()
        }
    }
}

/// Reverse lookup in a synced registry (`synced::entry_id`'s inverse).
fn synced_entry_name(registry: &str, id: i32) -> Option<&'static str> {
    if id < 0 {
        return None;
    }
    synced::ALL
        .iter()
        .find(|r| r.name == registry)?
        .entries
        .get(id as usize)
        .copied()
}

// -- entity predicates ------------------------------------------------------

    /// `LootContext.EntityTarget` → the entity param it reads.
    fn entity_target(&self, target: EntityTarget) -> Option<&'c EntityInfo<'c>> {
        match target {
            EntityTarget::This => self.ctx.this_entity,
            EntityTarget::Attacker => self.ctx.attacker,
            // DIRECT_ATTACKING_ENTITY is `damageSource.getDirectEntity()` in
            // vanilla wiring; the dedicated field wins when set.
            EntityTarget::DirectAttacker => self
                .ctx
                .direct_attacker
                .or_else(|| self.ctx.damage_source.and_then(|d| d.direct_entity)),
            EntityTarget::AttackingPlayer => self.ctx.attacking_player,
            EntityTarget::TargetEntity => self.ctx.target_entity,
            EntityTarget::InteractingEntity => self.ctx.interacting_entity,
        }
    }

    /// `EntityPredicate.matches(ServerLevel, Vec3, Entity)` over our data
    /// struct. Mirrors the vanilla check order; unsupported keys were already
    /// rejected at parse time.
    fn entity_predicate(&mut self, e: &EntityInfo<'_>, p: &EntityPredicate) -> bool {
        if let Some(set) = &p.entity_type {
            let Some(name) = e.type_name else { return false };
            let Some(id) = registry::protocol_id("minecraft:entity_type", name) else {
                return false;
            };
            if !holder_set_matches(set, "minecraft:entity_type", name, id as u16) {
                return false;
            }
        }
        // `EntityPredicate.matches` distance: between the supplied reference
        // position (the player for advancement predicates, the loot origin
        // otherwise) and the entity's own position.
        if let Some(d) = &p.distance {
            let (Some(origin), Some(pos)) = (self.ctx.origin, e.pos) else { return false };
            if !d.matches(origin[0], origin[1], origin[2], pos[0], pos[1], pos[2]) {
                return false;
            }
        }
        for (field, want) in &p.flags {
            // EntityFlagsPredicate.matches — baby/fall_flying early-return true
            // for non-living entities (vanilla `!(entity instanceof LivingEntity)`
            // guard), the rest compare the flag outright.
            let actual = match field {
                FlagField::OnGround => Some(e.flags.is_on_ground),
                FlagField::OnFire => Some(e.flags.is_on_fire),
                FlagField::Sneaking => Some(e.flags.is_sneaking),
                FlagField::Sprinting => Some(e.flags.is_sprinting),
                FlagField::Swimming => Some(e.flags.is_swimming),
                FlagField::Flying => Some(e.flags.is_flying),
                FlagField::InWater => Some(e.flags.is_in_water),
                FlagField::Baby if !e.is_living => None,
                FlagField::Baby => Some(e.flags.is_baby),
                FlagField::FallFlying if !e.is_living => None,
                FlagField::FallFlying => Some(e.flags.is_fall_flying),
            };
            if let Some(actual) = actual {
                if actual != *want {
                    return false;
                }
            }
        }
        if !p.equipment.is_empty() {
            // EntityEquipmentPredicate.matches: non-living → false.
            if !e.is_living {
                return false;
            }
            for (slot, pred) in &p.equipment {
                let stack = e.equipment.slot(*slot).unwrap_or(&EMPTY_STACK_REF);
                if !self.item_predicate(pred, stack) {
                    return false;
                }
            }
        }
        for ts in &p.type_specific {
            match ts {
                // CubeMobPredicate.matches: non-cube-mob → false
                TypeSpecificPredicate::CubeMob { size } => {
                    match e.slime_size {
                        Some(s) if size.matches(s) => {}
                        _ => return false,
                    }
                }
                // RaiderPredicate.matches: non-raider → false.
                TypeSpecificPredicate::Raider { has_raid, is_captain } => {
                    match e.raider {
                        Some(r) if r.has_raid == *has_raid && r.is_captain == *is_captain => {}
                        _ => return false,
                    }
                }
                // SheepPredicate.matches: non-sheep → false.
                TypeSpecificPredicate::Sheep { sheared } => {
                    match (e.sheared, sheared) {
                        (Some(actual), Some(want)) if actual != *want => return false,
                        (Some(_), _) => {}
                        (None, _) => return false,
                    }
                }
                // `FishingHookPredicate.matches`:
                // a non-hook fails whenever the predicate is present; an empty
                // `in_open_water` matches any hook.
                TypeSpecificPredicate::FishingHook { in_open_water } => match (e.fishing_open_water, in_open_water) {
                    (Some(actual), Some(want)) if actual != *want => return false,
                    (Some(_), _) => {}
                    (None, _) => return false,
                },
                // `LightningBoltPredicate.matches`
                // non-bolt → false;
                // `entity_struck` requires a struck entity to match.
                TypeSpecificPredicate::LightningBolt { blocks_set_on_fire, entity_struck } => {
                    match e.lightning_fire {
                        Some(n) if blocks_set_on_fire.matches(n) => {}
                        _ => return false,
                    }
                    if let Some(want) = entity_struck {
                        if !e.struck_entities.iter().any(|s| self.entity_predicate(s, want)) {
                            return false;
                        }
                    }
                }
                // `PlayerPredicate.matches`:
                // non-players fail whenever the predicate is present.
                TypeSpecificPredicate::Player { looking_at } => {
                    if e.type_name != Some("minecraft:player") {
                        return false;
                    }
                    if let Some(want) = looking_at {
                        // The view ray;
                        // `None` = the ray cast is not modelled for this
                        // subject (fail closed), `Some(None)` = it hit
                        // nothing.
                        let Some(looking) = e.looking_at else { return false };
                        let Some(target) = looking() else { return false };
                        if !self.entity_predicate(&target, want) {
                            return false;
                        }
                    }
                }
            }
        }
        if let Some(v) = &p.vehicle {
            let Some(vehicle) = e.vehicle else { return false };
            if !self.entity_predicate(vehicle, v) {
                return false;
            }
        }
        // passenger: `entity.getPassengers().stream().noneMatch(matches)` —
        // with an empty list noneMatch is true and the predicate fails.
        if let Some(pass) = &p.passenger {
            if !e.passengers.iter().any(|p2| self.entity_predicate(p2, pass)) {
                return false;
            }
        }
        if let Some(t) = &p.targeted_entity {
            let Some(target) = e.targeted_entity else { return false };
            if !self.entity_predicate(target, t) {
                return false;
            }
        }
        for (name, want) in &p.components {
            // DataComponentExactPredicate: exact serialized-value equality.
            let actual = e.components.and_then(|get| get(name));
            if actual.as_ref() != Some(want) {
                return false;
            }
        }
        if !mob_effects_match(&p.effects, &|name| e.effects.and_then(|get| get(name))) {
            return false;
        }
        // LocationPredicate wrapper: `location` at the entity's position;
        // `stepping_on` at `getOnPos` (feet y −1.0E-5), gated on `onGround`;
        // `movement_affected_by` at
        // `getBlockPosBelowThatAffectsMyMovement` (y −0.500001).
        // Simplification vs vanilla: `getOnPos`'s `mainSupportingBlockPos`
        // fence/wall special case is not modelled, and `position` uses the
        // entity's `position()` (no passenger/vehicle base offset). No vanilla
        // entity table uses any of these keys, so this is datapack-only.
        for (loc, y_off, need_ground) in [
            (p.located.as_ref(), 0.0, false),
            (p.stepping_on.as_ref(), -1.0E-5, true),
            (p.movement_affected_by.as_ref(), -0.500001, false),
        ] {
            if let Some(l) = loc {
                if need_ground && !e.flags.is_on_ground {
                    return false;
                }
                if !self.location_pred(e, l, y_off) {
                    return false;
                }
            }
        }
        true
    }

    /// `LocationPredicate.matches(level, x, y, z)`
    /// at the predicate entity's position + `y_off`.
    fn location_pred(&mut self, e: &EntityInfo<'_>, l: &LocationPredicate, y_off: f64) -> bool {
        let Some(pos) = e.pos else {
            return l.position.is_none() && l.block.is_none() && l.biomes.is_none() && l.structures.is_none()
                && l.smokey.is_none();
        };
        let ctx = self.ctx;
        self.location_point(l, pos[0], pos[1] + y_off, pos[2], e.dimension, |x, y, z| {
            ctx.block_at_pos.and_then(|get| get(x, y, z))
        })
    }

    /// `LocationPredicate.matches` at one world point. `block_get` reads the
    /// block state at an absolute position (the entity path passes
    /// `block_at_pos`; `location_check` adapts ORIGIN-relative `block_at`).
    fn location_point(
        &self,
        l: &LocationPredicate,
        x: f64,
        y: f64,
        z: f64,
        dimension: Option<&str>,
        block_get: impl Fn(i32, i32, i32) -> Option<BlockState>,
    ) -> bool {
        if let Some(pb) = &l.position {
            if !pb.x.matches(x) || !pb.y.matches(y) || !pb.z.matches(z) {
                return false;
            }
        }
        if let Some(dim) = &l.dimension {
            if dimension != Some(dim.as_str()) {
                return false;
            }
        }
        let [bx, by, bz] = [x.floor() as i32, y.floor() as i32, z.floor() as i32];
        // `loaded = level.isLoaded(pos)` gates the biome/structure/smokey half
        // a missing lookup here is the same
        // "not loaded" answer.
        if let Some(set) = &l.biomes {
            let Some(id) = self.ctx.biome_at.and_then(|get| get(bx, by, bz)) else {
                return false;
            };
            let Some(name) = Self::synced_entry_name("minecraft:worldgen/biome", i32::from(id)) else {
                return false;
            };
            if !holder_set_matches(set, "minecraft:worldgen/biome", name, id) {
                return false;
            }
        }
        if let Some(set) = &l.structures {
            let Some(at) = self.ctx.structures_at else { return false };
            let in_set = |name: &str| {
                let id = registry::protocol_id("minecraft:worldgen/structure", name)
                    .unwrap_or(i32::from(u16::MAX)) as u16;
                holder_set_matches(set, "minecraft:worldgen/structure", name, id)
            };
            if !at(bx, by, bz, &in_set) {
                return false;
            }
        }
        if let Some(want) = l.smokey {
            if is_smokey_at(bx, by, bz, &block_get) != want {
                return false;
            }
        }
        if let Some(b) = &l.block {
            let Some(state) = block_get(bx, by, bz) else { return false };
            let blocks_ok = match &b.blocks {
                None => true,
                Some(set) => holder_set_matches(
                    set,
                    "minecraft:block",
                    state.block().name(),
                    state.block().0,
                ),
            };
            if !blocks_ok || !state_properties_match(state, &b.state) {
                return false;
            }
        }
        true
    }

    /// `DamageSourcePredicate.matches(level, pos, source)`.
    fn damage_source_pred(&mut self, ds: &DamageSourceInfo<'_>, p: &DamageSourcePredicate) -> bool {
        for tag in &p.tags {
            // TagPredicate.matches(holder): `holder.is(tag) == expected`.
            let member = ds
                .damage_type
                .and_then(|t| synced::entry_id("minecraft:damage_type", t))
                .is_some_and(|id| tags::contains("minecraft:damage_type", &tag.tag, id));
            if member != tag.expected {
                return false;
            }
        }
        if let Some(pred) = &p.direct_entity {
            let Some(e) = ds.direct_entity else { return false };
            if !self.entity_predicate(e, pred) {
                return false;
            }
        }
        if let Some(pred) = &p.source_entity {
            let Some(e) = ds.source_entity else { return false };
            if !self.entity_predicate(e, pred) {
                return false;
            }
        }
        p.is_direct.is_none_or(|d| d == ds.is_direct)
    }

    // -- conditions -----------------------------------------------------------

    /// `LootItemCondition.test`.
    fn test(&mut self, c: &LootCondition) -> bool {
        match c {
            // ExplosionCondition.test
            LootCondition::SurvivesExplosion => match self.ctx.explosion_radius {
                Some(r) => self.rng.next_f32() <= 1.0 / r,
                None => true,
            },
            // MatchTool.test
            LootCondition::MatchTool(pred) => {
                let Some(tool) = self.ctx.tool else { return false };
                match pred {
                    None => true,
                    Some(p) => self.item_predicate(p, tool),
                }
            }
            // BonusLevelTableCondition.test
            LootCondition::TableBonus { enchantment, chances } => {
                let level = self
                    .ctx
                    .tool
                    .map(|t| enchantment_level(t, enchantment))
                    .unwrap_or(0);
                let chance = chances[(level.max(0) as usize).min(chances.len() - 1)];
                self.rng.next_f32() < chance
            }
            // LootItemRandomChanceCondition.test
            LootCondition::RandomChance(np) => {
                let p = self.get_float(np);
                self.rng.next_f32() < p
            }
            // LootItemRandomChanceWithEnchantedBonusCondition.test
            LootCondition::RandomChanceEnchantedBonus {
                unenchanted,
                enchanted,
                enchantment,
            } => {
                let level = self
                    .ctx
                    .attacker
                    .and_then(|e| e.enchantment_level)
                    .map(|f| f(enchantment))
                    .unwrap_or(0);
                let chance = if level > 0 {
                    enchanted.calculate(level)
                } else {
                    *unenchanted
                };
                self.rng.next_f32() < chance
            }
            // LootItemBlockStatePropertyCondition.test
            LootCondition::BlockStateProperty { block, properties } => {
                let Some(state) = self.ctx.block_state else { return false };
                state.block().name() == *block && self.state_matches(state, properties)
            }
            // `MatchBlock.test`: the predicate's holder set
            // and state properties both have to match the broken block.
            LootCondition::MatchBlock(p) => {
                let Some(state) = self.ctx.block_state else { return false };
                block_predicate_matches(p, state)
            }
            // `IntValueCheck.test` / `FloatValueCheck.test`: the value is drawn first, then the range bounds in order.
            // Every condition they embed is answered by the live context, as the pool rolls answer theirs.
            LootCondition::IntValueCheck { value, range } => {
                let mut test = positional(self.value_check_answers(value, range));
                let input = number_get_int_with(value, 0, &mut *self.rng, &mut test);
                range_matches_int(range, input, &mut *self.rng, &mut test)
            }
            LootCondition::FloatValueCheck { value, range } => {
                let mut test = positional(self.value_check_answers(value, range));
                let input = number_get_float_with(value, 0, &mut *self.rng, &mut test);
                range_matches_float(range, input, &mut *self.rng, &mut test)
            }
            LootCondition::Reference(name) => {
                let full = ns_of(name);
                let resolved = match self.ctx.predicates.map(|p| p.resolve_predicate(&full)) {
                    Some(PredicateResolve::Found(cond)) => Some(cond),
                    Some(PredicateResolve::Masked) => None,
                    Some(PredicateResolve::NotOverridden) | None => vanilla_predicate(&full),
                };
                let Some(cond) = resolved else {
                    return false;
                };
                let key = cond as *const LootCondition as usize;
                if self.visited.contains(&key) {
                    return false;
                }
                self.visited.push(key);
                let ok = self.test(cond);
                self.visited.pop();
                ok
            }
            LootCondition::WeatherCheck { raining, thundering } => {
                let rain_ok = raining.is_none_or(|want| self.ctx.raining == Some(want));
                let thunder_ok = thundering.is_none_or(|want| self.ctx.thundering == Some(want));
                rain_ok && thunder_ok
            }
            LootCondition::TimeCheck { value, period } => {
                let Some(mut t) = self.ctx.day_time else {
                    return false;
                };
                if let Some(p) = *period {
                    if p > 0 {
                        t = t.rem_euclid(p);
                    }
                }
                let mut conds: Vec<&LootCondition> = Vec::new();
                match value {
                    RangePredicate::Point(v) => collect_conditions(v, &mut conds),
                    RangePredicate::Line { min, max } => {
                        for bound in [min, max].into_iter().flatten() {
                            collect_conditions(bound, &mut conds);
                        }
                    }
                }
                let answers: Vec<bool> = conds.into_iter().map(|c| self.test(c)).collect();
                let mut test = positional(answers);
                range_matches_int(value, t as i32, &mut *self.rng, &mut test)
            }
            LootCondition::EntityScores { entity, scores } => {
                let Some(lookup) = self.ctx.entity_score else {
                    return false;
                };
                for (objective, range) in scores {
                    let Some(val) = lookup(*entity, objective) else {
                        return false;
                    };
                    let mut conds: Vec<&LootCondition> = Vec::new();
                    match range {
                        RangePredicate::Point(v) => collect_conditions(v, &mut conds),
                        RangePredicate::Line { min, max } => {
                            for bound in [min, max].into_iter().flatten() {
                                collect_conditions(bound, &mut conds);
                            }
                        }
                    }
                    let answers: Vec<bool> = conds.into_iter().map(|c| self.test(c)).collect();
                    let mut test = positional(answers);
                    if !range_matches_int(range, val, &mut *self.rng, &mut test) {
                        return false;
                    }
                }
                true
            }
            LootCondition::Never => false,
            LootCondition::Inverted(term) => !self.test(term),
            LootCondition::AnyOf(terms) => terms.iter().any(|t| self.test(t)),
            LootCondition::AllOf(terms) => terms.iter().all(|t| self.test(t)),
            // LootItemEntityPropertyCondition.test → EntityPredicate.matches:
            // null entity → false; empty predicate → true (presence check).
            LootCondition::EntityProperties { entity, predicate } => {
                let Some(e) = self.entity_target(*entity) else { return false };
                match predicate {
                    None => true,
                    Some(p) => self.entity_predicate(e, p),
                }
            }
            // LootItemKilledByPlayerCondition.test — LAST_DAMAGE_PLAYER present.
            LootCondition::KilledByPlayer => self.ctx.attacking_player.is_some(),
            // DamageSourceCondition.test — ORIGIN and DAMAGE_SOURCE required,
            // then DamageSourcePredicate.matches(level, position, source).
            LootCondition::DamageSourceProperties { predicate } => {
                let (Some(ds), Some(_)) = (self.ctx.damage_source, self.ctx.origin) else {
                    return false;
                };
                match predicate {
                    None => true,
                    Some(p) => self.damage_source_pred(ds, p),
                }
            }
            // `LocationCheck.test`: the whole
            // `LocationPredicate` at ORIGIN + offset (ORIGIN required).
            LootCondition::LocationCheck { predicate, offset } => {
                let Some(origin) = self.ctx.origin else {
                    return false;
                };
                let Some(l) = predicate else {
                    return true;
                };
                let [x, y, z] = [
                    origin[0] + f64::from(offset[0]),
                    origin[1] + f64::from(offset[1]),
                    origin[2] + f64::from(offset[2]),
                ];
                // `block_at` reads ORIGIN-relative (the loot-path convention);
                // map the absolute sample point back onto it.
                let base = [origin[0].floor() as i32, origin[1].floor() as i32, origin[2].floor() as i32];
                let ctx = self.ctx;
                let dimension = self.ctx.dimension;
                self.location_point(l, x, y, z, dimension, |ax, ay, az| {
                    ctx.block_at.and_then(|get| get(ax - base[0], ay - base[1], az - base[2]))
                })
            }
        }
    }

    /// `StatePropertiesPredicate.matches` — exact matchers; ranged matchers
    /// compare numerically (only reachable via datapack, never in vanilla
    /// block data).
    fn state_matches(&mut self, state: BlockState, props: &[PropertyMatcher]) -> bool {
        state_properties_match(state, props)
    }

    /// `ItemPredicate.test`; see `eval::predicates`.
    fn item_predicate(&mut self, p: &ItemPredicate, tool: &ItemStack) -> bool {
        predicates::item_matches(p, tool)
    }
}

fn fresh_stack(item: Item) -> ItemStack {
    ItemStack { item, count: 1, patch: DataComponentPatch::default() }
}

/// `LootTable.createStackSplitter`: an empty stack is
/// dropped, a stack below its `maxStackSize` is pushed whole, and a larger one
/// is cut into `maxStackSize` piles.
fn split_stack(mut stack: ItemStack, out: &mut Vec<ItemStack>, keep_empty: bool) {
    if keep_empty {
        if stack.item.name() == "minecraft:air" {
            return;
        }
    } else if stack.is_empty() {
        return;
    }
    let max = stack.item.max_stack_size() as i32;
    if stack.count < max {
        out.push(stack);
        return;
    }
    let mut count = stack.count;
    while count > 0 {
        let take = count.min(max);
        let mut copy = stack.clone();
        copy.count = take;
        out.push(copy);
        count -= take;
    }
    stack.count = 0;
}

// ---------------------------------------------------------------------------
// `PatchedDataComponentMap.set`: a write
// whose value equals the item's prototype default clears the patch entry (any
// added value AND any REMOVED marker) instead of storing it — the component
// resolves to the default again. `ItemStack.set` and `applyComponents` (`ItemStack
// ) share this rule, so every loot function that calls them on a
// live stack (`set_instrument` on the ponder-goat-horn pick, an amplifier of 0 on
// `ominous_bottle`) must drop the patch entry, or the stack canon differs.
// ---------------------------------------------------------------------------

/// `ItemStack.set(type, value)`: store `value` as `name`'s patch entry, or clear the entry when
/// the value equals the item's own default.
pub(crate) fn set_component(stack: &mut ItemStack, name: &str, value: DataComponent) {
    if let Some(id) = mc_protocol::item::component_id(name) {
        if default_component_eq(stack.item, name, &value) {
            stack.patch.added_mut().retain(|(i, _)| *i != id);
            stack.patch.removed_mut().retain(|i| *i != id);
            return;
        }
    }
    stack.patch.set_named(name, value);
}

/// `value == prototype.get(type)`: the item's default
/// `name` component, decoded from the `items.json` SNBT, compared to `value`. A default the
/// corpus cannot decode counts as "not equal" (the write is kept, as a patch that carries a
/// value vanilla would have compared against a decodable default).
fn default_component_eq(item: Item, name: &str, value: &DataComponent) -> bool {
    let Some(snbt) = item.components_snbt() else { return false };
    let Ok(c) = mc_nbt::snbt::parse_compound(snbt) else { return false };
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    let Some(tag) = c.get(&format!("minecraft:{short}")) else { return false };
    let Some(default) = crate::model::component_value(name, tag) else { return false };
    component_eq(&default, value)
}

/// `Object.equals` on the component value: `ItemEnchantments` is a map
/// so two writes of the same levels in different orders are
/// equal; every other kind compares structurally.
fn component_eq(a: &DataComponent, b: &DataComponent) -> bool {
    match (a, b) {
        (DataComponent::Enchantments(x), DataComponent::Enchantments(y)) => {
            x.len() == y.len()
                && x.iter().all(|e| y.iter().any(|e2| e.0 == e2.0 && e.1 == e2.1))
        }
        // `BlockItemStateProperties` is a `PropertyValueMap`.
        (DataComponent::BlockItemState(x), DataComponent::BlockItemState(y)) => same_entries(x, y),
        _ => a == b,
    }
}

// ---------------------------------------------------------------------------
// `minecraft:block_state` component (BlockItemStateProperties) — wire map of
// property name → serialized value, held as `DataComponent::BlockItemState`.
// ---------------------------------------------------------------------------

/// The item's default `minecraft:block_state` (`items.json` SNBT; sets it for copper statues, beehives, …).
fn block_state_default(item: Item) -> Option<Vec<(String, String)>> {
    let snbt = item.components_snbt()?;
    let c = mc_nbt::snbt::parse_compound(snbt).ok()?;
    let mc_nbt::Tag::Compound(state) = c.get("minecraft:block_state")? else { return None };
    state
        .iter()
        .map(|(k, v)| match v {
            mc_nbt::Tag::String(s) => Some((k.to_string(), s.clone())),
            _ => None,
        })
        .collect()
}

/// `ItemStack.getOrDefault(BLOCK_STATE, …)` (`ItemStack.update`): the patch value; empty when the patch removed the
/// component; else the item's own default.
fn block_state_base(stack: &ItemStack) -> Vec<(String, String)> {
    if let Some(DataComponent::BlockItemState(entries)) = stack.patch.get(mc_data::components::BLOCK_STATE) {
        return entries.clone();
    }
    if mc_protocol::item::component_id("minecraft:block_state").is_some_and(|id| stack.patch.removed().contains(&id)) {
        return Vec::new();
    }
    block_state_default(stack.item).unwrap_or_default()
}

/// Same key/value pairs regardless of order (`BlockItemStateProperties` is a map).
fn same_entries(a: &[(String, String)], b: &[(String, String)]) -> bool {
    a.len() == b.len() && a.iter().all(|(k, v)| b.iter().any(|(k2, v2)| k == k2 && v == v2))
}

/// `ItemStack.getCount()`: 0 for an empty stack, so a `grow` after a function left a
/// negative count restarts from 0.
fn vanilla_get_count(stack: &ItemStack) -> i32 {
    if stack.count <= 0 || stack.item == Item::AIR {
        0
    } else {
        stack.count
    }
}

fn block_state_component(entries: &[(String, String)]) -> DataComponent {
    DataComponent::BlockItemState(entries.to_vec())
}

/// Active smelting recipe lookup (`RecipeManager.getRecipeFor(SMELTING, input)`),
/// installed by the server so `furnace_smelt` observes datapack overrides and masks.
pub type SmeltingLookup = fn(&ItemStack) -> Option<ItemStack>;

static SMELTING_LOOKUP: std::sync::OnceLock<SmeltingLookup> = std::sync::OnceLock::new();

/// Install the active smelting lookup used by `furnace_smelt`. Later calls are ignored.
pub fn set_smelting_lookup(lookup: SmeltingLookup) {
    let _ = SMELTING_LOOKUP.set(lookup);
}

/// The persistent component codec (`DataComponentPatch.CODEC` decode of one component: bare name, NBT value),
/// which lives in `beichen-world`, above this crate. The server installs it once at startup.
pub type ComponentDecoder = fn(&str, &mc_nbt::Tag) -> Option<DataComponent>;

static COMPONENT_DECODER: std::sync::OnceLock<ComponentDecoder> = std::sync::OnceLock::new();

/// Install the persistent component codec `set_components` decodes unmodelled components with. Later calls
/// are ignored.
pub fn set_component_decoder(decoder: ComponentDecoder) {
    let _ = COMPONENT_DECODER.set(decoder);
}

pub(crate) fn decode_component(short: &str, tag: &mc_nbt::Tag) -> Option<DataComponent> {
    COMPONENT_DECODER.get().and_then(|decode| decode(short, tag))
}

/// A `set_components` value: typed by one of the JSON arms, or the raw NBT of a component they do not model.
enum SetComponent {
    Typed(DataComponent),
    Raw(mc_nbt::Tag),
}

/// Minimal JSON → component for `set_components`. Covers the scalar / enchantment / NBT-backed
/// component kinds; every other component is returned raw for the persistent codec.
fn json_to_component(name: &str, value: &serde_json::Value) -> Option<SetComponent> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(SetComponent::Typed(match short {
        "enchantments" | "stored_enchantments" => {
            let obj = value.as_object()?;
            let mut list = Vec::new();
            for (k, lvl) in obj {
                let id = enchantment_id(&crate::ns_of(k))?;
                list.push((id as i32, lvl.as_i64()? as i32));
            }
            DataComponent::Enchantments(list)
        }
        "max_stack_size" | "max_damage" | "damage" | "repair_cost"
        | "additional_trade_cost" | "ominous_bottle_amplifier" => {
            DataComponent::Int(value.as_i64()? as i32)
        }
        // `MapId.CODEC` is an Int on JSON/NBT but a MapId value.
        "map_id" => DataComponent::MapId(value.as_i64()? as i32),
        "minimum_attack_charge" | "potion_duration_scale" => {
            DataComponent::Float(value.as_f64()? as f32)
        }
        "enchantment_glint_override" => DataComponent::Bool(value.as_bool()?),
        "unbreakable" | "creative_slot_lock" | "glider" => DataComponent::Unit,
        "custom_name" | "item_name" => DataComponent::Component(Box::new(
            mc_protocol::text::Text::from_nbt(&mc_nbt::json_to_nbt(value)).ok()?,
        )),
        "dyed_color" => DataComponent::DyedColor(value.as_i64()? as i32),
        "item_model" | "tooltip_style" | "note_block_sound" => {
            let s = value.as_str()?;
            DataComponent::Identifier(s.parse().ok()?)
        }
        // `ArmorTrim.CODEC`: `{material, pattern}` registry names
        // `ByteBufCodecs.holder` ids (`SetComponentsFunction` uses it for `trial_chamber` armor).
        "trim" => {
            let obj = value.as_object()?;
            let material = obj.get("material")?.as_str()?;
            let pattern = obj.get("pattern")?.as_str()?;
            DataComponent::ArmorTrim(mc_protocol::item::ArmorTrim::reference(
                i32::from(synced::entry_id("minecraft:trim_material", &ns_of(material))?),
                i32::from(synced::entry_id("minecraft:trim_pattern", &ns_of(pattern))?),
            ))
        }
        "custom_data" | "bucket_entity_data" => DataComponent::Nbt(mc_nbt::json_to_nbt(value)),
        _ => return Some(SetComponent::Raw(mc_nbt::json_to_nbt(value))),
    }))
}

/// Whether the stack's effective component `name` is present (`DataComponentGetter.has`): a
/// patch value, else the item default unless the patch removed it.
pub fn has_effective_component(stack: &ItemStack, name: &str) -> bool {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    if stack.patch.get_named(short).is_some() {
        return true;
    }
    if mc_protocol::item::component_id(short).is_some_and(|id| stack.patch.removed().contains(&id)) {
        return false;
    }
    let Some(snbt) = stack.item.components_snbt() else {
        return false;
    };
    mc_nbt::snbt::parse_compound(snbt)
        .is_ok_and(|c| c.get(&format!("minecraft:{short}")).is_some())
}

/// The stack's effective `name` component (`DataComponentGetter.get` in
/// `DataComponentExactPredicate.test`): a patch override first, else the item's
/// default components (`items.json`'s SNBT `components` map — `Item.components()`).
/// A patch *removal* keeps the component absent (the default does not come
/// back), matching `PatchedDataComponentMap.get`.
pub fn effective_component(stack: &ItemStack, name: &str) -> Option<DataComponent> {
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    if let Some(c) = stack.patch.get_named(short) {
        return Some(c.clone());
    }
    if stack
        .patch
        .removed()
        .iter()
        .any(|id| mc_protocol::item::component_id(short) == Some(*id))
    {
        return None;
    }
    let snbt = stack.item.components_snbt()?;
    let c = mc_nbt::snbt::parse_compound(snbt).ok()?;
    crate::model::component_value(short, c.get(&format!("minecraft:{short}"))?)
}

// ---------------------------------------------------------------------------
// `furnace_smelt` — smelting recipe lookup.
//
// Vanilla resolves `RecipeManager.getRecipeFor(RecipeType.SMELTING, input)`
// The recipe corpus ships
// `assets/smelting.json`, produced by scanning
//  for `"type": "smelting"` and
// expanding item-tag ingredients to member names (all vanilla smelting
// results have count 1). build.rs re-emits it as the sorted `SMELTING`
// table; lookup is a binary search.
// ---------------------------------------------------------------------------

fn smelt_result(item: Item) -> Option<(Item, i32)> {
    let name = item.name();
    let rows = crate::tables_data::smelting();
    let i = rows
        .binary_search_by(|(k, _)| k.as_ref().cmp(name))
        .ok()?;
    Some((Item::from_name(&rows[i].1)?, 1))
}

// ---------------------------------------------------------------------------
// `HolderSet` reference acceptance (shared with trade generation)
// ---------------------------------------------------------------------------

/// `HolderSet` reference acceptance for an item — the one predicate
/// [`mc_rules::enchant::reference_accepts_item`] owns for enchantment
/// applicability (`Enchantment.canEnchant`/`isSupportedItem`,185-187`). A `#tag` resolves against the
/// embedded item-tag corpus (which carries every vanilla `enchantable/*`
/// tag); an unknown tag accepts nothing, exactly like an empty `HolderSet`
/// (`HolderSet.contains`). A plain entry id matches that item.
pub fn set_reference_accepts(reference: &str, item: Item) -> bool {
    mc_rules::enchant::reference_accepts_item(reference, item)
}

/// `ItemStack.getMaxDamage()` — the `minecraft:max_damage` component (patch
/// first, then the item's default components). `None` = not damageable.
pub fn stack_max_damage(stack: &ItemStack) -> Option<i32> {
    if let Some(DataComponent::Int(v)) = stack.patch.get(mc_data::components::MAX_DAMAGE) {
        return Some(*v);
    }
    let snbt = stack.item.components_snbt()?;
    let c = mc_nbt::snbt::parse_compound(snbt).ok()?;
    c.get("minecraft:max_damage")
        .and_then(|t| t.as_f64().map(|v| v as i32))
}

/// `ItemStack.getDamageValue()` (`minecraft:damage` component, 0 when absent).
pub fn stack_damage_value(stack: &ItemStack) -> i32 {
    match stack.patch.get(mc_data::components::DAMAGE) {
        Some(DataComponent::Int(v)) => *v,
        _ => 0,
    }
}

// -- predicate surface for advancement triggers (`mc_advancements::triggers`) ------------------

/// `IntRangePredicate.test(context, int)`: equality for a `Point`
/// for a `Line` `input >= min && input <= max`, the min bound drawn first.
fn range_matches_int<R: LootRng>(
    range: &RangePredicate,
    input: i32,
    rng: &mut R,
    test: &mut impl FnMut(&LootCondition) -> bool,
) -> bool {
    match range {
        RangePredicate::Point(value) => number_get_int_with(value, 0, rng, test) == input,
        RangePredicate::Line { min, max } => {
            if let Some(min) = min {
                if !(input >= number_get_int_with(min, 0, rng, test)) {
                    return false;
                }
            }
            match max {
                Some(max) => input <= number_get_int_with(max, 0, rng, test),
                None => true,
            }
        }
    }
}

/// `FloatRangePredicate.test(context, float)`: the float twin of
/// [`range_matches_int`]. `!(a >= b)` keeps NaN rejected, as Java's `>=` does.
fn range_matches_float<R: LootRng>(
    range: &RangePredicate,
    input: f32,
    rng: &mut R,
    test: &mut impl FnMut(&LootCondition) -> bool,
) -> bool {
    match range {
        RangePredicate::Point(value) => number_get_float_with(value, 0, rng, test) == input,
        RangePredicate::Line { min, max } => {
            if let Some(min) = min {
                if !(input >= number_get_float_with(min, 0, rng, test)) {
                    return false;
                }
            }
            match max {
                Some(max) => input <= number_get_float_with(max, 0, rng, test),
                None => true,
            }
        }
    }
}

/// `ContextAwarePredicate.matches`: every condition of the list passes for `ctx`
/// (`LootItemCondition.test` over the list).
pub fn conditions_match<R: LootRng>(conds: &[LootCondition], ctx: &LootContext<'_>, rng: &mut R) -> bool {
    Eval::new(ctx, None, rng).test_all(conds)
}

/// `ContextFloatProvider.getFloatUnsafe(ctx)`: the provider rolled
/// over the command's loot context. The raw value is returned, so the caller applies the finite
/// check (`ContextFloatProvider.getFloat`).
pub fn context_float_value<R: LootRng>(np: &NumberProvider, ctx: &LootContext<'_>, rng: &mut R) -> f32 {
    Eval::new(ctx, None, rng).get_float(np)
}

/// `ContextIntProvider.getIntUnsafe(ctx)` over the command's loot context.
pub fn context_int_value<R: LootRng>(np: &NumberProvider, ctx: &LootContext<'_>, rng: &mut R) -> i32 {
    Eval::new(ctx, None, rng).get_int(np)
}

/// `ItemModifier.apply(stack, context)` (`ItemCommands.applyModifier`):
/// the modifier's function, with its own conditions, over `stack`. `ctx` is the command context
/// (`ORIGIN`, optional `THIS_ENTITY`); enchantment ids resolve through the server's registry.
pub fn apply_item_modifier<'m, R: LootRng>(
    modifier: &'m LootFunction,
    stack: ItemStack,
    ctx: &'m LootContext<'m>,
    tables: Option<&'m LootTables>,
    enchantments: &'m mc_rules::enchant::Enchantments,
    rng: &'m mut R,
) -> ItemStack {
    Eval::new(ctx, tables, rng).with_enchantments(enchantments).apply_function(modifier, stack)
}

/// `ItemPredicate.test(stack)` — the same matcher loot conditions use.
pub fn item_predicate_matches<R: LootRng>(
    ctx: &LootContext<'_>,
    p: &ItemPredicate,
    stack: &ItemStack,
    rng: &mut R,
) -> bool {
    Eval::new(ctx, None, rng).item_predicate(p, stack)
}

/// `EntityPredicate.matches(level, position, entity)` over the caller's context.
pub fn entity_predicate_matches<R: LootRng>(
    ctx: &LootContext<'_>,
    p: &EntityPredicate,
    e: &EntityInfo<'_>,
    rng: &mut R,
) -> bool {
    Eval::new(ctx, None, rng).entity_predicate(e, p)
}

/// `LocationPredicate.matches(level, x, y, z)` at an arbitrary position (the
/// `DistanceTrigger.start_position` check): `e` supplies the position plus the
/// current level's dimension, `ctx` the block lookup.
pub fn location_predicate_matches<R: LootRng>(
    ctx: &LootContext<'_>,
    l: &crate::model::LocationPredicate,
    e: &EntityInfo<'_>,
    rng: &mut R,
) -> bool {
    Eval::new(ctx, None, rng).location_pred(e, l, 0.0)
}

/// `DamagePredicate.matches(player, source, originalDamage, actualDamage, blocked)`.
pub fn damage_predicate_matches<R: LootRng>(
    ctx: &LootContext<'_>,
    p: &crate::model::DamagePredicate,
    ds: &DamageSourceInfo<'_>,
    original_damage: f32,
    actual_damage: f32,
    blocked: bool,
    rng: &mut R,
) -> bool {
    if !p.dealt.matches(f64::from(original_damage)) || !p.taken.matches(f64::from(actual_damage)) {
        return false;
    }
    let mut eval = Eval::new(ctx, None, rng);
    if let Some(se) = &p.source_entity {
        let Some(e) = ds.source_entity else { return false };
        if !eval.entity_predicate(e, se) {
            return false;
        }
    }
    if let Some(b) = p.blocked
        && b != blocked
    {
        return false;
    }
    p.damage_type.as_ref().is_none_or(|t| eval.damage_source_pred(ds, t))
}

/// `DamageSourcePredicate.matches(player, source)` — the matcher `damage_source_properties` uses.
pub fn damage_source_matches<R: LootRng>(
    ctx: &LootContext<'_>,
    p: &DamageSourcePredicate,
    ds: &DamageSourceInfo<'_>,
    rng: &mut R,
) -> bool {
    Eval::new(ctx, None, rng).damage_source_pred(ds, p)
}

#[cfg(test)]
mod predicate_option_tests {
    use super::*;
    use rand::SeedableRng;

    /// The selector `predicate=` option builds its context with `THIS_ENTITY`
    /// and `ORIGIN` only. A `minecraft:entity_properties` condition with
    /// `entity: this` and an `entity_type` must therefore accept a zombie for
    /// `minecraft:zombie` and reject it for `minecraft:creeper`.
    ///
    /// `selector_options::predicate_option_reads_the_datapack_registry` failed
    /// exactly here in wave85 (is_creeper selected a zombie); this narrows the
    /// fault to parse-time or eval-time without a server boot.
    #[test]
    fn entity_type_predicate_selects_by_type() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"condition":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:entity_type":"minecraft:zombie"}}"#,
        )
        .expect("json");
        let cond = crate::parse_predicate_condition(&json).expect("parse");

        let zombie = EntityInfo { type_name: Some("minecraft:zombie"), is_living: true, pos: Some([2.5, 201.0, 0.5]), ..Default::default() };
        let ctx = LootContext { this_entity: Some(&zombie), origin: zombie.pos, ..Default::default() };
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        assert!(
            conditions_match(std::slice::from_ref(&cond), &ctx, &mut rng),
            "an is_zombie predicate must match a zombie"
        );

        let creeper_json: serde_json::Value = serde_json::from_str(
            r#"{"condition":"minecraft:entity_properties","entity":"this","predicate":{"minecraft:entity_type":"minecraft:creeper"}}"#,
        )
        .expect("json");
        let creeper = crate::parse_predicate_condition(&creeper_json).expect("parse");
        assert!(
            !conditions_match(std::slice::from_ref(&creeper), &ctx, &mut rng),
            "an is_creeper predicate must NOT match a zombie"
        );
    }
}

#[cfg(test)]
mod component_codec_tests {
    use super::*;
    use mc_data::item::Item;
    use rand::SeedableRng;

    /// `SetComponentsFunction` applies `DataComponentPatch.CODEC`, whose
    /// `map_id` value is `MapId.CODEC`, not a generic Int.
    #[test]
    fn set_components_preserves_a_typed_map_id() {
        let modifier = LootFunction::SetComponents {
            conditions: Vec::new(),
            components: vec![("minecraft:map_id".to_string(), serde_json::json!(7))],
        };
        let stack = ItemStack {
            item: Item::from_name("minecraft:filled_map").unwrap(),
            count: 1,
            patch: Default::default(),
        };
        let ctx = LootContext::default();
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let out = apply_item_modifier(
            &modifier,
            stack,
            &ctx,
            None,
            mc_rules::enchant::active_registry(),
            &mut rng,
        );
        assert_eq!(
            out.patch.get_named("map_id"),
            Some(&DataComponent::MapId(7))
        );
    }

    /// Every component kind `json_to_component` supports must survive a real
    /// `set_components` application with its typed variant intact.
    #[test]
    fn set_components_preserves_every_supported_typed_kind() {
        let mut cases: Vec<(&str, serde_json::Value, DataComponent)> = vec![
            ("minecraft:max_stack_size", serde_json::json!(16), DataComponent::Int(16)),
            ("minecraft:minimum_attack_charge", serde_json::json!(0.5), DataComponent::Float(0.5)),
            ("minecraft:enchantment_glint_override", serde_json::json!(true), DataComponent::Bool(true)),
            ("minecraft:unbreakable", serde_json::json!({}), DataComponent::Unit),
            (
                "minecraft:custom_name",
                serde_json::json!("Nombre"),
                DataComponent::Component(Box::new(mc_protocol::text::Text::literal("Nombre"))),
            ),
            (
                "minecraft:item_model",
                serde_json::json!("beichen:model"),
                DataComponent::Identifier("beichen:model".parse().unwrap()),
            ),
            (
                "minecraft:enchantments",
                serde_json::json!({"minecraft:sharpness": 5}),
                DataComponent::Enchantments(vec![(
                    i32::from(mc_data::synced::entry_id("minecraft:enchantment", "minecraft:sharpness").unwrap()),
                    5,
                )]),
            ),
            ("minecraft:dyed_color", serde_json::json!(0x336699), DataComponent::DyedColor(0x336699)),
            ("minecraft:map_id", serde_json::json!(7), DataComponent::MapId(7)),
        ];
        let material = i32::from(mc_data::synced::entry_id("minecraft:trim_material", "minecraft:amethyst").unwrap());
        let pattern = i32::from(mc_data::synced::entry_id("minecraft:trim_pattern", "minecraft:bolt").unwrap());
        cases.push((
            "minecraft:trim",
            serde_json::json!({"material": "minecraft:amethyst", "pattern": "minecraft:bolt"}),
            DataComponent::ArmorTrim(mc_protocol::item::ArmorTrim::reference(material, pattern)),
        ));

        for (name, value, expected) in cases {
            let modifier = LootFunction::SetComponents {
                conditions: Vec::new(),
                components: vec![(name.to_string(), value)],
            };
            let stack = ItemStack {
                item: Item::from_name("minecraft:stone").unwrap(),
                count: 1,
                patch: Default::default(),
            };
            let ctx = LootContext::default();
            let mut rng = rand::rngs::StdRng::seed_from_u64(7);
            let out = apply_item_modifier(
                &modifier,
                stack,
                &ctx,
                None,
                mc_rules::enchant::active_registry(),
                &mut rng,
            );
            assert_eq!(out.patch.get_named(name), Some(&expected), "{name}");
        }
    }
}
