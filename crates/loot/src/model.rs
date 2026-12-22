//! Loot-table data model + JSON parser.
//!
//! Ported from `net.minecraft.world.level.storage.loot.*` (26.3). Field names
//! and dispatch keys match vanilla `LootPoolEntries` / `LootItemConditions` /
//! `LootItemFunctions` / `NumberProviders` codec ids.
//!
//! Parse strictness: an *unknown* type/condition/function id or an unknown
//! component-predicate key is a hard error — vanilla would refuse to load such
//! a table, so silently treating it as "condition passes" would fabricate
//! drops vanilla never emits.

use serde_json::Value;

use mc_protocol::item::DataComponent;
use mc_protocol::text::Text;

mod items;
mod item_predicates;
pub use item_predicates::parse_item_predicate;
pub use items::{AttributeSpec, CopyOp, FireworkSpec, ListOp, MergeStrategy, NameSource, NbtSource};
use crate::eval::EntityRole;

fn ns(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

/// `MobEffectsPredicate.CODEC`: an unbounded map of effect id → instance predicate
/// (`{:?}` = presence only). Shared by `EntityPredicate.effects` and the
/// `effects_changed` advancement trigger.
pub fn parse_mob_effects_json(v: &Value) -> P<Vec<(String, EffectInstancePredicate)>> {
    let m = v.as_object().ok_or_else(|| ParseError("`effects` not an object".into()))?;
    let mut out = Vec::with_capacity(m.len());
    for (ek, ev) in m {
        let eo = ev.as_object().ok_or_else(|| ParseError("effect predicate not an object".into()))?;
        out.push((
            ns(ek),
            EffectInstancePredicate {
                amplifier: match eo.get("amplifier") {
                    None | Some(Value::Null) => Bounds::any(),
                    Some(a) => parse_int_bounds(a)?,
                },
                duration: match eo.get("duration") {
                    None | Some(Value::Null) => Bounds::any(),
                    Some(d) => parse_int_bounds(d)?,
                },
                ambient: eo.get("ambient").and_then(|v| v.as_bool()),
                visible: eo.get("visible").and_then(|v| v.as_bool()),
            },
        ));
    }
    Ok(out)
}

/// `StatePropertiesPredicate.CODEC` (`{"properties": {name: value}}`) — shared by
/// `enter_block`'s `state` field.
pub fn parse_state_properties_json(v: &Value) -> P<Vec<PropertyMatcher>> {
    let obj = v.as_object().ok_or_else(|| ParseError("state predicate not an object".into()))?;
    parse_state_properties(obj.get("properties"))
}

#[derive(Debug)]
pub struct LootTable {
    pub pools: Vec<LootPool>,
    pub functions: Vec<LootFunction>,
    /// `random_sequence` — unused for evaluation (per-call RNG), kept for parity.
    pub random_sequence: Option<String>,
}

#[derive(Debug)]
pub struct LootPool {
    pub entries: Vec<Entry>,
    pub conditions: Vec<LootCondition>,
    pub functions: Vec<LootFunction>,
    pub rolls: NumberProvider,
    pub bonus_rolls: NumberProvider,
}

/// Pre-resolved `minecraft:item` entry payload (`Item::from_name` done once at parse time).
#[derive(Debug)]
pub struct ItemEntry {
    pub name: String,
    pub item: Option<mc_data::item::Item>,
}

/// `LootPoolEntryContainer`.
#[derive(Debug)]
pub enum Entry {
    /// `minecraft:item` (LootItem) — pre-resolved `Item` + original name.
    Item(Singleton<ItemEntry>),
    /// `minecraft:empty` (EmptyLootItem)
    Empty(Singleton<()>),
    /// `minecraft:dynamic` (DynamicLoot) — `name` is a dynamic-drop id.
    Dynamic(Singleton<String>),
    /// `minecraft:tag` (TagEntry)
    Tag(Singleton<TagEntryData>),
    /// `minecraft:loot_table` (NestedLootTable)
    TableRef(Singleton<NestedTableData>),
    /// `minecraft:slots` (SlotLoot)
    Slot(Singleton<SlotSource>),
    /// `minecraft:alternatives` (AlternativesEntry). `functions` is the container's `modifier`
    /// (`LootPoolEntryContainer.commonFields`), applied to every leaf the entry emits.
    Alternatives { children: Vec<Entry>, conditions: Vec<LootCondition>, functions: Vec<LootFunction> },
    /// `minecraft:group` (EntryGroup), with the container's `modifier` as for `Alternatives`.
    Group { children: Vec<Entry>, conditions: Vec<LootCondition>, functions: Vec<LootFunction> },
    /// `minecraft:sequence` (SequentialEntry), with the container's `modifier` as for `Alternatives`.
    Sequence { children: Vec<Entry>, conditions: Vec<LootCondition>, functions: Vec<LootFunction> },
}

/// `LootPoolSingletonContainer` fields: weight/quality + entry conditions/functions.
#[derive(Debug)]
pub struct Singleton<T> {
    pub weight: i32,
    pub quality: i32,
    pub conditions: Vec<LootCondition>,
    pub functions: Vec<LootFunction>,
    pub inner: T,
}

#[derive(Debug)]
pub struct TagEntryData {
    /// Tag name (`#`-stripped, namespaced).
    pub tag: String,
    pub expand: bool,
}

/// `SlotSource`, the value of a `minecraft:slots` entry and
/// of the `minecraft:slot_source` registry.
#[derive(Debug, Clone)]
pub enum SlotSource {
    /// `empty`: no slots.
    Empty,
    /// `group` — a union of sources.
    Group(Vec<SlotSource>),
    /// `filtered` — `item_filter` over the slots.
    Filtered { source: Box<SlotSource>, filter: Box<ItemPredicate> },
    /// `limit_slots`.
    Limit { source: Box<SlotSource>, limit: i32 },
    /// `slot_range`: a `SlotRange` by name.
    Range { source: String, slots: String },
    /// `contents`: a container component.
    Contents { source: Box<SlotSource>, component: ContainerKind },
}

/// `NestedLootTable.contents`: Either<ResourceKey, LootTable>.
#[derive(Debug)]
pub enum NestedTable {
    Ref(String),
    Inline(Box<LootTable>),
    /// A `HolderSet<LootTable>` written as a list of ids/inline tables
    /// (`LootTable.LIST_CODEC`).
    List(Vec<NestedTable>),
}

/// `NestedLootTable` payload: the `value` holder set and the `expand` flag
/// (`ExpandableContainerBase.expandableFields`).
#[derive(Debug)]
pub struct NestedTableData {
    pub table: NestedTable,
    pub expand: bool,
}

/// `IntRangePredicate` / `FloatRangePredicate`: a `Point` tests equality with its value, a `Line` the
/// inclusive `min`/`max` (either optional; neither set accepts everything).
#[derive(Debug, Clone)]
pub enum RangePredicate {
    Point(NumberProvider),
    Line { min: Option<NumberProvider>, max: Option<NumberProvider> },
}

/// `LootItemCondition`.
#[derive(Debug, Clone)]
pub enum LootCondition {
    /// `minecraft:survives_explosion` (ExplosionCondition)
    SurvivesExplosion,
    /// `minecraft:match_tool` (MatchTool); `None` = empty predicate → tool must exist.
    MatchTool(Option<Box<ItemPredicate>>),
    /// `minecraft:table_bonus` (BonusLevelTableCondition)
    TableBonus { enchantment: String, chances: Vec<f32> },
    /// `minecraft:random_chance` (LootItemRandomChanceCondition)
    RandomChance(NumberProvider),
    /// `minecraft:random_chance_with_enchanted_bonus`
    /// (LootItemRandomChanceWithEnchantedBonusCondition)
    RandomChanceEnchantedBonus {
        unenchanted: f32,
        enchanted: LevelBasedValue,
        enchantment: String,
    },
    /// `minecraft:block_state_property` (LootItemBlockStatePropertyCondition, 26.2)
    BlockStateProperty {
        block: String,
        properties: Vec<PropertyMatcher>,
    },
    /// `minecraft:match_block` (MatchBlock, 26.3): a `BlockPredicate` on the
    /// broken block's state.
    MatchBlock(BlockPredicate),
    /// `minecraft:int_value_check`: the int `value` against `range`.
    IntValueCheck { value: NumberProvider, range: RangePredicate },
    /// `minecraft:float_value_check`: the float `value` against `range`.
    FloatValueCheck { value: NumberProvider, range: RangePredicate },
    /// `minecraft:reference` or bare 26.x holder-id reference into the
    /// `minecraft:predicate` registry (resolved at eval time so datapack
    /// predicates and vanilla overrides work without reparsing vanilla tables).
    Reference(String),
    /// `minecraft:weather_check`: optional raining/thundering checks against the level.
    WeatherCheck { raining: Option<bool>, thundering: Option<bool> },
    /// `minecraft:time_check`: level day time (optionally modulo `period`) in `value`.
    TimeCheck { value: RangePredicate, period: Option<i64> },
    /// `minecraft:entity_scores`: every `(objective, range)` matches `entity`'s score.
    EntityScores { entity: EntityTarget, scores: Vec<(String, RangePredicate)> },
    /// Always-false placeholder condition.
    Never,
    /// `minecraft:killed_by_player` (LootItemKilledByPlayerCondition) —
    /// `context.hasParameter(LAST_DAMAGE_PLAYER)`.
    KilledByPlayer,
    /// `minecraft:damage_source_properties` (DamageSourceCondition).
    DamageSourceProperties { predicate: Option<DamageSourcePredicate> },
    /// `minecraft:inverted` (InvertedLootItemCondition)
    Inverted(Box<LootCondition>),
    /// `minecraft:any_of` / `minecraft:all_of`
    AnyOf(Vec<LootCondition>),
    AllOf(Vec<LootCondition>),
    /// `minecraft:entity_properties` (LootItemEntityPropertyCondition)
    EntityProperties {
        entity: EntityTarget,
        predicate: Option<EntityPredicate>,
    },
    /// `minecraft:location_check` (LocationCheck,:
    /// a whole `LocationPredicate` at ORIGIN + offset).
    LocationCheck {
        predicate: Option<LocationPredicate>,
        offset: [i32; 3],
    },
}

#[derive(Debug, Clone, Copy)]
pub enum EntityTarget {
    /// `this` → `LootContextParams.THIS_ENTITY` (block: the breaker; entity:
    /// the dying mob).
    This,
    /// `attacker` → `LootContextParams.ATTACKING_ENTITY`
    /// (`damageSource.getEntity()` — the killer, e.g. the player behind an
    /// arrow; creeper.json checks `#minecraft:skeletons` here for disc drops).
    Attacker,
    /// `direct_attacker` → `LootContextParams.DIRECT_ATTACKING_ENTITY`
    /// (`damageSource.getDirectEntity()` — the projectile entity).
    DirectAttacker,
    /// `attacking_player` → `LootContextParams.LAST_DAMAGE_PLAYER`
    /// (the last player that damaged the mob; only set when vanilla's
    /// `LootItemKilledByPlayerCondition` would also pass).
    AttackingPlayer,
    /// `interacting_entity` → `LootContextParams.INTERACTING_ENTITY` (the player that used the
    /// item in a `block_interact` context).
    InteractingEntity,
    /// `target_entity` → `LootContextParams.TARGET_ENTITY` (the `/compute entity`
    /// target, `LootContextParamSets.COMMAND_COMPUTE_ENTITY`).
    TargetEntity,
}

/// `EntityPredicate`:
/// 26.2 turned the object into a dispatched map over the
/// `ENTITY_SUB_PREDICATE_TYPE` registry
/// (keys registered in
/// ), so every field is now a `minecraft:…`
/// dispatch key (`type` → `entity_type`, `type_specific` inlined per kind as
/// `type_specific/<kind>`). The fields the vanilla `entities/*` loot tables
/// exercise plus `effects`/`location` parse here; `distance`, `movement`,
/// `nbt`, `periodic_tick`, `team`, `slots`, `entity_tags` and the partial
/// component `predicates` are not used by vanilla entity tables and are
/// rejected at parse time.
#[derive(Debug, Clone)]
pub struct EntityPredicate {
    /// `minecraft:entity_type` (`EntityTypePredicate`, holder set over the
    /// entity-type registry).
    pub entity_type: Option<ItemSet>,
    /// `minecraft:distance` (`DistancePredicate`) between the context origin
    /// (the player for advancement predicates) and the entity.
    pub distance: Option<DistancePredicate>,
    /// `minecraft:flags` — `EntityFlagsPredicate` (is_on_fire, is_baby, …).
    pub flags: Vec<(FlagField, bool)>,
    /// `minecraft:equipment` — `EntityEquipmentPredicate` per-slot item
    /// predicates.
    pub equipment: Vec<(EquipSlot, ItemPredicate)>,
    /// `minecraft:type_specific/<kind>` — `EntitySubPredicate`, one entry per
    /// dispatch key present (`cube_mob`/`raider`/`sheep`/`fishing_hook`; the
    /// advancement-only kinds parse-error). The dispatched map ANDs its
    /// entries (`EntityPredicate.combine`), so
    /// multiple kinds can appear on one predicate.
    pub type_specific: Vec<TypeSpecificPredicate>,
    /// `minecraft:vehicle` — recursively an `EntityPredicate` tested against
    /// `entity.getVehicle()`.
    pub vehicle: Option<Box<EntityPredicate>>,
    /// `minecraft:location`/`stepping_on`/`movement_affected_by` —
    /// `EntityPredicate.LocationWrapper`.
    pub located: Option<LocationPredicate>,
    pub stepping_on: Option<LocationPredicate>,
    pub movement_affected_by: Option<LocationPredicate>,
    /// `minecraft:passenger` — `entity.getPassengers().stream().noneMatch(matches)` ⇒ the
    /// predicate fails when *no* passenger matches (empty list included).
    pub passenger: Option<Box<EntityPredicate>>,
    /// `minecraft:targeted_entity` — `Mob.getTarget()`; non-Mob → no target → fails.
    pub targeted_entity: Option<Box<EntityPredicate>>,
    /// `minecraft:effects` — `MobEffectsPredicate` (unboundedMap effect id → instance
    /// predicate; an entry `{}` asserts the effect is present).
    pub effects: Vec<(String, EffectInstancePredicate)>,
    /// `minecraft:components` — `EntityExactDataComponentsPredicate` over
    /// *entity* components (26.1 moved sheep color, frog variant, … onto the
    /// entity component patch). Exact match on the component's encoded JSON
    /// value.
    pub components: Vec<(String, Value)>,
}

/// `EntityFlagsPredicate` field names ( CODEC keys).
#[derive(Debug, Clone, Copy)]
pub enum FlagField {
    /// `is_on_ground`
    OnGround,
    /// `is_on_fire`
    OnFire,
    /// `is_sneaking` (vanilla reads `Entity.isCrouching`)
    Sneaking,
    /// `is_sprinting`
    Sprinting,
    /// `is_swimming`
    Swimming,
    /// `is_flying` (vanilla: `isFallFlying || abilities.flying`)
    Flying,
    /// `is_baby` — `LivingEntity.isBaby`; non-living entities pass (vanilla
    /// quirk: `EntityFlagsPredicate.matches` early-returns true for them).
    Baby,
    /// `is_in_water`
    InWater,
    /// `is_fall_flying` — non-living entities pass (same quirk).
    FallFlying,
}

/// `EquipmentSlot` names in `EntityEquipmentPredicate` codec order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquipSlot {
    Head,
    Chest,
    Legs,
    Feet,
    Body,
    Mainhand,
    Offhand,
}

/// `EntitySubPredicate` — the value of a `minecraft:type_specific/<kind>`
/// dispatch key. Only the kinds vanilla
/// data references are modelled; the remaining `PlayerPredicate` fields
/// (`level`, `food`, `gamemode`, `stats`, `recipes`, `advancements`, `input`)
/// parse-error on their own names.
#[derive(Debug, Clone)]
pub enum TypeSpecificPredicate {
    /// `minecraft:type_specific/cube_mob` (`CubeMobPredicate`) — `size` bounds
    /// vs `AbstractCubeMob.getSize()` (slime
    /// *and* magma cube are cube mobs in 26.2).
    CubeMob { size: Bounds<i32> },
    /// `minecraft:type_specific/raider` (`RaiderPredicate`)
    /// `Raider.hasRaid`/`isCaptain`.
    Raider { has_raid: bool, is_captain: bool },
    /// `minecraft:type_specific/sheep` (`SheepPredicate`) — `Sheep.isSheared`
    Sheep { sheared: Option<bool> },
    /// `minecraft:type_specific/fishing_hook` (`FishingHookPredicate`)
    /// `in_open_water` vs `FishingHook.isOpenWaterFishing`
    /// the `minecraft:gameplay/fishing`
    /// table's treasure pool is gated on it.
    FishingHook { in_open_water: Option<bool> },
    /// `minecraft:type_specific/lightning` (`LightningBoltPredicate`, the
    ///  dispatch key) — `blocks_set_on_fire`
    /// bounds and the `entity_struck` hit-entity predicate
    /// (28-32`).
    LightningBolt {
        blocks_set_on_fire: Bounds<i32>,
        entity_struck: Option<Box<EntityPredicate>>,
    },
    /// `minecraft:type_specific/player` (`PlayerPredicate`) — `looking_at`,
    /// the `ProjectileUtil.getEntityHitResult` ray-cast target of
    /// `PlayerPredicate.matches`.
    Player { looking_at: Option<Box<EntityPredicate>> },
}

/// `DistancePredicate`:
/// per-axis absolute deltas plus the horizontal and euclidean totals.
#[derive(Debug, Clone)]
pub struct DistancePredicate {
    pub x: Bounds<f64>,
    pub y: Bounds<f64>,
    pub z: Bounds<f64>,
    pub horizontal: Bounds<f64>,
    pub absolute: Bounds<f64>,
}

impl DistancePredicate {
    /// `DistancePredicate.matches(x0, y0, z0, x1, y1, z1)`
    /// float per-axis deltas, then the
    /// squared horizontal/absolute bounds.
    pub fn matches(&self, x0: f64, y0: f64, z0: f64, x1: f64, y1: f64, z1: f64) -> bool {
        let xd = (x0 - x1) as f32;
        let yd = (y0 - y1) as f32;
        let zd = (z0 - z1) as f32;
        if !self.x.matches(f64::from(xd.abs()))
            || !self.y.matches(f64::from(yd.abs()))
            || !self.z.matches(f64::from(zd.abs()))
        {
            return false;
        }
        matches_sqr(&self.horizontal, xd * xd + zd * zd)
            && matches_sqr(&self.absolute, xd * xd + yd * yd + zd * zd)
    }
}

/// `MinMaxBounds.Doubles.matchesSqr`: the bounds apply
/// to the squared input as the squares of their own ends.
fn matches_sqr(b: &Bounds<f64>, sq: f32) -> bool {
    let sq = f64::from(sq);
    b.min.is_none_or(|m| sq >= m * m) && b.max.is_none_or(|m| sq <= m * m)
}

/// `DistancePredicate.CODEC`: all five bounds optional (`ANY`).
pub fn parse_distance_predicate(v: &Value) -> P<DistancePredicate> {
    let obj = v
        .as_object()
        .ok_or_else(|| ParseError("distance predicate not an object".into()))?;
    let b = |k: &str| parse_f64_bounds(obj.get(k));
    let out = DistancePredicate {
        x: b("x")?,
        y: b("y")?,
        z: b("z")?,
        horizontal: b("horizontal")?,
        absolute: b("absolute")?,
    };
    for k in obj.keys() {
        match k.as_str() {
            "x" | "y" | "z" | "horizontal" | "absolute" => {}
            other => return err(format!("unsupported distance field `{other}`")),
        }
    }
    Ok(out)
}

/// `MobEffectsPredicate.MobEffectInstancePredicate` — bounds on amplifier and
/// duration plus ambient/visible flags. `{}` = presence check only.
#[derive(Debug, Clone)]
pub struct EffectInstancePredicate {
    pub amplifier: Bounds<i32>,
    pub duration: Bounds<i32>,
    pub ambient: Option<bool>,
    pub visible: Option<bool>,
}

/// `LocationPredicate.CODEC`:
/// `position` (MinMaxBounds.Doubles), `biomes`/`structures` holder sets,
/// `dimension` (ResourceKey<Level>), `smokey` (`CampfireBlock.isSmokeyPos`) and
/// `block` (`blocks` holder-set + `state` matchers). `light`/`fluid`/
/// `can_see_sky` parse-error: no vanilla advancement or loot table carries them.
#[derive(Debug, Clone)]
pub struct LocationPredicate {
    pub position: Option<PositionBounds>,
    /// `biomes` — `RegistryCodecs.homogeneousList(Registries.BIOME)`; matches
    /// `level.getBiome(pos)`.
    pub biomes: Option<ItemSet>,
    /// `structures` — `RegistryCodecs.homogeneousList(Registries.STRUCTURE)`;
    /// matches `structureManager().getStructureWithPieceAt(pos, set)`
    pub structures: Option<ItemSet>,
    pub dimension: Option<String>,
    /// `smokey` — `CampfireBlock.isSmokeyPos(level, pos)`
    pub smokey: Option<bool>,
    pub block: Option<BlockPredicate>,
}

/// `MinMaxBounds.Doubles` per axis (`LocationPredicate.PositionPredicate`).
#[derive(Debug, Clone, Copy)]
pub struct PositionBounds {
    pub x: Bounds<f64>,
    pub y: Bounds<f64>,
    pub z: Bounds<f64>,
}

/// `DamageSourcePredicate`
/// for `minecraft:damage_source_properties`.
#[derive(Debug, Clone)]
pub struct DamageSourcePredicate {
    /// `tags` — `TagPredicate<DamageType>` list: `{id, expected}`.
    pub tags: Vec<TagCheck>,
    /// `direct_entity` — `EntityPredicate` vs `DamageSource.getDirectEntity`.
    pub direct_entity: Option<EntityPredicate>,
    /// `source_entity` — `EntityPredicate` vs `DamageSource.getEntity`.
    pub source_entity: Option<EntityPredicate>,
    /// `is_direct` — `DamageSource.isDirect()`.
    pub is_direct: Option<bool>,
}

/// `DamagePredicate`: the
/// `player_hurt_entity` / `entity_hurt_player` damage fields.
#[derive(Debug, Clone)]
pub struct DamagePredicate {
    pub dealt: Bounds<f64>,
    pub taken: Bounds<f64>,
    pub source_entity: Option<EntityPredicate>,
    pub blocked: Option<bool>,
    pub damage_type: Option<DamageSourcePredicate>,
}

/// `TagPredicate<T>` (`{id: tag_name, expected: bool}`).
#[derive(Debug, Clone)]
pub struct TagCheck {
    /// Tag name (namespaced, `#`-stripped).
    pub tag: String,
    pub expected: bool,
}


/// `ItemPredicate`: defined in `model::item_predicates`.
pub use item_predicates::{
    CollectionPredicate, ComponentPredicate, FireworkPredicate, ItemPredicate, AttributeModifierPredicate,
};

/// `HolderSet`-like: matches either a tag membership or a set of ids.
#[derive(Debug, Clone)]
pub enum ItemSet {
    /// `#tag` membership check.
    Tag(String),
    /// One or more registry names (OR).
    Names(Vec<String>),
}

/// `MinMaxBounds.Ints`-shaped bounds (`{min?, max?}` or exact int).
#[derive(Debug, Clone, Copy)]
pub struct Bounds<T> {
    pub min: Option<T>,
    pub max: Option<T>,
}

impl<T: PartialOrd + Copy> Bounds<T> {
    pub fn matches(&self, v: T) -> bool {
        self.min.is_none_or(|m| v >= m) && self.max.is_none_or(|m| v <= m)
    }
    pub fn any() -> Self {
        Bounds { min: None, max: None }
    }
}

/// `EnchantmentPredicate`.
#[derive(Debug, Clone)]
pub struct EnchantmentSubPredicate {
    /// `enchantments`: optional HolderSet over the enchantment registry.
    /// `None` = "any enchantment" (`EnchantmentPredicate.enchantments` empty).
    pub enchantments: Option<ItemSet>,
    /// `levels`: `MinMaxBounds.Ints`.
    pub levels: Bounds<i32>,
}

/// `StatePropertiesPredicate.PropertyMatcher`.
#[derive(Debug, Clone)]
pub struct PropertyMatcher {
    pub name: String,
    /// `ExactMatcher` or `RangedMatcher`.
    pub value: PropValue,
}

#[derive(Debug, Clone)]
pub enum PropValue {
    Exact(String),
    Ranged { min: Option<String>, max: Option<String> },
}

/// `LocationPredicate.block` subset: `blocks` HolderSet + `state` properties.
#[derive(Debug, Clone)]
pub struct BlockPredicate {
    pub blocks: Option<ItemSet>,
    pub state: Vec<PropertyMatcher>,
}

/// One `SetStewEffectFunction.EffectEntry`: the
/// `type` mob effect and its `duration` provider.
#[derive(Debug, Clone)]
pub struct StewEffect {
    pub effect: String,
    pub duration: NumberProvider,
}

/// `LootItemFunction`.
#[derive(Debug)]
pub enum LootFunction {
    /// `minecraft:set_count` (SetItemCountFunction)
    SetCount { conditions: Vec<LootCondition>, count: NumberProvider, add: bool },
    /// `minecraft:apply_bonus` (ApplyBonusCount)
    ApplyBonus {
        conditions: Vec<LootCondition>,
        enchantment: String,
        formula: BonusFormula,
    },
    /// `minecraft:explosion_decay` (ApplyExplosionDecay)
    ExplosionDecay { conditions: Vec<LootCondition> },
    /// `minecraft:limit_count` (LimitCount)
    LimitCount { conditions: Vec<LootCondition>, min: Option<NumberProvider>, max: Option<NumberProvider> },
    /// `minecraft:enchanted_count_increase` (EnchantedCountIncreaseFunction):
    /// `stack.count += round(enchantment_level(attacker) * count.getFloat)`,
    /// clamped to `limit` when `limit > 0`.
    EnchantedCountIncrease {
        conditions: Vec<LootCondition>,
        enchantment: String,
        count: NumberProvider,
        limit: i32,
    },
    /// `minecraft:furnace_smelt` (SmeltItemFunction): replaces the stack with
    /// its smelting result (`count = input.count * result.count`, clamped to
    /// `result.max_stack_size`); `use_input_count` toggles the multiplier.
    FurnaceSmelt {
        conditions: Vec<LootCondition>,
        use_input_count: bool,
    },
    /// `minecraft:set_potion` (SetPotionFunction): sets `potion_contents`'s
    /// `potion` field (PotionContents::withPotion — other fields preserved).
    SetPotion { conditions: Vec<LootCondition>, potion: String },
    /// `minecraft:set_stew_effect` (SetStewEffectFunction):
    /// a suspicious stew takes one random `(effect, duration)` entry.
    SetStewEffect { conditions: Vec<LootCondition>, effects: Vec<StewEffect> },
    /// `minecraft:set_damage` (SetItemDamageFunction):
    /// `damageValue = floor((1 - clamp(ratio + base, 0, 1)) * maxDamage)`
    /// where `base = add? 1 - damage/maxDamage: 0`; ignored for items
    /// without a `minecraft:max_damage` component.
    SetDamage { conditions: Vec<LootCondition>, damage: NumberProvider, add: bool },
    /// `minecraft:set_ominous_bottle_amplifier`
    /// (SetOminousBottleAmplifierFunction): `ominous_bottle_amplifier =
    /// clamp(amplifier.getInt, 0, 4)`.
    SetOminousBottleAmplifier {
        conditions: Vec<LootCondition>,
        amplifier: NumberProvider,
    },
    /// `minecraft:copy_components` (CopyComponentsFunction) — `block_entity`
    /// source only; `this` source unsupported in block context.
    CopyComponents {
        conditions: Vec<LootCondition>,
        include: Option<Vec<String>>,
        exclude: Vec<String>,
    },
    /// `minecraft:copy_state` (CopyBlockState)
    CopyState { conditions: Vec<LootCondition>, block: String, properties: Vec<String> },
    /// `minecraft:set_components` (SetComponentsFunction)
    SetComponents { conditions: Vec<LootCondition>, components: Vec<(String, Value)> },
    /// `minecraft:enchant_randomly` (EnchantRandomlyFunction):
    /// picks a random enchantment (`options`, a `HolderSet<Enchantment>`
    /// when present, else
    /// any registry enchantment filtered by `only_compatible`) and
    /// applies it at a random level — a book becomes an
    /// `enchanted_book`.
    /// `include_additional_cost_component` reads the `ADDITIONAL_COST_COMPONENT_ALLOWED`
    /// context param — see
    /// `LootContext::additional_cost_component_allowed`.
    EnchantRandomly {
        conditions: Vec<LootCondition>,
        options: Option<ItemSet>,
        only_compatible: bool,
        include_additional_cost_component: bool,
    },
    /// `minecraft:set_name`: writes a text
    /// component into `custom_name` (`target: custom_name`, the default) or
    /// `item_name` (`target: item_name`). The `entity` name-resolution field
    /// needs a command source; vanilla applies a no-op resolver without one
    /// (`SetNameFunction.createResolver` `), which is the case here.
    SetName { conditions: Vec<LootCondition>, name: Option<Text>, item_name_target: bool },
    /// `minecraft:exploration_map`:
    /// replaces a `minecraft:map` with the filled map of the nearest
    /// structure in `destination`; the world half is [`crate::ExplorerMaps`].
    ExplorationMapFn { conditions: Vec<LootCondition>, spec: crate::trade::ExplorationMap },
    /// `minecraft:set_instrument`:
    /// a goat horn takes a random instrument from `options`
    /// (`#minecraft:regular_goat_horns`, `#minecraft:screaming_goat_horns`).
    SetInstrument { conditions: Vec<LootCondition>, options: ItemSet },
    /// `minecraft:set_enchantments`:
    /// writes each `(enchantment, level provider)` into the item's
    /// `enchantments` (an `enchanted_book` uses `stored_enchantments`),
    /// replacing (`add: false`, the default) or adding to the current level.
    SetEnchantments {
        conditions: Vec<LootCondition>,
        enchantments: Vec<(String, NumberProvider)>,
        add: bool,
    },
    /// `minecraft:enchant_with_levels` (
    /// `EnchantmentHelper.enchantItem` `): rolls the level cost,
    /// picks enchantments weighted from `options` (or the whole registry),
    /// and writes them the way `ItemStack.enchant` does.
    /// `include_additional_cost_component` reads the `ADDITIONAL_COST_COMPONENT_ALLOWED`
    /// context param — see
    /// `LootContext::additional_cost_component_allowed`.
    EnchantWithLevels {
        conditions: Vec<LootCondition>,
        levels: NumberProvider,
        options: Option<ItemSet>,
        include_additional_cost_component: bool,
    },
    /// `minecraft:set_item` (SetItemFunction): `transmuteCopy` — the same count and components, another item.
    SetItem { conditions: Vec<LootCondition>, item: mc_data::item::Item },
    /// `minecraft:set_custom_data` (SetCustomDataFunction): merges `tag` into the custom data
    /// (`CompoundTag.merge`); an empty result removes the component (`CustomData.update`).
    SetCustomData { conditions: Vec<LootCondition>, tag: mc_nbt::Compound },
    /// `minecraft:set_custom_model_data` (SetCustomModelDataFunction): each list is combined with
    /// the item's current one by its `ListOperation`.
    SetCustomModelData {
        conditions: Vec<LootCondition>,
        floats: Option<(Vec<NumberProvider>, ListOp)>,
        flags: Option<(Vec<bool>, ListOp)>,
        strings: Option<(Vec<String>, ListOp)>,
        colors: Option<(Vec<NumberProvider>, ListOp)>,
    },
    /// `minecraft:toggle_tooltips` (ToggleTooltips): each component's tooltip line is hidden (`false`)
    /// or shown (`true`).
    ToggleTooltips { conditions: Vec<LootCondition>, toggles: Vec<(String, bool)> },
    /// `minecraft:discard` (DiscardItem): the stack becomes empty.
    Discard { conditions: Vec<LootCondition> },
    /// `minecraft:set_book_cover` (SetBookCoverFunction): the title (with its filtered copy),
    /// author and generation that are given; the pages stay.
    SetBookCover {
        conditions: Vec<LootCondition>,
        title: Option<(String, Option<String>)>,
        author: Option<String>,
        generation: Option<i32>,
    },
    /// `minecraft:set_written_book_pages` (SetWrittenBookPagesFunction).
    SetWrittenBookPages { conditions: Vec<LootCondition>, pages: Vec<Text>, op: ListOp },
    /// `minecraft:set_writable_book_pages` (SetWritableBookPagesFunction), at most 100 pages.
    SetWritableBookPages { conditions: Vec<LootCondition>, pages: Vec<String>, op: ListOp },
    /// `minecraft:set_lore` (SetLoreFunction), at most 256 lines.
    SetLore { conditions: Vec<LootCondition>, lore: Vec<Text>, op: ListOp },
    /// `minecraft:set_attributes` (SetAttributesFunction): `replace` starts from no modifiers,
    /// otherwise the item's modifiers are kept and these are added.
    SetAttributes { conditions: Vec<LootCondition>, modifiers: Vec<AttributeSpec>, replace: bool },
    /// `minecraft:set_fireworks` (SetFireworksFunction): the explosions list and/or the flight duration.
    SetFireworks {
        conditions: Vec<LootCondition>,
        explosions: Option<(Vec<FireworkSpec>, ListOp)>,
        flight_duration: Option<i32>,
    },
    /// `minecraft:set_firework_explosion` (SetFireworkExplosionFunction): the given fields only.
    SetFireworkExplosion {
        conditions: Vec<LootCondition>,
        shape: Option<i32>,
        colors: Option<Vec<i32>>,
        fade_colors: Option<Vec<i32>>,
        trail: Option<bool>,
        twinkle: Option<bool>,
    },
    /// `minecraft:set_banner_pattern` (SetBannerPatternFunction): `(pattern id, dye color)` layers,
    /// appended to the current ones or replacing them.
    SetBannerPattern { conditions: Vec<LootCondition>, patterns: Vec<(i32, i32)>, append: bool },
    /// `minecraft:set_random_dyes` (SetRandomDyesFunction): `number_of_dyes` random dyes are mixed in.
    SetRandomDyes { conditions: Vec<LootCondition>, number_of_dyes: NumberProvider },
    /// `minecraft:set_random_potion` (SetRandomPotionFunction): a random potion from `options`
    /// (all potions when absent).
    SetRandomPotion { conditions: Vec<LootCondition>, options: Option<ItemSet> },
    /// `minecraft:sequence` (SequenceFunction): the functions in order.
    Sequence { conditions: Vec<LootCondition>, functions: Vec<LootFunction> },
    /// `minecraft:filtered` (FilteredFunction): `on_pass` when the stack matches `filter`, else `on_fail`.
    Filtered {
        conditions: Vec<LootCondition>,
        filter: ItemPredicate,
        on_pass: Option<Box<LootFunction>>,
        on_fail: Option<Box<LootFunction>>,
    },
    /// `minecraft:reference` (FunctionReference): the item modifier `name`, run in place.
    Reference { conditions: Vec<LootCondition>, name: String },
    /// `minecraft:copy_name` (CopyNameFunction): the source's custom name becomes the item's `custom_name`.
    CopyName { conditions: Vec<LootCondition>, source: NameSource },
    /// `minecraft:fill_player_head` (FillPlayerHeadFunction): a player head takes the profile of `entity`.
    FillPlayerHead { conditions: Vec<LootCondition>, entity: EntityRole },
    /// `minecraft:set_loot_table` (SetContainerLootTableFunction): the container's loot table and seed.
    SetContainerLootTable { conditions: Vec<LootCondition>, table: mc_protocol::Identifier, seed: i64 },
    /// `minecraft:copy_custom_data` (CopyCustomDataFunction): each operation copies what its source path
    /// selects from the context NBT into the item's custom data.
    CopyCustomData { conditions: Vec<LootCondition>, source: NbtSource, ops: Vec<CopyOp> },
    /// `minecraft:set_contents` (SetContainerContents): the stack's `component` takes the stacks the
    /// `entries` expand to.
    SetContents { conditions: Vec<LootCondition>, kind: ContainerKind, entries: Vec<Entry> },
    /// `minecraft:modify_contents` (ModifyContainerContents): every non-empty stack in the item's
    /// `component` goes through `modifier`.
    ModifyContents { conditions: Vec<LootCondition>, kind: ContainerKind, modifier: Box<LootFunction> },
}

/// `ContainerComponentManipulators`: the component the
/// `set_contents`/`modify_contents` operands write. Its CODEC is a `minecraft:data_component_type`
/// id that must name one of the three; anything else is vanilla's `"No items in component"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    /// `CONTAINER` — `minecraft:container` (`ItemContainerContents`).
    Container,
    /// `BUNDLE_CONTENTS` — `minecraft:bundle_contents` (`BundleContents`).
    BundleContents,
    /// `CHARGED_PROJECTILES` — `minecraft:charged_projectiles` (`ChargedProjectiles`).
    ChargedProjectiles,
}

/// `ApplyBonusCount.Formula`.
#[derive(Debug)]
pub enum BonusFormula {
    /// `minecraft:ore_drops` (OreDrops)
    OreDrops,
    /// `minecraft:uniform_bonus_count`
    UniformBonusCount { bonus_multiplier: i32 },
    /// `minecraft:binomial_with_bonus_count`
    BinomialWithBonusCount { extra_rounds: i32, probability: f32 },
}

/// The one-input operators of `UnaryProvider` (26.3 `ints/` and `floats/`). `FromInt`/`FromFloat`
/// change the mode: `from_float` (int context) reads a float input, `from_int` (float context) an
/// int input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Abs,
    Negate,
    Floor,
    Ceil,
    Round,
    Truncate,
    Sin,
    Cos,
    SquareRoot,
    FromInt,
    FromFloat,
}

/// The two-input operators of `BinaryProvider` (`left`/`right`) and `PowerProvider`
/// (`base`/`exponent`), 26.3 `ints/` and `floats/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Sub,
    Mod,
    FloorMod,
    FloorDiv,
    Pow,
}

/// The n-ary operators of `AggregateProvider` (`inputs`), 26.3 `ints/` and `floats/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateOp {
    Max,
    Min,
    Average,
}

/// `NumberProvider`. `score`/`storage` are
/// server-state-backed and intentionally unsupported (parse error).
#[derive(Debug, Clone)]
pub enum NumberProvider {
    /// Plain float (`constant`)
    Constant(f32),
    /// `{type:"uniform",min,max}` — `UniformGenerator`
    Uniform(Box<NumberProvider>, Box<NumberProvider>),
    /// `{type:"binomial",n,p}` — `BinomialDistributionGenerator`
    Binomial(Box<NumberProvider>, Box<NumberProvider>),
    /// `{type:"sum",summands}` — `SumGenerator`
    Sum(Vec<NumberProvider>),
    /// `{type:"enchantment_level",amount}` — `EnchantmentLevelProvider`
    EnchantmentLevel(LevelBasedValue),
    /// `{type:"div",left,right}` — `Quotient`
    Div(Box<NumberProvider>, Box<NumberProvider>),
    /// `{type:"mul",inputs}` — `Product`
    Prod(Vec<NumberProvider>),
    /// `{type:"conditional",condition,on_true,on_false}` — `ConditionalValue`
    /// `ConditionalProvider`.
    Conditional {
        condition: Box<LootCondition>,
        on_true: Box<NumberProvider>,
        on_false: Box<NumberProvider>,
    },
    /// `{type:"weighted_list",distribution:[{data,weight}]}` — `WeightedListValue`
    /// over `WeightedList.Entry`.
    WeightedList(Vec<(i32, NumberProvider)>),
    /// `{type:"number_dispatcher",cases:[{condition,value}],default}`
    /// `DispatcherProvider`: the first matching case wins.
    Dispatcher {
        cases: Vec<(LootCondition, NumberProvider)>,
        default: Option<Box<NumberProvider>>,
    },
    /// One-input 26.3 provider (`UnaryProvider`, `{type, input}`): `Absolute`, `Negate`, `Floor`,
    /// and the rest of `ints/` and `floats/`. The caller's int or float mode picks the arithmetic
    /// (`eval/arith.rs`).
    Unary(UnaryOp, Box<NumberProvider>),
    /// Two-input 26.3 provider (`BinaryProvider` `left`/`right`, `PowerProvider` `base`/`exponent`).
    Binary(BinaryOp, Box<NumberProvider>, Box<NumberProvider>),
    /// `AggregateProvider` over an `inputs` list: `Maximum`, `Minimum`, `Average`.
    Aggregate(AggregateOp, Vec<NumberProvider>),
    /// `Length`: the square root of the sum of squares of `inputs` (float only).
    Length(Vec<NumberProvider>),
    /// `minecraft:environment_attribute` (`EnvironmentAttributeProvider`): the level's value of the named
    /// environment attribute at the context's origin, read through [`crate::EnvironmentAttributeLookup`].
    EnvironmentAttribute(String),
}

/// `LevelBasedValue`.
#[derive(Debug, Clone)]
pub enum LevelBasedValue {
    Constant(f32),
    /// `{type:"linear",base,per_level_above_first}` → base + per*(level-1)
    Linear { base: f32, per_level_above_first: f32 },
    /// `{type:"clamped",value,min,max}`
    Clamped { value: Box<LevelBasedValue>, min: f32, max: f32 },
    /// `{type:"fraction",numerator,denominator}`
    Fraction { numerator: Box<LevelBasedValue>, denominator: Box<LevelBasedValue> },
    /// `{type:"levels_squared",added}` → level² + added
    LevelsSquared { added: f32 },
    /// `{type:"exponent",base,power}` → base(level) ^ power(level)
    Exponent { base: Box<LevelBasedValue>, power: Box<LevelBasedValue> },
    /// `{type:"lookup",values,fallback}` → values[level-1] else fallback
    Lookup { values: Vec<f32>, fallback: Box<LevelBasedValue> },
}

impl LevelBasedValue {
    /// `LevelBasedValue.calculate(int)`.
    pub fn calculate(&self, level: i32) -> f32 {
        match self {
            LevelBasedValue::Constant(v) => *v,
            LevelBasedValue::Linear { base, per_level_above_first } => {
                base + per_level_above_first * (level - 1) as f32
            }
            LevelBasedValue::Clamped { value, min, max } => {
                value.calculate(level).clamp(*min, *max)
            }
            LevelBasedValue::Fraction { numerator, denominator } => {
                let d = denominator.calculate(level);
                if d == 0.0 { 0.0 } else { numerator.calculate(level) / d }
            }
            LevelBasedValue::LevelsSquared { added } => (level * level) as f32 + added,
            LevelBasedValue::Exponent { base, power } => {
                base.calculate(level).powf(power.calculate(level))
            }
            LevelBasedValue::Lookup { values, fallback } => {
                // vanilla Lookup.calculate: `level <= values.size() ? get(level-1)`
                // — level ≤ 0 indexes values[-1] which throws; treat as fallback
                // for robustness (never hit in vanilla data).
                if level >= 1 && level as usize <= values.len() {
                    values[level as usize - 1]
                } else {
                    fallback.calculate(level)
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ParseError {}

type P<T> = Result<T, ParseError>;

fn err<T>(m: impl Into<String>) -> P<T> {
    Err(ParseError(m.into()))
}

fn req<'a>(o: &'a Value, k: &str) -> P<&'a Value> {
    o.get(k).ok_or_else(|| ParseError(format!("missing field `{k}`")))
}
fn req_str<'a>(o: &'a Value, k: &str) -> P<&'a str> {
    req(o, k)?
        .as_str()
        .ok_or_else(|| ParseError(format!("field `{k}` not a string")))
}
fn opt_str<'a>(o: &'a Value, k: &str) -> P<Option<&'a str>> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| ParseError(format!("field `{k}` not a string"))),
    }
}
fn req_f32(o: &Value, k: &str) -> P<f32> {
    req(o, k)?
        .as_f64()
        .map(|v| v as f32)
        .ok_or_else(|| ParseError(format!("field `{k}` not a number")))
}
fn req_i32(o: &Value, k: &str) -> P<i32> {
    req(o, k)?
        .as_i64()
        .map(|v| v as i32)
        .ok_or_else(|| ParseError(format!("field `{k}` not an integer")))
}
fn opt_i32(o: &Value, k: &str, default: i32) -> P<i32> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_i64()
            .map(|v| v as i32)
            .ok_or_else(|| ParseError(format!("field `{k}` not an integer"))),
    }
}
fn req_bool(o: &Value, k: &str) -> P<bool> {
    req(o, k)?
        .as_bool()
        .ok_or_else(|| ParseError(format!("field `{k}` not a bool")))
}
fn opt_bool(o: &Value, k: &str, default: bool) -> P<bool> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ParseError(format!("field `{k}` not a bool"))),
    }
}
fn req_arr<'a>(o: &'a Value, k: &str) -> P<&'a [Value]> {
    req(o, k)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| ParseError(format!("field `{k}` not an array")))
}
fn opt_list<'a>(o: &'a Value, k: &str) -> P<Vec<&'a Value>> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(v) => v
            .as_array()
            .map(|a| a.iter().collect())
            .ok_or_else(|| ParseError(format!("field `{k}` not an array"))),
    }
}

/// `LootTable.DIRECT_CODEC`.
pub fn parse_table(v: &Value) -> P<LootTable> {
    let pools = opt_list(v, "pools")?
        .into_iter()
        .map(parse_pool)
        .collect::<P<_>>()?;
    // `LootTable.DIRECT_CODEC` calls the table-level function list `modifier`
    // 26.3 dropped the plural `functions` key.
    let functions = opt_list_any(v, &["modifier", "functions"])?
        .into_iter()
        .map(parse_function)
        .collect::<P<_>>()?;
    Ok(LootTable {
        pools,
        functions,
        random_sequence: opt_str(v, "random_sequence")?.map(ns),
    })
}

fn parse_pool(v: &Value) -> P<LootPool> {
    Ok(LootPool {
        entries: opt_list(v, "entries")?
            .into_iter()
            .map(parse_entry)
            .collect::<P<_>>()?,
        conditions: parse_conditions_field(v)?,
        // `LootPool.CODEC`: `modifier`.
        functions: opt_list_any(v, &["modifier", "functions"])?
            .into_iter()
            .map(parse_function)
            .collect::<P<_>>()?,
        rolls: parse_number_provider(req(v, "rolls")?)?,
        bonus_rolls: match v.get("bonus_rolls") {
            None | Some(Value::Null) => NumberProvider::Constant(0.0),
            Some(b) => parse_number_provider(b)?,
        },
    })
}

/// `LootPoolEntryContainer.commonFields` / `LootItemConditionalFunction.commonFields`:
/// 26.3 takes one `condition` object (`LootItemCondition.CODEC.optionalFieldOf`); 26.2 took a `conditions` list (still read, so the
/// old fixtures in this crate's tests keep working).
fn parse_conditions_field(v: &Value) -> P<Vec<LootCondition>> {
    match v.get("condition") {
        None | Some(Value::Null) => opt_list(v, "conditions")?
            .into_iter()
            .map(parse_condition)
            .collect(),
        Some(c) => Ok(vec![parse_condition(c)?]),
    }
}

/// Common `LootPoolEntryContainer` fields: `condition` + composites' `children`.
fn common_conditions(v: &Value) -> P<Vec<LootCondition>> {
    parse_conditions_field(v)
}

/// `SlotSources.DIRECT_CODEC` (bootstrap ids `): a bare
/// registry id would be a `minecraft:slot_source` entry (none ship in 26.3), otherwise dispatch
/// on `type`. `GroupSlotSource` also has an inline list form.
pub fn parse_slot_source(v: &Value) -> P<SlotSource> {
    if let Some(id) = v.as_str() {
        return err(format!("slot_source registry reference `{}` is not embedded", ns(id)));
    }
    if let Some(list) = v.as_array() {
        return list.iter().map(parse_slot_source).collect::<P<Vec<_>>>().map(SlotSource::Group);
    }
    let source = |v: &Value| -> P<Box<SlotSource>> { Ok(Box::new(parse_slot_source(v)?)) };
    let ty = req_str(v, "type")?.trim_start_matches("minecraft:");
    match ty {
        "empty" => Ok(SlotSource::Empty),
        "group" => Ok(SlotSource::Group(
            opt_list_any(v, &["terms", "slots"])?
                .into_iter()
                .map(parse_slot_source)
                .collect::<P<Vec<_>>>()?,
        )),
        "filtered" => Ok(SlotSource::Filtered {
            source: source(req(v, "slot_source")?)?,
            filter: Box::new(parse_item_predicate(req(v, "item_filter")?)?),
        }),
        "limit_slots" => Ok(SlotSource::Limit {
            source: source(req(v, "slot_source")?)?,
            limit: req_i32(v, "limit")?,
        }),
        // `RangeSlotSource.MAP_CODEC`: `source` defaults to the
        // `container` argument (`CONTAINER_ARG`), whose only spelling is the bare key `container`.
        "slot_range" => {
            // `LootContextArg.createArgCodec`: the `EntityTarget` and
            // `BlockEntityTarget` names plus `container`. Other spellings
            // are not vanilla keys, so they fail to parse.
            let source = opt_str(v, "source")?.unwrap_or("container");
            match source {
                "container" | "this" | "attacker" | "direct_attacker" | "attacking_player" | "target_entity"
                | "interacting_entity" | "block_entity" => {}
                other => return err(format!("unknown slot_range source `{other}`")),
            }
            Ok(SlotSource::Range {
                source: source.to_string(),
                slots: req_str(v, "slots")?.to_string(),
            })
        }
        // `ContentsSlotSource.MAP_CODEC`: `component` is a
        // `ContainerComponentManipulators.CODEC` id, so only the three manipulated components parse.
        "contents" => Ok(SlotSource::Contents {
            source: source(req(v, "slot_source")?)?,
            component: items::container_kind(v)?,
        }),
        other => err(format!("unknown slot source `{other}`")),
    }
}

/// A list field whose 26.3 name (`modifier`) replaced the 26.2 one (`functions`).
fn opt_list_any<'a>(v: &'a Value, keys: &[&str]) -> P<Vec<&'a Value>> {
    for k in keys {
        if let Some(x) = v.get(*k) {
            if x.is_null() {
                continue;
            }
            if let Some(a) = x.as_array() {
                return Ok(a.iter().collect());
            }
            // 26.3: a single function object where 26.2 had a list
            // (`LootPool.modifier`, `LootPoolEntryContainer.modifier` are
            // `optionalFieldOf`, not `listOf`).
            return Ok(vec![x]);
        }
    }
    Ok(Vec::new())
}

/// `LootPoolSingletonContainer` fields.
fn singleton<T>(v: &Value, inner: T) -> P<Singleton<T>> {
    Ok(Singleton {
        weight: opt_i32(v, "weight", 1)?,
        quality: opt_i32(v, "quality", 0)?,
        conditions: common_conditions(v)?,
        functions: opt_list_any(v, &["modifier", "functions"])?
            .into_iter()
            .map(parse_function)
            .collect::<P<_>>()?,
        inner,
    })
}

/// `LootPoolEntries.CODEC` — dispatch on `type`.
fn parse_entry(v: &Value) -> P<Entry> {
    let ty = req_str(v, "type")?;
    match ty {
        "minecraft:item" | "item" => {
            let name = ns(req_str(v, "name")?);
            let item = mc_data::item::Item::from_name(&name);
            Ok(Entry::Item(singleton(v, ItemEntry { name, item })?))
        }
        "minecraft:empty" | "empty" => Ok(Entry::Empty(singleton(v, ())?)),
        "minecraft:dynamic" | "dynamic" => {
            Ok(Entry::Dynamic(singleton(v, ns(req_str(v, "name")?))?))
        }
        // 26.3 `TagEntry.MAP_CODEC` reads the holder set as `items`
        // 26.2 called the same field `name`.
        "minecraft:tag" | "tag" => Ok(Entry::Tag(singleton(
            v,
            TagEntryData {
                tag: strip_hash(ns(match opt_str(v, "items")? {
                    Some(set) => set,
                    None => req_str(v, "name")?,
                })),
                expand: opt_bool(v, "expand", false)?,
            },
        )?)),
        "minecraft:loot_table" | "loot_table" => {
            // `LootTable.LIST_CODEC.fieldOf("value")`:
            // a bare id, a list of ids, or an inline table.
            let value = req(v, "value")?;
            let inner = match value {
                Value::String(s) => NestedTable::Ref(ns(s)),
                Value::Array(a) => {
                    let mut list = Vec::new();
                    for e in a {
                        match e {
                            Value::String(s) => list.push(NestedTable::Ref(ns(s))),
                            other => list.push(NestedTable::Inline(Box::new(parse_table(other)?))),
                        }
                    }
                    NestedTable::List(list)
                }
                other => NestedTable::Inline(Box::new(parse_table(other)?)),
            };
            Ok(Entry::TableRef(singleton(v, NestedTableData { table: inner, expand: opt_bool(v, "expand", false)? })?))
        }
        // `SlotLoot`: a `SlotSource`; no vanilla 26.3 table uses it.
        "minecraft:slots" | "slots" => Ok(Entry::Slot(singleton(v, parse_slot_source(req(v, "slot_source")?)?)?)),
        "minecraft:alternatives" | "alternatives" => Ok(Entry::Alternatives {
            children: opt_list(v, "children")?
                .into_iter()
                .map(parse_entry)
                .collect::<P<_>>()?,
            conditions: common_conditions(v)?,
            functions: composite_functions(v)?,
        }),
        "minecraft:group" | "group" => Ok(Entry::Group {
            children: opt_list(v, "children")?
                .into_iter()
                .map(parse_entry)
                .collect::<P<_>>()?,
            conditions: common_conditions(v)?,
            functions: composite_functions(v)?,
        }),
        "minecraft:sequence" | "sequence" => Ok(Entry::Sequence {
            children: opt_list(v, "children")?
                .into_iter()
                .map(parse_entry)
                .collect::<P<_>>()?,
            conditions: common_conditions(v)?,
            functions: composite_functions(v)?,
        }),
        other => err(format!("unknown loot entry type `{other}`")),
    }
}

/// `LootPoolEntryContainer.commonFields` `modifier` of a composite entry (read under the same key
/// names as a singleton entry's functions).
fn composite_functions(v: &Value) -> P<Vec<LootFunction>> {
    opt_list_any(v, &["modifier", "functions"])?
        .into_iter()
        .map(parse_function)
        .collect::<P<_>>()
}

fn strip_hash(s: String) -> String {
    s.strip_prefix('#').map(str::to_owned).unwrap_or(s)
}

/// `IntRangePredicate.CODEC` / `FloatRangePredicate.CODEC` (`Codec.either(POINT, LINE)`): a provider (a number, a registry id, or an object with `type`)
/// is a `Point`; an object without `type` is a `Line` with optional `min`/`max`.
fn parse_range_predicate(v: &Value) -> P<RangePredicate> {
    let is_point = matches!(v, Value::Number(_) | Value::String(_)) || v.get("type").is_some();
    if is_point {
        return Ok(RangePredicate::Point(parse_number_provider(v)?));
    }
    let bound = |key: &str| match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(b) => parse_number_provider(b).map(Some),
    };
    Ok(RangePredicate::Line { min: bound("min")?, max: bound("max")? })
}

/// `LootItemCondition.DIRECT_CODEC` — dispatch on `condition`.
/// `LootItemCondition.CODEC`.
pub fn parse_condition(v: &Value) -> P<LootCondition> {
    // 26.3+ `LootItemCondition.CODEC` is a registry holder codec: a bare id
    // ("minecraft:tool/can_silk_touch" or a datapack predicate "mypack:foo")
    // references the `minecraft:predicate` registry at evaluation time.
    if let Some(id) = v.as_str() {
        return Ok(LootCondition::Reference(ns(id)));
    }
    let c = cond_type(v)?;
    match c {
        "minecraft:survives_explosion" | "survives_explosion" => Ok(LootCondition::SurvivesExplosion),
        "minecraft:match_tool" | "match_tool" => {
            let pred = match v.get("predicate") {
                None | Some(Value::Null) => None,
                Some(p) => Some(Box::new(parse_item_predicate(p)?)),
            };
            Ok(LootCondition::MatchTool(pred))
        }
        "minecraft:table_bonus" | "table_bonus" => {
            let chances = req_arr(v, "chances")?
                .iter()
                .map(|c| c.as_f64().map(|f| f as f32))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| ParseError("table_bonus `chances` not floats".into()))?;
            if chances.is_empty() {
                return err("table_bonus `chances` empty");
            }
            Ok(LootCondition::TableBonus {
                enchantment: ns(req_str(v, "enchantment")?),
                chances,
            })
        }
        "minecraft:random_chance" | "random_chance" => {
            Ok(LootCondition::RandomChance(parse_number_provider(req(v, "chance")?)?))
        }
        "minecraft:random_chance_with_enchanted_bonus" | "random_chance_with_enchanted_bonus" => {
            Ok(LootCondition::RandomChanceEnchantedBonus {
                unenchanted: req_f32(v, "unenchanted_chance")?,
                enchanted: parse_level_based_value(req(v, "enchanted_chance")?)?,
                enchantment: ns(req_str(v, "enchantment")?),
            })
        }
        "minecraft:block_state_property" | "block_state_property" => {
            Ok(LootCondition::BlockStateProperty {
                block: ns(req_str(v, "block")?),
                properties: parse_state_properties(v.get("properties"))?,
            })
        }
        // 26.3 replaced `block_state_property` with `match_block`: a `BlockPredicate`
        // (optional `blocks`
        // holder set, `state` predicates, `nbt`, component matchers).
        "minecraft:match_block" | "match_block" => Ok(LootCondition::MatchBlock(parse_block_predicate(
            v,
        )?)),
        // `IntValueCheck`/`FloatValueCheck` (registered at ).
        "minecraft:int_value_check" | "int_value_check" => Ok(LootCondition::IntValueCheck {
            value: parse_number_provider(req(v, "value")?)?,
            range: parse_range_predicate(req(v, "test")?)?,
        }),
        "minecraft:value_check" | "value_check" => Ok(LootCondition::IntValueCheck {
            value: parse_number_provider(req(v, "value")?)?,
            range: parse_range_predicate(
                v.get("range").or_else(|| v.get("test")).ok_or_else(|| ParseError("value_check missing `range`".into()))?,
            )?,
        }),
        "minecraft:float_value_check" | "float_value_check" => Ok(LootCondition::FloatValueCheck {
            value: parse_number_provider(req(v, "value")?)?,
            range: parse_range_predicate(req(v, "test")?)?,
        }),
        "minecraft:reference" | "reference" => {
            Ok(LootCondition::Reference(ns(req_str(v, "name")?)))
        }
        "minecraft:weather_check" | "weather_check" => Ok(LootCondition::WeatherCheck {
            raining: v.get("raining").and_then(Value::as_bool),
            thundering: v.get("thundering").and_then(Value::as_bool),
        }),
        "minecraft:time_check" | "time_check" => Ok(LootCondition::TimeCheck {
            value: parse_range_predicate(req(v, "value")?)?,
            period: v.get("period").and_then(Value::as_i64),
        }),
        "minecraft:entity_scores" | "entity_scores" => {
            let entity = parse_entity_target(req_str(v, "entity")?)?;
            let map = req(v, "scores")?
                .as_object()
                .ok_or_else(|| ParseError("entity_scores `scores` not an object".into()))?;
            let mut scores = Vec::with_capacity(map.len());
            for (obj, range_val) in map {
                scores.push((obj.clone(), parse_range_predicate(range_val)?));
            }
            Ok(LootCondition::EntityScores { entity, scores })
        }
        "minecraft:inverted" | "inverted" => Ok(LootCondition::Inverted(Box::new(
            parse_condition(req(v, "term")?)?,
        ))),
        "minecraft:any_of" | "any_of" => Ok(LootCondition::AnyOf(
            req_arr(v, "terms")?
                .iter()
                .map(parse_condition)
                .collect::<P<_>>()?,
        )),
        "minecraft:all_of" | "all_of" => Ok(LootCondition::AllOf(
            req_arr(v, "terms")?
                .iter()
                .map(parse_condition)
                .collect::<P<_>>()?,
        )),
        "minecraft:killed_by_player" | "killed_by_player" => Ok(LootCondition::KilledByPlayer),
        "minecraft:damage_source_properties" | "damage_source_properties" => {
            let predicate = match v.get("predicate") {
                None | Some(Value::Null) => None,
                Some(p) => Some(parse_damage_source_predicate(p)?),
            };
            Ok(LootCondition::DamageSourceProperties { predicate })
        }
        "minecraft:entity_properties" | "entity_properties" => {
            let target = parse_entity_target(req_str(v, "entity")?)?;
            let predicate = match v.get("predicate") {
                None | Some(Value::Null) => None,
                Some(p) => Some(parse_entity_predicate(p)?),
            };
            Ok(LootCondition::EntityProperties { entity: target, predicate })
        }
        "minecraft:location_check" | "location_check" => {
            let predicate = match v.get("predicate") {
                None | Some(Value::Null) => None,
                Some(p) => Some(parse_entity_location(p)?),
            };
            Ok(LootCondition::LocationCheck {
                predicate,
                offset: [
                    opt_i32(v, "offsetX", 0)?,
                    opt_i32(v, "offsetY", 0)?,
                    opt_i32(v, "offsetZ", 0)?,
                ],
            })
        }
        // Referenced context params we can never satisfy in a block-drop
        // context — vanilla would also evaluate them false/fail; we fail at
        // parse time so the mistake is loud, not silent.
        other => err(format!("unsupported loot condition `{other}`")),
    }
}

fn parse_entity_target(raw: &str) -> P<EntityTarget> {
    match raw {
        "this" => Ok(EntityTarget::This),
        "attacker" => Ok(EntityTarget::Attacker),
        "direct_attacker" => Ok(EntityTarget::DirectAttacker),
        "attacking_player" => Ok(EntityTarget::AttackingPlayer),
        "target_entity" => Ok(EntityTarget::TargetEntity),
        "interacting_entity" => Ok(EntityTarget::InteractingEntity),
        other => err(format!("unsupported entity target `{other}`")),
    }
}

thread_local! {
    /// Datapack-supplied `context_int_provider` / `context_float_provider`
    /// overrides active during `parse_table_with_providers`.
    static EXTRA_PROVIDERS: std::cell::RefCell<Option<rustc_hash::FxHashMap<String, Value>>> =
        const { std::cell::RefCell::new(None) };
    /// Cycle guard while recursively resolving referenced number providers.
    static RESOLVING_PROVIDERS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Parse a loot table with additional pack-defined `context_int_provider` /
/// `context_float_provider` documents overlaid over vanilla's embedded providers.
pub fn parse_table_with_providers(
    v: &Value,
    extra_providers: &rustc_hash::FxHashMap<String, Value>,
) -> P<LootTable> {
    if extra_providers.is_empty() {
        return parse_table(v);
    }
    struct Guard(Option<rustc_hash::FxHashMap<String, Value>>);
    impl Drop for Guard {
        fn drop(&mut self) {
            EXTRA_PROVIDERS.with(|cell| {
                *cell.borrow_mut() = self.0.take();
            });
        }
    }
    let prev = EXTRA_PROVIDERS.with(|cell| cell.borrow_mut().replace(extra_providers.clone()));
    let _guard = Guard(prev);
    parse_table(v)
}

/// A `minecraft:context_int_provider`/`context_float_provider` reference: the entry is parsed
/// in place, consulting pack-overlaid providers first and falling back to vanilla's embedded set.
fn provider_ref(id: &str) -> P<NumberProvider> {
    let full = ns(id);
    let json = EXTRA_PROVIDERS
        .with(|cell| cell.borrow().as_ref().and_then(|m| m.get(&full).cloned()))
        .or_else(|| provider_json(&full))
        .ok_or_else(|| ParseError(format!("unknown number provider reference `{full}`")))?;
    let depth = RESOLVING_PROVIDERS.with(|r| {
        let mut stack = r.borrow_mut();
        if stack.iter().any(|s| *s == full) {
            return Err(ParseError(format!("recursive number provider reference `{full}`")));
        }
        stack.push(full.clone());
        Ok(stack.len())
    })?;
    let out = parse_number_provider(&json);
    RESOLVING_PROVIDERS.with(|r| {
        r.borrow_mut().truncate(depth - 1);
    });
    out
}

/// The embedded `context_int_provider`/`context_float_provider` registries, keyed by full
/// resource name.
pub(crate) fn provider_json(id: &str) -> Option<serde_json::Value> {
    static MAP: std::sync::LazyLock<std::collections::HashMap<&'static str, serde_json::Value>> =
        std::sync::LazyLock::new(|| {
            let assets = crate::tables_data::context_providers();
            assets
                .context_int_providers
                .iter()
                .chain(assets.context_float_providers.iter())
                .filter_map(|(name, json)| serde_json::from_str(json).ok().map(|v| (*name, v)))
                .collect()
        });
    MAP.get(id).cloned()
}

/// The raw entry of one runtime registry by full name: the `context_float_provider` registry
/// when `float`, else `context_int_provider` (`Registries.CONTEXT_FLOAT_PROVIDER` /
/// `CONTEXT_INT_PROVIDER`). `None` when that registry has no such entry.
pub fn context_provider_json(float: bool, id: &str) -> Option<serde_json::Value> {
    let assets = crate::tables_data::context_providers();
    let table = if float {
        assets.context_float_providers
    } else {
        assets.context_int_providers
    };
    table.iter().find(|(name, _)| *name == id).and_then(|(_, json)| serde_json::from_str(json).ok())
}

/// The ids of the runtime `context_float_provider` (`float`) or `context_int_provider` registry, in table order.
pub fn context_provider_ids(float: bool) -> Vec<&'static str> {
    let assets = crate::tables_data::context_providers();
    let table = if float {
        assets.context_float_providers
    } else {
        assets.context_int_providers
    };
    table.iter().map(|(name, _)| *name).collect()
}

/// A `minecraft:item_modifier` reference (`LootItemFunctions.CODEC` holder id):
/// resolved at evaluation time via `LootContext.item_modifiers`.
pub(crate) fn modifier_ref(id: &str) -> P<LootFunction> {
    Ok(LootFunction::Reference {
        conditions: Vec::new(),
        name: ns(id),
    })
}

/// The dispatch key of a 26.3 condition/function/entry: `type` (26.3) or the
/// 26.2 `condition`/`function` keys, which the tests and the older fixtures use.
///
/// The 26.2 key wins when both are present: 26.2 files carry payload fields called `type`
/// (`set_loot_table`'s block-entity type, `set_stew_effect`'s effect entries), so a leftover
/// `type` must not shadow the dispatch key.
fn cond_type<'a>(v: &'a Value) -> P<&'a str> {
    opt_str(v, "condition")?.or(opt_str(v, "type")?).ok_or_else(|| ParseError("condition has no `type`".into()))
}

fn func_type<'a>(v: &'a Value) -> P<&'a str> {
    opt_str(v, "function")?.or(opt_str(v, "type")?).ok_or_else(|| ParseError("function has no `type`".into()))
}

/// `StatePropertiesPredicate` (optional `properties` map).
fn parse_state_properties(v: Option<&Value>) -> P<Vec<PropertyMatcher>> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let map = v
        .as_object()
        .ok_or_else(|| ParseError("`properties` not an object".into()))?;
    let mut out = Vec::new();
    for (k, val) in map {
        let value = match val {
            Value::String(s) => PropValue::Exact(s.clone()),
            Value::Object(o) => PropValue::Ranged {
                min: o.get("min").and_then(|v| v.as_str()).map(str::to_owned),
                max: o.get("max").and_then(|v| v.as_str()).map(str::to_owned),
            },
            _ => return err(format!("invalid property matcher value for `{k}`")),
        };
        out.push(PropertyMatcher { name: k.clone(), value });
    }
    Ok(out)
}

/// `MinMaxBounds.Ints`: int | {min?,max?}.
pub(crate) fn parse_int_bounds(v: &Value) -> P<Bounds<i32>> {
    match v {
        Value::Number(_) => {
            let n = v.as_i64().ok_or_else(|| ParseError("bounds not int".into()))? as i32;
            Ok(Bounds { min: Some(n), max: Some(n) })
        }
        Value::Object(o) => Ok(Bounds {
            min: o.get("min").and_then(|v| v.as_i64()).map(|v| v as i32),
            max: o.get("max").and_then(|v| v.as_i64()).map(|v| v as i32),
        }),
        _ => err("bounds not number/object"),
    }
}

/// `ComponentSerialization.CODEC` for loot functions (`set_name`, `set_lore`,
/// `written_book_content`): plain strings, `{"text": …}`, `{"translate": …}`,
/// styled objects, and component lists.
fn parse_text_component(v: &Value) -> P<Text> {
    let tag = mc_nbt::json_to_nbt(v);
    Text::from_nbt(&tag).map_err(|e| ParseError(format!("invalid text component in loot function: {e}")))
}

/// `HolderSet<Item>`-style field: `"id"`, `"#tag"`, or `["id","#tag",…]`.
fn parse_item_set(v: &Value) -> P<ItemSet> {
    match v {
        Value::String(s) => {
            if let Some(tag) = s.strip_prefix('#') {
                Ok(ItemSet::Tag(ns(tag)))
            } else {
                Ok(ItemSet::Names(vec![ns(s)]))
            }
        }
        Value::Array(a) => {
            let mut names = Vec::new();
            for e in a {
                let s = e
                    .as_str()
                    .ok_or_else(|| ParseError("holderset list entries must be strings".into()))?;
                if s.starts_with('#') {
                    return err("mixed tag+id holder list not supported");
                }
                names.push(ns(s));
            }
            Ok(ItemSet::Names(names))
        }
        _ => err("invalid holder set"),
    }
}

/// One `DataComponentMatchers.exact` entry: the JSON value a component's
/// persistent codec writes, matched for equality against the stack's effective
/// component (`DataComponentExactPredicate.test`).
/// The JSON is converted with `json_to_nbt` (`JsonOps.convertTo(NbtOps)`, the
/// same conversion vanilla applies when the codec runs over JSON) and decoded
/// here, so the expected value is the same `DataComponent` the wire stack
/// carries. Component kinds without a decoded arm here stay a parse error
/// vanilla's exact predicate compares typed values, and a guessed encoding
/// would fabricate matches.
pub(crate) fn parse_component_value(name: &str, v: &Value) -> P<DataComponent> {
    let tag = mc_nbt::json_to_nbt(v);
    component_value(name, &tag).ok_or_else(|| {
        ParseError(format!(
            "unsupported `components` exact-match value for `{}`",
            ns(name)
        ))
    })
}

/// The persistent component value of `name` (`ItemPredicate` exact matching and
/// the item's default components, which `items.json` stores as SNBT in the same
/// persistent shape).
pub(crate) fn component_value(name: &str, tag: &mc_nbt::Tag) -> Option<DataComponent> {
    use mc_nbt::Tag as T;
    let short = name.strip_prefix("minecraft:").unwrap_or(name);
    Some(match short {
        "max_stack_size" | "max_damage" | "damage" | "repair_cost" | "additional_trade_cost"
        | "ominous_bottle_amplifier" => DataComponent::Int(tag.as_f64()? as i32),
        "map_id" => DataComponent::MapId(tag.as_f64()? as i32),
        // `ItemEnchantments.CODEC` map: names → levels;
        // `enchantments` sits on every item's prototype, `stored_enchantments` on the book.
        "enchantments" | "stored_enchantments" => {
            let c = tag.as_compound()?;
            let mut list = Vec::with_capacity(c.len());
            for (k, lvl) in c.iter() {
                let id = mc_rules::enchant::active_registry().id_of(&ns(k))?;
                list.push((id, lvl.as_f64()? as i32));
            }
            DataComponent::Enchantments(list)
        }
        // `InstrumentComponent` (`goat_horn`'s prototype default):
        // a `minecraft:instrument` synced-registry id.
        "instrument" => DataComponent::Instrument(i32::from(mc_data::synced::entry_id(
            "minecraft:instrument",
            &ns(tag.as_str()?),
        )?)),
        // `PotionContents.CODEC`: `potion` holder as a
        // registry id, `custom_color` and `custom_name` optional. The potion items'
        // prototype carries the empty `{}`.
        "potion_contents" => {
            let c = tag.as_compound()?;
            if c.contains_key("custom_effects")
                && let Some(decoded) = crate::eval::decode_component(short, tag)
            {
                return Some(decoded);
            }
            let potion = match c.get("potion") {
                Some(mc_nbt::Tag::String(p)) => {
                    Some(i32::from(mc_data::registry::protocol_id("minecraft:potion", &ns(p))?))
                }
                Some(mc_nbt::Tag::Int(i)) => Some(*i),
                Some(_) => return None,
                None => None,
            };
            let custom_color = c.get("custom_color").and_then(|v| v.as_f64()).map(|v| v as i32);
            let custom_name = c.get("custom_name").and_then(|v| v.as_str()).map(str::to_owned);
            DataComponent::PotionContents(mc_protocol::item::PotionContents {
                potion,
                custom_color,
                custom_effects: Vec::new(),
                custom_name,
            })
        }
        "custom_data" => DataComponent::Nbt(tag.clone()),
        // `BlockItemStateProperties.CODEC`: a `{property: "value"}` map (the copper statues'
        // `{copper_golem_pose: "standing"}` default).
        "block_state" => {
            let c = tag.as_compound()?;
            let mut entries = Vec::with_capacity(c.len());
            for (k, v) in c.iter() {
                let T::String(val) = v else { return None };
                entries.push((k.to_string(), val.clone()));
            }
            DataComponent::BlockItemState(entries)
        }
        "minimum_attack_charge" | "potion_duration_scale" => {
            DataComponent::Float(tag.as_f64()? as f32)
        }
        "enchantment_glint_override" => DataComponent::Bool(tag.as_f64()? != 0.0),
        "unbreakable" | "creative_slot_lock" | "glider" => DataComponent::Unit,
        "custom_name" | "item_name" => DataComponent::Component(Box::new(text_component(tag)?)),
        // `BannerPatternLayers` (`banner_patterns`): a list of
        // `{pattern, color}` layers in order (`loom::banner_layers`'s reading).
        "banner_patterns" => {
            let list = tag.as_list()?;
            let mut layers = Vec::with_capacity(list.len());
            for e in list.iter() {
                let c = e.as_compound()?;
                let pattern = match c.get("pattern")? {
                    T::String(name) => {
                        // `banner_pattern` is a data-driven registry, absent from `registries.json`;
                        // its wire id is the synced-registry index (`synced_registries.json` order).
                        i32::from(mc_data::synced::entry_id("minecraft:banner_pattern", &ns(name))?)
                    }
                    T::Int(id) => *id,
                    _ => return None,
                };
                let color = match c.get("color")? {
                    T::String(name) => dye_color_id(name)?,
                    T::Int(id) => *id,
                    _ => return None,
                };
                layers.push((pattern, color));
            }
            DataComponent::BannerPatterns(layers)
        }
        _ => return crate::eval::decode_component(short, tag),
    })
}

/// `DyeColor` idMapper id for a serialized name (`DyeColor.CODEC` names).
fn dye_color_id(name: &str) -> Option<i32> {
    Some(match name {
        "white" => 0,
        "orange" => 1,
        "magenta" => 2,
        "light_blue" => 3,
        "yellow" => 4,
        "lime" => 5,
        "pink" => 6,
        "gray" => 7,
        "light_gray" => 8,
        "cyan" => 9,
        "purple" => 10,
        "blue" => 11,
        "brown" => 12,
        "green" => 13,
        "red" => 14,
        "black" => 15,
        _ => return None,
    })
}

/// `ComponentSerialization` text: plain string, list, or compound (`{"text": …}`,
/// `{"translate": …}`, styling fields, `extra`).
fn text_component(tag: &mc_nbt::Tag) -> Option<Text> {
    Text::from_nbt(tag).ok()
}

/// `EnchantmentsPredicate.codec` — list of `EnchantmentPredicate`.
fn parse_enchantment_preds(v: &Value) -> P<Vec<EnchantmentSubPredicate>> {
    let arr = v
        .as_array()
        .ok_or_else(|| ParseError("enchantments predicate not a list".into()))?;
    let mut out = Vec::new();
    for e in arr {
        let enchantments = match e.get("enchantments") {
            None | Some(Value::Null) => None,
            Some(s) => Some(parse_item_set(s)?),
        };
        let levels = match e.get("levels") {
            None | Some(Value::Null) => Bounds::any(),
            Some(l) => parse_int_bounds(l)?,
        };
        out.push(EnchantmentSubPredicate { enchantments, levels });
    }
    Ok(out)
}

/// `EntityPredicate.CODEC` — the 26.2 dispatched map over the
/// `ENTITY_SUB_PREDICATE_TYPE` registry (keys
/// in ). Vanilla entity loot tables exercise
/// `entity_type`, `flags`, `equipment`, `type_specific/<kind>`, `vehicle`,
/// `components`; `location`, `stepping_on`, `movement_affected_by`,
/// `passenger`, `targeted_entity` and `effects` parse too. Anything else
/// (`distance`, `movement`, `nbt`, `periodic_tick`, `team`, `slots`,
/// `entity_tags`, partial component `predicates`) errors.
pub fn parse_entity_predicate(v: &Value) -> P<EntityPredicate> {
    let obj = v
        .as_object()
        .ok_or_else(|| ParseError("entity predicate not an object".into()))?;
    let mut p = EntityPredicate {
        entity_type: None,
        distance: None,
        flags: Vec::new(),
        equipment: Vec::new(),
        type_specific: Vec::new(),
        vehicle: None,
        located: None,
        stepping_on: None,
        movement_affected_by: None,
        passenger: None,
        targeted_entity: None,
        effects: Vec::new(),
        components: Vec::new(),
    };
    for (k, val) in obj {
        let key = ns(k);
        if let Some(kind) = key.strip_prefix("minecraft:type_specific/") {
            // Per-kind dispatch keys.
            p.type_specific.push(parse_type_specific(kind, val)?);
            continue;
        }
        match key.as_str() {
            "minecraft:entity_type" => p.entity_type = Some(parse_item_set(val)?),
            "minecraft:distance" => p.distance = Some(parse_distance_predicate(val)?),
            "minecraft:flags" => {
                let m = val
                    .as_object()
                    .ok_or_else(|| ParseError("`flags` not an object".into()))?;
                for (fk, fv) in m {
                    let field = match fk.as_str() {
                        "is_on_ground" => FlagField::OnGround,
                        "is_on_fire" => FlagField::OnFire,
                        "is_sneaking" => FlagField::Sneaking,
                        "is_sprinting" => FlagField::Sprinting,
                        "is_swimming" => FlagField::Swimming,
                        "is_flying" => FlagField::Flying,
                        "is_baby" => FlagField::Baby,
                        "is_in_water" => FlagField::InWater,
                        "is_fall_flying" => FlagField::FallFlying,
                        other => return err(format!("unknown entity flag `{other}`")),
                    };
                    let b = fv
                        .as_bool()
                        .ok_or_else(|| ParseError("flag value not bool".into()))?;
                    p.flags.push((field, b));
                }
            }
            "minecraft:equipment" => {
                let m = val
                    .as_object()
                    .ok_or_else(|| ParseError("`equipment` not an object".into()))?;
                for (sk, sv) in m {
                    let slot = match sk.as_str() {
                        "head" => EquipSlot::Head,
                        "chest" => EquipSlot::Chest,
                        "legs" => EquipSlot::Legs,
                        "feet" => EquipSlot::Feet,
                        "body" => EquipSlot::Body,
                        "mainhand" => EquipSlot::Mainhand,
                        "offhand" => EquipSlot::Offhand,
                        other => return err(format!("unknown equipment slot `{other}`")),
                    };
                    p.equipment.push((slot, parse_item_predicate(sv)?));
                }
            }
            "minecraft:vehicle" => p.vehicle = Some(Box::new(parse_entity_predicate(val)?)),
            "minecraft:location" => p.located = Some(parse_entity_location(val)?),
            "minecraft:stepping_on" => p.stepping_on = Some(parse_entity_location(val)?),
            "minecraft:movement_affected_by" => {
                p.movement_affected_by = Some(parse_entity_location(val)?)
            }
            "minecraft:passenger" => p.passenger = Some(Box::new(parse_entity_predicate(val)?)),
            "minecraft:targeted_entity" => {
                p.targeted_entity = Some(Box::new(parse_entity_predicate(val)?))
            }
            "minecraft:effects" => {
                p.effects = parse_mob_effects_json(val)?;
            }
            "minecraft:components" => {
                // EntityExactDataComponentsPredicate: flat `{"<type>": <value>}`.
                let m = val
                    .as_object()
                    .ok_or_else(|| ParseError("`components` not an object".into()))?;
                for (ck, cv) in m {
                    p.components.push((ns(ck), cv.clone()));
                }
            }
            other => return err(format!("unsupported entity predicate field `{other}`")),
        }
    }
    Ok(p)
}

/// The body of a `minecraft:type_specific/<kind>` dispatch entry
fn parse_type_specific(kind: &str, v: &Value) -> P<TypeSpecificPredicate> {
    match kind {
        "cube_mob" => Ok(TypeSpecificPredicate::CubeMob {
            size: match v.get("size") {
                None | Some(Value::Null) => Bounds::any(),
                Some(s) => parse_int_bounds(s)?,
            },
        }),
        "raider" => Ok(TypeSpecificPredicate::Raider {
            has_raid: opt_bool(v, "has_raid", false)?,
            is_captain: opt_bool(v, "is_captain", false)?,
        }),
        "sheep" => Ok(TypeSpecificPredicate::Sheep {
            sheared: v.get("sheared").and_then(|v| v.as_bool()),
        }),
        // `FishingHookPredicate.CODEC`:
        // an optional `in_open_water` bool; an absent field matches any hook.
        "fishing_hook" => Ok(TypeSpecificPredicate::FishingHook {
            in_open_water: v.get("in_open_water").and_then(|v| v.as_bool()),
        }),
        // `LightningBoltPredicate.CODEC`.
        "lightning" => {
            let blocks_set_on_fire = match v.get("blocks_set_on_fire") {
                None | Some(Value::Null) => Bounds::any(),
                Some(b) => parse_int_bounds(b)?,
            };
            let entity_struck = match v.get("entity_struck") {
                None | Some(Value::Null) => None,
                Some(e) => Some(Box::new(parse_entity_predicate(e)?)),
            };
            let known = ["blocks_set_on_fire", "entity_struck"];
            for k in v.as_object().map(|o| o.keys()).into_iter().flatten() {
                if !known.contains(&k.as_str()) {
                    return err(format!("unsupported lightning field `{k}`"));
                }
            }
            Ok(TypeSpecificPredicate::LightningBolt { blocks_set_on_fire, entity_struck })
        }
        // `PlayerPredicate.CODEC`: only
        // `looking_at` is modelled (the spyglass criteria); the remaining
        // fields need player state the loot context does not carry and error
        // by name.
        "player" => {
            let looking_at = match v.get("looking_at") {
                None | Some(Value::Null) => None,
                Some(e) => Some(Box::new(parse_entity_predicate(e)?)),
            };
            for k in v.as_object().map(|o| o.keys()).into_iter().flatten() {
                if k != "looking_at" {
                    return err(format!("unsupported player predicate field `{k}`"));
                }
            }
            Ok(TypeSpecificPredicate::Player { looking_at })
        }
        other => err(format!("unsupported type_specific `{other}`")),
    }
}

/// `DamageSourcePredicate.CODEC` for `damage_source_properties`.
pub(crate) fn parse_damage_source_predicate(v: &Value) -> P<DamageSourcePredicate> {
    let obj = v
        .as_object()
        .ok_or_else(|| ParseError("damage source predicate not an object".into()))?;
    let mut tags = Vec::new();
    if let Some(list) = obj.get("tags") {
        for e in list
            .as_array()
            .ok_or_else(|| ParseError("`tags` not an array".into()))?
        {
            // TagPredicate.codec: {id: TagKey, expected: bool}
            tags.push(TagCheck {
                tag: strip_hash(ns(req_str(e, "id")?)),
                expected: req_bool(e, "expected")?,
            });
        }
    }
    let direct_entity = match obj.get("direct_entity") {
        None | Some(Value::Null) => None,
        Some(e) => Some(parse_entity_predicate(e)?),
    };
    let source_entity = match obj.get("source_entity") {
        None | Some(Value::Null) => None,
        Some(e) => Some(parse_entity_predicate(e)?),
    };
    let is_direct = obj.get("is_direct").and_then(|v| v.as_bool());
    for k in obj.keys() {
        match k.as_str() {
            "tags" | "direct_entity" | "source_entity" | "is_direct" => {}
            other => return err(format!("unsupported damage source field `{other}`")),
        }
    }
    Ok(DamageSourcePredicate { tags, direct_entity, source_entity, is_direct })
}

/// `DamagePredicate.CODEC`.
pub(crate) fn parse_damage_predicate(v: &Value) -> P<DamagePredicate> {
    let obj = v
        .as_object()
        .ok_or_else(|| ParseError("damage predicate not an object".into()))?;
    let out = DamagePredicate {
        dealt: parse_f64_bounds(obj.get("dealt"))?,
        taken: parse_f64_bounds(obj.get("taken"))?,
        source_entity: match obj.get("source_entity") {
            None | Some(Value::Null) => None,
            Some(e) => Some(parse_entity_predicate(e)?),
        },
        blocked: obj.get("blocked").and_then(Value::as_bool),
        damage_type: match obj.get("type") {
            None | Some(Value::Null) => None,
            Some(t) => Some(parse_damage_source_predicate(t)?),
        },
    };
    for k in obj.keys() {
        match k.as_str() {
            "dealt" | "taken" | "source_entity" | "blocked" | "type" => {}
            other => return err(format!("unsupported damage predicate field `{other}`")),
        }
    }
    Ok(out)
}

/// `LocationPredicate.CODEC` (the `DistanceTrigger.start_position` field).
pub(crate) fn parse_location_json(v: &Value) -> P<LocationPredicate> {
    parse_entity_location(v)
}

/// `LocationPredicate.CODEC`: shared by the
/// entity `location`/`stepping_on`/`movement_affected_by` sub-predicates
/// (a flat `LocationPredicate`) and
/// `location_check`'s `predicate` field.
/// `light`/`fluid`/`can_see_sky` parse-error: no vanilla advancement or loot
/// table carries them.
fn parse_entity_location(v: &Value) -> P<LocationPredicate> {
    let obj = v
        .as_object()
        .ok_or_else(|| ParseError("location predicate not an object".into()))?;
    let mut out = LocationPredicate {
        position: None,
        biomes: None,
        structures: None,
        dimension: None,
        smokey: None,
        block: None,
    };
    for (k, val) in obj {
        let key = ns(k);
        match key.as_str() {
            "minecraft:position" => {
                let po = val
                    .as_object()
                    .ok_or_else(|| ParseError("`position` not an object".into()))?;
                for pk in po.keys() {
                    if !matches!(pk.as_str(), "x" | "y" | "z") {
                        return err(format!("unsupported location position field `{pk}`"));
                    }
                }
                let pb = PositionBounds {
                    x: parse_f64_bounds(po.get("x"))?,
                    y: parse_f64_bounds(po.get("y"))?,
                    z: parse_f64_bounds(po.get("z"))?,
                };
                // `PositionPredicate.of`:
                // an all-ANY triple is no predicate at all.
                let any = |b: &Bounds<f64>| b.min.is_none() && b.max.is_none();
                if !(any(&pb.x) && any(&pb.y) && any(&pb.z)) {
                    out.position = Some(pb);
                }
            }
            "minecraft:biomes" => out.biomes = Some(parse_item_set(val)?),
            "minecraft:structures" => out.structures = Some(parse_item_set(val)?),
            "minecraft:dimension" => {
                out.dimension = Some(ns(val.as_str().ok_or_else(|| {
                    ParseError("`dimension` not a string".into())
                })?))
            }
            "minecraft:smokey" => {
                out.smokey = Some(val.as_bool().ok_or_else(|| {
                    ParseError("`smokey` not a bool".into())
                })?)
            }
            "minecraft:block" => out.block = Some(parse_block_predicate(val)?),
            other => return err(format!("unsupported location field `{other}`")),
        }
    }
    Ok(out)
}

/// `MinMaxBounds.Doubles`: number | {min?,max?}. Missing → `Bounds::any`.
pub fn parse_double_bounds_json(v: &Value) -> Result<Bounds<f64>, ParseError> {
    parse_f64_bounds(Some(v))
}

/// `MinMaxBounds.Doubles`: number | {min?,max?}. Missing → `Bounds::any`.
fn parse_f64_bounds(v: Option<&Value>) -> P<Bounds<f64>> {
    let Some(v) = v else { return Ok(Bounds::any()) };
    match v {
        Value::Null => Ok(Bounds::any()),
        Value::Number(n) => {
            let x = n.as_f64().ok_or_else(|| ParseError("bounds not number".into()))?;
            Ok(Bounds { min: Some(x), max: Some(x) })
        }
        Value::Object(o) => Ok(Bounds {
            min: o.get("min").and_then(|v| v.as_f64()),
            max: o.get("max").and_then(|v| v.as_f64()),
        }),
        _ => err("bounds not number/object"),
    }
}

/// `LocationPredicate` object itself (`blocks` holder-set + `state` matchers) —
/// shared by `location_check` and entity `location`/`stepping_on`/
/// `movement_affected_by`.
pub fn parse_block_predicate(b: &Value) -> P<BlockPredicate> {
    let bobj = b
        .as_object()
        .ok_or_else(|| ParseError("location `block` not an object".into()))?;
    if bobj.contains_key("nbt") {
        return err("location block `nbt` predicate unsupported");
    }
    Ok(BlockPredicate {
        blocks: match bobj.get("blocks") {
            None | Some(Value::Null) => None,
            Some(x) => Some(parse_item_set(x)?),
        },
        state: parse_state_properties(bobj.get("state"))?,
    })
}

/// `ItemModifier` (`LootItemFunctions.ROOT_CODEC`): one `item_modifier` file is one loot function.
pub fn parse_item_modifier(v: &Value) -> P<LootFunction> {
    parse_function(v)
}

/// `LootItemFunctions.ROOT_CODEC` — dispatch on `function`; each function
/// shares `conditions` from `LootItemConditionalFunction`.
fn parse_function(v: &Value) -> P<LootFunction> {
    if let Some(id) = v.as_str() {
        // a `minecraft:item_modifier` registry reference (26.3).
        return modifier_ref(id);
    }
    let f = func_type(v)?;
    // `LootItemConditionalFunction.commonFields`: one optional `condition`.
    let conditions = parse_conditions_field(v)?;
    match f {
        "minecraft:sequence" | "sequence" => {
            let list = req(v, "functions")?
                .as_array()
                .ok_or_else(|| ParseError("field `functions` not an array".into()))?;
            Ok(LootFunction::Sequence {
                conditions,
                functions: list.iter().map(parse_function).collect::<P<_>>()?,
            })
        }
        "minecraft:set_count" | "set_count" => Ok(LootFunction::SetCount {
            conditions,
            count: parse_number_provider(req(v, "count")?)?,
            add: opt_bool(v, "add", false)?,
        }),
        "minecraft:apply_bonus" | "apply_bonus" => {
            let formula = match req_str(v, "formula")? {
                "minecraft:ore_drops" | "ore_drops" => BonusFormula::OreDrops,
                "minecraft:uniform_bonus_count" | "uniform_bonus_count" => {
                    let p = req(v, "parameters")?;
                    BonusFormula::UniformBonusCount {
                        bonus_multiplier: req_i32(p, "bonusMultiplier")?,
                    }
                }
                "minecraft:binomial_with_bonus_count" | "binomial_with_bonus_count" => {
                    let p = req(v, "parameters")?;
                    BonusFormula::BinomialWithBonusCount {
                        extra_rounds: req_i32(p, "extra")?,
                        probability: req_f32(p, "probability")?,
                    }
                }
                other => return err(format!("unknown apply_bonus formula `{other}`")),
            };
            Ok(LootFunction::ApplyBonus {
                conditions,
                enchantment: ns(req_str(v, "enchantment")?),
                formula,
            })
        }
        "minecraft:explosion_decay" | "explosion_decay" => {
            Ok(LootFunction::ExplosionDecay { conditions })
        }
        "minecraft:limit_count" | "limit_count" => {
            // IntLimit.CODEC is a record over optional `min` and `max`
            // only, so a bare number is not a limit.
            let Value::Object(o) = req(v, "limit")? else {
                return err("`limit` not object");
            };
            let min = match o.get("min") {
                None | Some(Value::Null) => None,
                Some(m) => Some(parse_number_provider(m)?),
            };
            let max = match o.get("max") {
                None | Some(Value::Null) => None,
                Some(m) => Some(parse_number_provider(m)?),
            };
            Ok(LootFunction::LimitCount { conditions, min, max })
        }
        "minecraft:copy_components" | "copy_components" => {
            let source = opt_str(v, "source")?.unwrap_or("this");
            if source != "block_entity" {
                return err(format!("copy_components source `{source}` unsupported"));
            }
            Ok(LootFunction::CopyComponents {
                conditions,
                include: match v.get("include") {
                    None | Some(Value::Null) => None,
                    Some(l) => Some(
                        l.as_array()
                            .ok_or_else(|| ParseError("`include` not array".into()))?
                            .iter()
                            .map(|s| {
                                s.as_str()
                                    .map(ns)
                                    .ok_or_else(|| ParseError("`include` not strings".into()))
                            })
                            .collect::<P<Vec<_>>>()?,
                    ),
                },
                exclude: opt_list(v, "exclude")?
                    .into_iter()
                    .map(|s| {
                        s.as_str()
                            .map(ns)
                            .ok_or_else(|| ParseError("`exclude` not strings".into()))
                    })
                    .collect::<P<Vec<_>>>()?,
            })
        }
        "minecraft:copy_state" | "copy_state" => Ok(LootFunction::CopyState {
            conditions,
            block: ns(req_str(v, "block")?),
            properties: req_arr(v, "properties")?
                .iter()
                .map(|s| s.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| ParseError("copy_state `properties` not strings".into()))?,
        }),
        "minecraft:set_components" | "set_components" => {
            let comps = req(v, "components")?
                .as_object()
                .ok_or_else(|| ParseError("`components` not an object".into()))?;
            Ok(LootFunction::SetComponents {
                conditions,
                components: comps
                    .iter()
                    .map(|(k, v)| (ns(k), v.clone()))
                    .collect(),
            })
        }
        "minecraft:enchanted_count_increase" | "enchanted_count_increase" => {
            Ok(LootFunction::EnchantedCountIncrease {
                conditions,
                enchantment: ns(req_str(v, "enchantment")?),
                count: parse_number_provider(req(v, "count")?)?,
                limit: opt_i32(v, "limit", 0)?,
            })
        }
        "minecraft:furnace_smelt" | "furnace_smelt" => Ok(LootFunction::FurnaceSmelt {
            conditions,
            use_input_count: opt_bool(v, "use_input_count", true)?,
        }),
        "minecraft:set_potion" | "set_potion" => Ok(LootFunction::SetPotion {
            conditions,
            potion: ns(req_str(v, "id")?),
        }),
        "minecraft:set_ominous_bottle_amplifier" | "set_ominous_bottle_amplifier" => {
            Ok(LootFunction::SetOminousBottleAmplifier {
                conditions,
                amplifier: parse_number_provider(req(v, "amplifier")?)?,
            })
        }
        "minecraft:enchant_randomly" | "enchant_randomly" => {
            // `options` is a `HolderSet<Enchantment>`: a bare id, `#tag`, or
            // a list of ids.
            let options = match v.get("options") {
                None | Some(Value::Null) => None,
                Some(o) => Some(parse_item_set(o)?),
            };
            Ok(LootFunction::EnchantRandomly {
                conditions,
                options,
                only_compatible: opt_bool(v, "only_compatible", true)?,
                include_additional_cost_component: opt_bool(
                    v,
                    "include_additional_cost_component",
                    false,
                )?,
            })
        }
        // `SetItemDamageFunction.MAP_CODEC`.
        "minecraft:set_damage" | "set_damage" => Ok(LootFunction::SetDamage {
            conditions,
            damage: parse_number_provider(req(v, "damage")?)?,
            add: opt_bool(v, "add", false)?,
        }),
        // `EnchantWithLevelsFunction.MAP_CODEC`:
        // `levels` is required; `options` an optional `HolderSet<Enchantment>`
        // (a bare id, `#tag`, or a list) that the rolled enchantments come from;
        // `include_additional_cost_component` defaults to false.
        "minecraft:enchant_with_levels" | "enchant_with_levels" => {
            Ok(LootFunction::EnchantWithLevels {
                conditions,
                levels: parse_number_provider(req(v, "levels")?)?,
                options: match v.get("options") {
                    None | Some(Value::Null) => None,
                    Some(o) => Some(parse_item_set(o)?),
                },
                include_additional_cost_component: opt_bool(
                    v,
                    "include_additional_cost_component",
                    false,
                )?,
            })
        }
        // `SetNameFunction.MAP_CODEC`: an
        // optional `name` component, an optional `entity` resolution target
        // (needs a command source; vanilla resolves to a no-op without one)
        // and `target` (`custom_name` by default).
        "minecraft:set_name" | "set_name" => Ok(LootFunction::SetName {
            conditions,
            name: match v.get("name") {
                None | Some(Value::Null) => None,
                Some(n) => Some(parse_text_component(n)?),
            },
            item_name_target: match opt_str(v, "target")? {
                Some("item_name") => true,
                Some("custom_name") | None => false,
                Some(other) => return err(format!("unknown set_name target `{other}`")),
            },
        }),
        // `ExplorationMapFunction.MAP_CODEC`
        // with the codec defaults spelled out.
        "minecraft:exploration_map" | "exploration_map" => {
            Ok(LootFunction::ExplorationMapFn {
                conditions,
                spec: crate::trade::ExplorationMap {
                    destination: opt_str(v, "destination")?
                        .map(|d| ns(d.trim_start_matches('#')))
                        .unwrap_or_else(|| "minecraft:on_treasure_maps".to_string()),
                    decoration: opt_str(v, "decoration")?
                        .map(ns)
                        .unwrap_or_else(|| "minecraft:woodland_mansion".to_string()),
                    zoom: opt_i32(v, "zoom", 2)? as u8,
                    search_radius: opt_i32(v, "search_radius", 50)?,
                    skip_existing: opt_bool(v, "skip_existing_chunks", true)?,
                },
            })
        }
        // `SetInstrumentFunction.MAP_CODEC`:
        // `options` is a required `HolderSet<Instrument>`.
        "minecraft:set_instrument" | "set_instrument" => Ok(LootFunction::SetInstrument {
            conditions,
            options: parse_item_set(req(v, "options")?)?,
        }),
        // `SetEnchantmentsFunction.MAP_CODEC`:
        // `enchantments` is a map of enchantment id → level provider;
        // `add` defaults to false (replace).
        "minecraft:set_enchantments" | "set_enchantments" => {
            let mut enchantments = Vec::new();
            if let Some(map) = v.get("enchantments") {
                let obj = map
                    .as_object()
                    .ok_or_else(|| ParseError("set_enchantments `enchantments` not an object".into()))?;
                for (name, provider) in obj {
                    enchantments.push((ns(name), parse_number_provider(provider)?));
                }
            }
            Ok(LootFunction::SetEnchantments {
                conditions,
                enchantments,
                add: opt_bool(v, "add", false)?,
            })
        }
        // `SetStewEffectFunction.MAP_CODEC`: `effects`
        // is optional; each entry is a mob effect `type` with its `duration`.
        "minecraft:set_stew_effect" | "set_stew_effect" => {
            let mut effects = Vec::new();
            if let Some(list) = v.get("effects").and_then(|e| e.as_array()) {
                for e in list {
                    effects.push(StewEffect {
                        effect: ns(req_str(e, "type")?),
                        duration: parse_number_provider(req(e, "duration")?)?,
                    });
                }
            }
            Ok(LootFunction::SetStewEffect { conditions, effects })
        }
        other => match items::parse(other, v, conditions) {
            Some(parsed) => parsed,
            None => err(format!("unsupported loot function `{other}`")),
        },
    }
}

/// `UnaryProvider` (`{type, input}`): one operand under `input`.
fn parse_unary(op: UnaryOp, v: &Value) -> P<NumberProvider> {
    Ok(NumberProvider::Unary(op, Box::new(parse_number_provider(req(v, "input")?)?)))
}

/// `BinaryProvider` (`left`/`right`) and `PowerProvider`
/// (`base`/`exponent`): two operands under the named keys.
fn parse_binary(op: BinaryOp, v: &Value, left: &str, right: &str) -> P<NumberProvider> {
    Ok(NumberProvider::Binary(
        op,
        Box::new(parse_number_provider(req(v, left)?)?),
        Box::new(parse_number_provider(req(v, right)?)?),
    ))
}

/// `AggregateProvider` (`inputs`): a list under `inputs`.
fn parse_inputs(v: &Value) -> P<Vec<NumberProvider>> {
    req(v, "inputs")?
        .as_array()
        .ok_or_else(|| ParseError("aggregate `inputs` not a list".into()))?
        .iter()
        .map(parse_number_provider)
        .collect::<P<Vec<_>>>()
}

/// `NumberProviders.CODEC`: float | {type:…}.
fn parse_number_provider(v: &Value) -> P<NumberProvider> {
    match v {
        Value::Number(n) => Ok(NumberProvider::Constant(n.as_f64().unwrap_or(0.0) as f32)),
        // 26.3 `ContextIntProviders.CODEC`/`ContextFloatProviders.CODEC` are holder codecs
        // a bare id names an entry of the
        // `minecraft:context_int_provider`/`context_float_provider` registry
        Value::String(id) => provider_ref(id),
        Value::Object(_o) => {
            let ty = req_str(v, "type")?;
            match ty {
                "minecraft:constant" | "constant" => Ok(NumberProvider::Constant(req_f32(v, "value")?)),
                "minecraft:uniform" | "uniform" => Ok(NumberProvider::Uniform(
                    Box::new(parse_number_provider(req(v, "min")?)?),
                    Box::new(parse_number_provider(req(v, "max")?)?),
                )),
                "minecraft:binomial" | "binomial" => Ok(NumberProvider::Binomial(
                    Box::new(parse_number_provider(req(v, "n")?)?),
                    Box::new(parse_number_provider(req(v, "p")?)?),
                )),
                // `SumGenerator`. 26.3 spells it `{type:"add", inputs:[…]}` (`ContextIntProviders.add`); 26.2's `{type:"sum", summands:[…]}` is kept.
                "minecraft:sum" | "sum" => Ok(NumberProvider::Sum(
                    req(v, "summands")?
                        .as_array()
                        .ok_or_else(|| ParseError("sum `summands` not a list".into()))?
                        .iter()
                        .map(parse_number_provider)
                        .collect::<P<Vec<_>>>()?,
                )),
                "minecraft:add" | "add" => Ok(NumberProvider::Sum(
                    req(v, "inputs")?
                        .as_array()
                        .ok_or_else(|| ParseError("add `inputs` not a list".into()))?
                        .iter()
                        .map(parse_number_provider)
                        .collect::<P<Vec<_>>>()?,
                )),
                // `BinaryProvider` shapes (left/right operands).
                "minecraft:div" | "div" => Ok(NumberProvider::Div(
                    Box::new(parse_number_provider(req(v, "left")?)?),
                    Box::new(parse_number_provider(req(v, "right")?)?),
                )),
                // 26.3 `UnaryProvider` operators (`ints/`, `floats/`).
                "minecraft:abs" | "abs" => parse_unary(UnaryOp::Abs, v),
                "minecraft:negate" | "negate" => parse_unary(UnaryOp::Negate, v),
                "minecraft:floor" | "floor" => parse_unary(UnaryOp::Floor, v),
                "minecraft:ceil" | "ceil" => parse_unary(UnaryOp::Ceil, v),
                "minecraft:round" | "round" => parse_unary(UnaryOp::Round, v),
                "minecraft:truncate" | "truncate" => parse_unary(UnaryOp::Truncate, v),
                "minecraft:sin" | "sin" => parse_unary(UnaryOp::Sin, v),
                "minecraft:cos" | "cos" => parse_unary(UnaryOp::Cos, v),
                "minecraft:sqrt" | "sqrt" => parse_unary(UnaryOp::SquareRoot, v),
                "minecraft:from_int" | "from_int" => parse_unary(UnaryOp::FromInt, v),
                "minecraft:from_float" | "from_float" => parse_unary(UnaryOp::FromFloat, v),
                // 26.3 `BinaryProvider` operators (`left`/`right`) and `PowerProvider` (`base`/`exponent`).
                "minecraft:sub" | "sub" => parse_binary(BinaryOp::Sub, v, "left", "right"),
                "minecraft:mod" | "mod" => parse_binary(BinaryOp::Mod, v, "left", "right"),
                "minecraft:floor_mod" | "floor_mod" => parse_binary(BinaryOp::FloorMod, v, "left", "right"),
                "minecraft:floor_div" | "floor_div" => parse_binary(BinaryOp::FloorDiv, v, "left", "right"),
                "minecraft:pow" | "pow" => parse_binary(BinaryOp::Pow, v, "base", "exponent"),
                // 26.3 `AggregateProvider` operators (`inputs`).
                "minecraft:max" | "max" => Ok(NumberProvider::Aggregate(AggregateOp::Max, parse_inputs(v)?)),
                "minecraft:min" | "min" => Ok(NumberProvider::Aggregate(AggregateOp::Min, parse_inputs(v)?)),
                "minecraft:avg" | "avg" => Ok(NumberProvider::Aggregate(AggregateOp::Average, parse_inputs(v)?)),
                "minecraft:length" | "length" => Ok(NumberProvider::Length(parse_inputs(v)?)),
                "minecraft:mul" | "mul" => Ok(NumberProvider::Prod(
                    req(v, "inputs")?
                        .as_array()
                        .ok_or_else(|| ParseError("mul `inputs` not a list".into()))?
                        .iter()
                        .map(parse_number_provider)
                        .collect::<P<Vec<_>>>()?,
                )),
                // `ConditionalValue`/`ConditionalProvider`: a predicate
                // picks one of two providers.
                "minecraft:conditional" | "conditional" => Ok(NumberProvider::Conditional {
                    condition: Box::new(parse_condition(req(v, "condition")?)?),
                    on_true: Box::new(parse_number_provider(req(v, "on_true")?)?),
                    on_false: Box::new(parse_number_provider(req(v, "on_false")?)?),
                }),
                // `{type:"number_dispatcher",cases,default}`.
                "minecraft:number_dispatcher" | "number_dispatcher" => {
                    let mut cases = Vec::new();
                    for c in opt_list(v, "cases")? {
                        cases.push((
                            parse_condition(req(c, "condition")?)?,
                            parse_number_provider(req(c, "value")?)?,
                        ));
                    }
                    Ok(NumberProvider::Dispatcher {
                        cases,
                        default: match v.get("default") {
                            None | Some(Value::Null) => None,
                            Some(d) => Some(Box::new(parse_number_provider(d)?)),
                        },
                    })
                }
                // `{type:"weighted_list",distribution:[{data,weight}]}` (`WeightedListValue`).
                "minecraft:weighted_list" | "weighted_list" => {
                    let mut entries = Vec::new();
                    for e in opt_list(v, "distribution")? {
                        entries.push((opt_i32(e, "weight", 1)?, parse_number_provider(req(e, "data")?)?));
                    }
                    if entries.is_empty() {
                        return err("weighted_list `distribution` empty");
                    }
                    Ok(NumberProvider::WeightedList(entries))
                }
                // `EnvironmentAttributeValue`: `attribute` is an `EnvironmentAttributes.CODEC`
                // key, i.e. a `minecraft:environment_attribute` registry entry. Its value is read from the
                // level through [`EnvironmentAttributeLookup`](crate::EnvironmentAttributeLookup).
                "minecraft:environment_attribute" | "environment_attribute" => {
                    let name = ns(req_str(v, "attribute")?);
                    if mc_data::registry::protocol_id("minecraft:environment_attribute", &name).is_none() {
                        return err(format!("unknown environment attribute `{name}`"));
                    }
                    Ok(NumberProvider::EnvironmentAttribute(name))
                }
                // Server-state providers `score` (scoreboard) and `storage` (command storage) still read
                // state this crate does not hold.
                "minecraft:score" | "score" | "minecraft:storage" | "storage" => {
                    err(format!("number provider `{ty}` is not modelled"))
                }
                "minecraft:enchantment_level" | "enchantment_level" => {
                    Ok(NumberProvider::EnchantmentLevel(parse_level_based_value(
                        req(v, "amount")?,
                    )?))
                }
                other => err(format!("unsupported number provider `{other}`")),
            }
        }
        _ => err("number provider must be number or object"),
    }
}

/// `NumberProviders.CODEC` parse for callers outside the loot-table pipeline
/// (trade generation: `max_uses`/`xp`/`levels`/`number_of_dyes`).
pub fn parse_number_provider_pub(v: &Value) -> Result<NumberProvider, ParseError> {
    parse_number_provider(v)
}

/// `LevelBasedValue.CODEC`: float | {type:…} dispatch on the
/// ENCHANTMENT_LEVEL_BASED_VALUE_TYPE registry.
fn parse_level_based_value(v: &Value) -> P<LevelBasedValue> {
    match v {
        Value::Number(n) => Ok(LevelBasedValue::Constant(n.as_f64().unwrap_or(0.0) as f32)),
        Value::Object(_o) => {
            let ty = req_str(v, "type")?;
            match ty {
                "minecraft:linear" | "linear" => Ok(LevelBasedValue::Linear {
                    base: req_f32(v, "base")?,
                    per_level_above_first: req_f32(v, "per_level_above_first")?,
                }),
                "minecraft:clamped" | "clamped" => Ok(LevelBasedValue::Clamped {
                    value: Box::new(parse_level_based_value(req(v, "value")?)?),
                    min: req_f32(v, "min")?,
                    max: req_f32(v, "max")?,
                }),
                "minecraft:fraction" | "fraction" => Ok(LevelBasedValue::Fraction {
                    numerator: Box::new(parse_level_based_value(req(v, "numerator")?)?),
                    denominator: Box::new(parse_level_based_value(req(v, "denominator")?)?),
                }),
                "minecraft:levels_squared" | "levels_squared" => {
                    Ok(LevelBasedValue::LevelsSquared { added: req_f32(v, "added")? })
                }
                "minecraft:exponent" | "exponent" => Ok(LevelBasedValue::Exponent {
                    base: Box::new(parse_level_based_value(req(v, "base")?)?),
                    power: Box::new(parse_level_based_value(req(v, "power")?)?),
                }),
                "minecraft:lookup" | "lookup" => Ok(LevelBasedValue::Lookup {
                    values: req_arr(v, "values")?
                        .iter()
                        .map(|x| x.as_f64().map(|f| f as f32))
                        .collect::<Option<Vec<_>>>()
                        .ok_or_else(|| ParseError("lookup `values` not floats".into()))?,
                    fallback: Box::new(parse_level_based_value(req(v, "fallback")?)?),
                }),
                // `constant` appears inside typed objects only via the float
                // shorthand; a `{type:"constant"}` object is also legal.
                "minecraft:constant" | "constant" => Ok(LevelBasedValue::Constant(req_f32(v, "value")?)),
                other => err(format!("unsupported level-based value `{other}`")),
            }
        }
        _ => err("level-based value must be number or object"),
    }
}
