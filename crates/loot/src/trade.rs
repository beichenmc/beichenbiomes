//! `VillagerTrade` / `TradeSet` / `TradeCost` — the 26.1 data-driven trade
//! registries, and the offer-generation pipeline a villager's profession
//! level feeds (`AbstractVillager.addOffersFromTradeSet`).
//!
//! Data: `data/minecraft/villager_trade/**`, `data/minecraft/trade_set/**`, and
//! `tags/villager_trade/**`, loaded at runtime from the user's extracted
//! `vanilla-data/` directory.
//!
//! Behaviour ports:
//! - `VillagerTrade.getOffer`: merchant
//!   predicate → `gives` template → `given_item_modifiers` pipeline (an empty
//!   stack at any step drops the offer) → `additional_trade_cost` consumption
//! `double_trade_price_enchantments` → `wants`/`additional_wants` cost
//!   (`TradeCost.toItemCost`).
//! - `AbstractVillager.addOffersFromTradeSet`
//!   + `addOffersFromItemListings[WithoutDuplicates]`.
//! - Loot functions used by the trade corpus: `discard`, `filtered`,
//!   `enchant_randomly`, `enchant_with_levels` (`EnchantmentHelper
//! .enchantItem`/`selectEnchantment`/`getAvailableEnchantmentResults`), `set_random_dyes`
//!   (`SetRandomDyesFunction` + `DyedItemColor.applyDyes`), `set_potion`, `set_random_potion`,
//!   `set_stew_effect`.
//! - `exploration_map`/`set_name` (cartographer explorer maps): the structure search
//!   and the map are the server's ([`ExplorerMaps`]). With no structure found the stack is
//!   returned unchanged, as `ExplorationMapFunction.run` does; the `filtered` modifier after
//!   it then discards that empty map, so the offer is dropped.

use std::collections::HashMap;
use std::sync::LazyLock;

use mc_data::item::Item;
use mc_protocol::item::{
    DataComponent, DataComponentExactPredicate, ItemCost, ItemStack, MerchantOffer, MerchantOffers,
    PotionContents,
};

use crate::eval::{number_get_int, LootRng};
use crate::model::NumberProvider;
use crate::tables_data;

/// The stew write shared by the trade modifier and the block-loot function
/// (`SetStewEffectFunction.run`):
/// `SuspiciousStewEffects.withEffectAdded` on a fresh stew is one
/// `(effect, duration)` entry. It is written as the typed
/// `DataComponent::SuspiciousStewEffects` (plain registry id, duration),
/// the same variant the wire decoder produces, so it persists and is recognised.
pub(crate) fn set_stew_effect(stack: &mut ItemStack, effect: &str, duration: i32) -> Option<()> {
    let id = mc_data::registry::protocol_id("minecraft:mob_effect", effect)?;
    crate::eval::set_component(
        stack,
        "suspicious_stew_effects",
        DataComponent::SuspiciousStewEffects(vec![(id as i32, duration)]),
    );
    Some(())
}

// ---------------------------------------------------------------------------
// Registry model
// ---------------------------------------------------------------------------

/// `TradeCost` — one side of a trade.
#[derive(Debug, Clone)]
pub struct TradeCostDef {
    pub item: Item,
    pub count: NumberProvider,
    /// `TradeCost.components`: the exact component
    /// predicate the bought stack must carry.
    pub components: DataComponentExactPredicate,
}

impl TradeCostDef {
    /// `TradeCost.toItemCost` — `clamp(count + additionalCost, 0, maxStack)`.
    fn to_item_cost(
        &self,
        additional_cost: i32,
        rng: &mut impl LootRng,
    ) -> ItemCost {
        let base = number_get_int(&self.count, 0, rng);
        let count = (base + additional_cost).clamp(0, self.item.max_stack_size() as i32);
        ItemCost { item: self.item, count, components: self.components.clone() }
    }
}

/// One `given_item_modifiers` entry — the trade-relevant loot functions.
#[derive(Debug, Clone)]
pub enum TradeModifier {
    /// `minecraft:discard` — the result becomes empty (offer dropped).
    Discard,
    /// `minecraft:filtered` — `{items, predicates}` gate, then `on_fail`
    /// (the corpus only uses `on_fail: discard`).
    Filtered {
        items: Vec<Item>,
        /// `predicates: {"<component>": …}` — the corpus only uses the
        /// "component present" form (`{}` / `[{}]`).
        components: Vec<String>,
        on_fail: Option<Box<TradeModifier>>,
    },
    /// `minecraft:enchant_randomly`.
    EnchantRandomly {
        options: Option<Vec<String>>,
        only_compatible: bool,
        include_additional_cost_component: bool,
    },
    /// `minecraft:enchant_with_levels`.
    EnchantWithLevels {
        levels: NumberProvider,
        options: Option<Vec<String>>,
        include_additional_cost_component: bool,
    },
    /// `minecraft:set_random_dyes`.
    SetRandomDyes { number_of_dyes: NumberProvider },
    /// `minecraft:set_potion` — `id` is a plain `minecraft:potion` entry.
    SetPotion { potion: String },
    /// `minecraft:set_random_potion` — `options` is a `minecraft:potion` tag.
    SetRandomPotion { options: Option<String> },
    /// `minecraft:set_stew_effect` — one random `(effect, duration)` entry.
    SetStewEffect { effects: Vec<(String, i32)> },
    /// `minecraft:exploration_map` (`ExplorationMapFunction`), resolved by [`ExplorerMaps`].
    ExplorationMap(ExplorationMap),
    /// `minecraft:set_name` on `item_name` (`SetNameFunction`): a translatable name key.
    SetName { key: String },
}

/// The arguments of `minecraft:exploration_map`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplorationMap {
    /// `destination`: a `minecraft:worldgen/structure` tag, e.g. `minecraft:on_jungle_explorer_maps`.
    pub destination: String,
    /// `decoration`: the map icon type, e.g. `minecraft:jungle_temple`.
    pub decoration: String,
    /// `zoom`: the map scale (`MapItem.create`'s scale).
    pub zoom: u8,
    /// `search_radius`: in chunks (`ServerLevel.findNearestMapStructure`).
    pub search_radius: i32,
    /// `skip_existing_chunks`: a structure already handed to a map is not found again.
    pub skip_existing: bool,
}

/// The world half of `minecraft:exploration_map` (`ExplorationMapFunction.run`): find the nearest structure of `spec.destination` from
/// the trader, make its map and return it. `None` when no structure is found; vanilla then
/// returns the stack it was given.
pub trait ExplorerMaps {
    /// `ExplorationMapFunction.run`: 26.3 checks only
    /// `isEmpty()`, not `is(Items.MAP)` as 26.2 did ( in the 26.2 source),
    /// and writes `MAP_ID` onto whatever stack it was given — which is why the villager trades
    /// hand out `minecraft:<structure>_map` items instead of `minecraft:filled_map`
    /// (`data/minecraft/villager_trade/cartographer/2/*.json`, `gives.id`).
    fn explorer_map(&mut self, spec: &ExplorationMap, item: Item) -> Option<ItemStack>;
}

/// The explorer context of a trade drawn with no `ORIGIN` (vanilla `LootContextParams.ORIGIN`
/// absent): `ExplorationMapFunction.run` searches nothing and returns the stack it was given.
/// Used by the wandering trader, whose `wandering_trader/*` sets carry no explorer maps.
pub struct NoOrigin;

impl ExplorerMaps for NoOrigin {
    fn explorer_map(&mut self, _spec: &ExplorationMap, _item: Item) -> Option<ItemStack> {
        None
    }
}

/// One `minecraft:villager_trade` entry.
pub struct TradeDef {
    pub wants: TradeCostDef,
    pub additional_wants: Option<TradeCostDef>,
    pub gives_item: Item,
    pub gives_count: i32,
    pub modifiers: Vec<TradeModifier>,
    pub max_uses: NumberProvider,
    pub xp: NumberProvider,
    pub reputation_discount: NumberProvider,
    /// `merchant_predicate` → the `minecraft:villager/variant` values the
    /// trade is limited to (cartographer banners/explorer maps). `None` =
    /// every villager.
    pub variants: Option<Vec<String>>,
    /// `double_trade_price_enchantments` — enchantment tag; a result carrying
    /// one of these doubles the additional emerald cost.
    pub double_trade_price: Option<Vec<String>>,
}

/// One `minecraft:trade_set` entry.
pub struct TradeSetDef {
    pub amount: NumberProvider,
    pub tag: String,
    pub allow_duplicates: bool,
    /// `TradeSet.randomSequence()`: the named
    /// `RandomSequences` key the loot context draws from instead of the
    /// level's random.
    pub random_sequence: Option<String>,
}

/// The parsed `villager_trade` + `trade_set` + tag registries.
pub struct TradeRegistry {
    trades: HashMap<String, TradeDef>,
    sets: HashMap<String, TradeSetDef>,
    tags: HashMap<String, Vec<String>>,
}

static REGISTRY: LazyLock<Result<TradeRegistry, String>> = LazyLock::new(TradeRegistry::parse);

/// The vanilla trade registries (parsed once).
pub fn registry() -> Option<&'static TradeRegistry> {
    REGISTRY.as_ref().ok()
}

/// The parse error when [`registry`] failed (diagnostic aid).
pub fn registry_error() -> Option<&'static str> {
    REGISTRY.as_ref().err().map(|s| s.as_str())
}

/// Diagnostics: the `enchantable` component value a stack resolves to
/// (trade tests / harness dumps).
pub fn debug_enchantable(stack: &ItemStack) -> Option<i32> {
    enchantable(stack)
}

/// Diagnostics: a registry tag's entry names.
pub fn debug_tag_entries(registry: &str, tag: &str) -> Option<Vec<String>> {
    tag_entries(registry, tag)
}

/// Diagnostics: an enchantment's parsed payload subset
/// (`(max_level, weight, primary_ref)`).
pub fn debug_enchant_info(name: &str) -> Option<(i32, i32, Option<String>)> {
    mc_rules::enchant::active_registry()
        .get(name)
        .map(|d| (d.max_level, d.weight, d.primary_items.clone()))
}

/// Diagnostics: the `enchant_with_levels` pipeline for a stack, returning
/// `(selected enchantments, available list at the raw cost)`.
pub fn debug_enchant_with_levels(
    stack: &ItemStack,
    cost: i32,
    options: Option<&[String]>,
    rng: &mut impl LootRng,
) -> (Vec<(String, i32)>, Vec<(String, i32)>) {
    let reg = mc_rules::enchant::active_registry();
    let avail = available_enchantments(reg, cost, stack, options);
    let picked = select_enchantment(reg, stack, cost, options, rng);
    (picked, avail)
}

/// Diagnostics (parity harness): `EnchantmentHelper.getAvailableEnchantmentResults`
/// for a stack at a literal cost.
pub fn debug_available_enchantments(
    stack: &ItemStack,
    cost: i32,
    options: Option<&[String]>,
) -> Vec<(String, i32)> {
    available_enchantments(mc_rules::enchant::active_registry(), cost, stack, options)
}

/// Diagnostics (parity harness): `EnchantRandomlyFunction`'s item half — the
/// `canEnchant` filter over `options`/the whole registry, `Util.getRandomSafe`,
/// then `Mth.nextInt(1, maxLevel)`. `include_additional_cost` is left false.
pub fn debug_enchant_randomly(
    stack: &ItemStack,
    options: Option<&[String]>,
    only_compatible: bool,
    rng: &mut impl LootRng,
) -> Option<ItemStack> {
    enchant_randomly(
        mc_rules::enchant::active_registry(),
        stack.clone(),
        options,
        only_compatible,
        false,
        rng,
    )
}

impl TradeRegistry {
    /// (trades, sets, tags) — diagnostics.
    pub fn counts(&self) -> (usize, usize, usize) {
        (self.trades.len(), self.sets.len(), self.tags.len())
    }
    /// Up to `n` set names, sorted — diagnostics.
    pub fn set_names(&self, n: usize) -> Vec<String> {
        let mut v: Vec<String> = self.sets.keys().cloned().collect();
        v.sort();
        v.truncate(n);
        v
    }
    /// Tag membership — diagnostics.
    pub fn tag_names(&self, tag: &str) -> Option<Vec<String>> {
        self.tags.get(tag).cloned()
    }
    /// Whether a `villager_trade` entry is registered — diagnostics.
    pub fn has_trade(&self, trade: &str) -> bool {
        self.trades.contains_key(trade)
    }
}

impl TradeRegistry {
    fn parse() -> Result<Self, String> {
        let (villager_trades, trade_sets, trade_tags) = tables_data::load_trade_assets()
            .map_err(|e| format!("failed to load trade assets: {e}"))?;
        let mut tags: HashMap<String, Vec<String>> = HashMap::new();
        for (name, body) in &trade_tags {
            let v: serde_json::Value =
                serde_json::from_str(body).map_err(|e| format!("trade tag {name}: {e}"))?;
            let mut list = Vec::new();
            collect_tag_values(&v, &mut list);
            tags.insert(norm_name(name), list);
        }
        // Tag entries may reference other tags (`"#minecraft:common_smith/level_1"`
        // in every smith level list); the vanilla tag loader flattens those
        // in place, so `TradeSet.getTrades()` sees a plain member list.
        flatten_tag_refs(&mut tags)?;
        let mut sets = HashMap::new();
        for (name, body) in &trade_sets {
            let v: serde_json::Value =
                serde_json::from_str(body).map_err(|e| format!("trade set {name}: {e}"))?;
            let amount = parse_provider(&v["amount"]).map_err(|e| format!("{name}: {e}"))?;
            let raw_tag = v["trades"]
                .as_str()
                .ok_or_else(|| format!("trade set {name}: trades must be a tag string"))?;
            let tag = norm_name(raw_tag.trim_start_matches('#'));
            let allow_duplicates = v.get("allow_duplicates").and_then(|b| b.as_bool()).unwrap_or(false);
            let random_sequence = v
                .get("random_sequence")
                .and_then(|r| r.as_str())
                .map(norm_name);
            sets.insert(
                norm_name(name),
                TradeSetDef { amount, tag, allow_duplicates, random_sequence },
            );
        }
        let mut trades = HashMap::new();
        for (name, body) in &villager_trades {
            let v: serde_json::Value =
                serde_json::from_str(body).map_err(|e| format!("trade {name}: {e}"))?;
            trades.insert(norm_name(name), parse_trade(&v, name)?);
        }
        Ok(TradeRegistry { trades, sets, tags })
    }

    /// `AbstractVillager.addOffersFromTradeSet` for one trade set.
    ///
    /// `villager_variant` is the trading villager's biome variant resource
    /// name (`minecraft:swamp`), matched against each trade's
    /// `merchant_predicate`; `None` = a trader with no variant (the wandering
    /// trader, whose trades carry no predicate).
    /// `TradeSet.randomSequence()` for `set_name`.
    pub fn random_sequence(&self, set_name: &str) -> Option<&str> {
        self.sets.get(set_name)?.random_sequence.as_deref()
    }

    pub fn offers(
        &self,
        set_name: &str,
        villager_variant: Option<&str>,
        rng: &mut impl LootRng,
        explorers: &mut dyn ExplorerMaps,
    ) -> MerchantOffers {
        let Some(set) = self.sets.get(set_name) else {
            return MerchantOffers::new();
        };
        let amount = number_get_int(&set.amount, 0, rng).max(0);
        let Some(members) = self.tags.get(&set.tag) else {
            return MerchantOffers::new();
        };
        let mut offers = MerchantOffers::new();
        if set.allow_duplicates {
            // `addOffersFromItemListings`:
            // successes may repeat, but a trade that fails to generate is
            // removed from the pool (so the loop always terminates).
            let mut left = members.clone();
            let mut found = 0;
            while found < amount && !left.is_empty() {
                let idx = rng.next_i32(left.len() as i32).max(0) as usize;
                let pick = left[idx].clone();
                if let Some(offer) = self.offer_for(&pick, villager_variant, rng, explorers) {
                    offers.push(offer);
                    found += 1;
                } else {
                    left.remove(idx);
                }
            }
        } else {
            // `Lists.newArrayList(potentialOffers)` + remove(random index).
            let mut left = members.clone();
            let mut found = 0;
            while found < amount && !left.is_empty() {
                let idx = rng.next_i32(left.len() as i32).max(0) as usize;
                let name = left.remove(idx);
                if let Some(offer) = self.offer_for(&name, villager_variant, rng, explorers) {
                    offers.push(offer);
                    found += 1;
                }
            }
        }
        offers
    }

    /// `VillagerTrade.getOffer` for one trade entry.
    pub fn offer_for(
        &self,
        trade_name: &str,
        villager_variant: Option<&str>,
        rng: &mut impl LootRng,
        explorers: &mut dyn ExplorerMaps,
    ) -> Option<MerchantOffer> {
        let trade = self.trades.get(trade_name)?;
        // `merchant_predicate` — `entity_properties` with
        // `minecraft:villager/variant`.
        if let Some(variants) = &trade.variants {
            let variant = villager_variant?;
            if !variants.iter().any(|v| v == variant) {
                return None;
            }
        }
        let mut result = ItemStack {
            item: trade.gives_item,
            count: trade.gives_count,
            patch: Default::default(),
        };
        for modifier in &trade.modifiers {
            result = apply_modifier(modifier, result, rng, explorers)?;
        }
        // `result.remove(DataComponents.ADDITIONAL_TRADE_COST)`.
        let mut additional_cost = match result.patch.get(mc_data::components::ADDITIONAL_TRADE_COST) {
            Some(DataComponent::Int(v)) => *v,
            _ => 0,
        };
        result.patch.clear(mc_data::components::ADDITIONAL_TRADE_COST);
        if let Some(tag_names) = &trade.double_trade_price {
            let enchants = result.patch.get(mc_data::components::STORED_ENCHANTMENTS);
            if let Some(DataComponent::Enchantments(list)) = enchants
                && list.iter().any(|(id, _)| enchant_id_in(tag_names, *id))
            {
                additional_cost *= 2;
            }
        }
        let item_cost = trade.wants.to_item_cost(additional_cost, rng);
        if item_cost.count < 1 {
            return None;
        }
        let additional_item_cost = trade.additional_wants.as_ref().map(|c| c.to_item_cost(0, rng));
        if let Some(c) = &additional_item_cost
            && c.count < 1
        {
            return None;
        }
        let max_uses = number_get_int(&trade.max_uses, 0, rng).max(1);
        let xp = number_get_int(&trade.xp, 0, rng).max(0);
        let price_multiplier = crate::eval::number_get_float(&trade.reputation_discount, 0, rng).max(0.0);
        Some(MerchantOffer::new(
            item_cost,
            additional_item_cost,
            result,
            max_uses,
            xp,
            price_multiplier,
        ))
    }
}

/// `build.rs` keys embedded tables as `<namespace>/<path>` (mirroring the
/// asset layout); the vanilla registries use `<namespace>:<path>`. Normalize
/// by replacing the first `/` with `:` — but only when the name has no
/// namespace colon yet (`minecraft:librarian/level_1` is already normalized;
/// its slash separates the path segments).
fn norm_name(name: &str) -> String {
    let colon = name.find(':');
    let slash = name.find('/');
    match (colon, slash) {
        (Some(c), Some(s)) if s > c => name.to_string(),
        (_, Some(s)) => format!("{}:{}", &name[..s], &name[s + 1..]),
        _ => name.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// One `villager_trade` file (`VillagerTrade.CODEC`).
pub fn parse_trade_entry(v: &serde_json::Value) -> Result<(), String> {
    parse_trade(v, "<datapack>").map(|_| ())
}

/// One `trade_set` file (`TradeSet.CODEC`): `amount` (number provider), `trades` (tag id),
/// optional `allow_duplicates`/`random_sequence`.
pub fn parse_trade_set_entry(v: &serde_json::Value) -> Result<(), String> {
    parse_provider(&v["amount"])?;
    v["trades"]
        .as_str()
        .ok_or_else(|| "trade set: trades must be a tag string".to_string())?;
    Ok(())
}

/// One `tags/villager_trade/*.json` (`TagFile.CODEC`: `values` list of ids and `#tag` refs).
pub fn parse_trade_tag(v: &serde_json::Value) -> Result<(), String> {
    // An empty `values` list is legal (`data/minecraft/tags/villager_trade/common_smith/
    // level_3.json` ships `{"values": []}`).
    let mut list = Vec::new();
    collect_tag_values(v, &mut list);
    Ok(())
}

fn parse_trade(v: &serde_json::Value, name: &str) -> Result<TradeDef, String> {
    let wants = parse_cost(&v["wants"]).map_err(|e| format!("{name}: wants: {e}"))?;
    let additional_wants = match v.get("additional_wants") {
        Some(Value::Null) | None => None,
        Some(a) => Some(parse_cost(a).map_err(|e| format!("{name}: additional_wants: {e}"))?),
    };
    let gives = &v["gives"];
    let gives_item = gives["id"]
        .as_str()
        .and_then(Item::from_name)
        .ok_or_else(|| format!("{name}: gives.id unknown"))?;
    let gives_count = gives.get("count").and_then(|c| c.as_i64()).unwrap_or(1) as i32;
    let mut modifiers = Vec::new();
    // 26.3: `LootItemFunctions.CODEC.optionalFieldOf("given_item_modifier")`
    // one modifier, or a list; 26.2 had `given_item_modifiers`
    // as a list.
    for key in ["given_item_modifier", "given_item_modifiers"] {
        let Some(m) = v.get(key) else { continue };
        if m.is_null() {
            continue;
        }
        let list: Vec<&Value> = match m.as_array() {
            Some(a) => a.iter().collect(),
            None => vec![m],
        };
        for m in list {
            modifiers.push(parse_modifier(m).map_err(|e| format!("{name}: {e}"))?);
        }
    }
    // `NumberProviders.CODEC.lenientOptionalFieldOf("max_uses",
    // ConstantValue.exactly(4.0F))`.
    let max_uses = match v.get("max_uses") {
        Some(Value::Null) | None => NumberProvider::Constant(4.0),
        Some(r) => parse_provider(r).map_err(|e| format!("{name}: max_uses: {e}"))?,
    };
    // `…fieldOf("xp", ConstantValue.exactly(1.0F))`.
    let xp = match v.get("xp") {
        Some(Value::Null) | None => NumberProvider::Constant(1.0),
        Some(r) => parse_provider(r).map_err(|e| format!("{name}: xp: {e}"))?,
    };
    let reputation_discount = match v.get("reputation_discount") {
        Some(Value::Null) | None => NumberProvider::Constant(0.0),
        Some(r) => parse_provider(r).map_err(|e| format!("{name}: reputation_discount: {e}"))?,
    };
    let variants = match v.get("merchant_predicate") {
        Some(Value::Null) | None => None,
        Some(p) => Some(parse_variant_predicate(p).map_err(|e| format!("{name}: {e}"))?),
    };
    let double_trade_price = match v.get("double_trade_price_enchantments") {
        Some(Value::Null) | None => None,
        Some(t) => {
            let tag = t
                .as_str()
                .ok_or_else(|| format!("{name}: double_trade_price must be a tag"))?
                .trim_start_matches('#')
                .to_string();
            Some(
                tag_entries("minecraft:enchantment", &tag)
                    .ok_or_else(|| format!("{name}: unknown enchantment tag {tag}"))?,
            )
        }
    };
    Ok(TradeDef {
        wants,
        additional_wants,
        gives_item,
        gives_count,
        modifiers,
        max_uses,
        xp,
        reputation_discount,
        variants,
        double_trade_price,
    })
}

use serde_json::Value;

fn parse_cost(v: &Value) -> Result<TradeCostDef, String> {
    let item = v["id"]
        .as_str()
        .and_then(Item::from_name)
        .ok_or_else(|| "id unknown".to_string())?;
    let count = match v.get("count") {
        Some(c) => parse_provider(c)?,
        None => NumberProvider::Constant(1.0),
    };
    let components = parse_cost_components(v.get("components"))?;
    Ok(TradeCostDef { item, count, components })
}

/// `TradeCost.components` (`DataComponentExactPredicate`).
/// The 26.2 data pins one component, `minecraft:potion_contents` with a `potion`
/// (`wandering_trader/water_bottle_emerald`, bought from the `buying` tag). Any
/// other key is refused, so a new data entry cannot be silently ignored.
fn parse_cost_components(v: Option<&Value>) -> Result<DataComponentExactPredicate, String> {
    let mut out = DataComponentExactPredicate::default();
    let Some(obj) = v.and_then(Value::as_object) else {
        return Ok(out);
    };
    for (key, value) in obj {
        match key.as_str() {
            "minecraft:potion_contents" => {
                let potion = value["potion"]
                    .as_str()
                    .ok_or_else(|| "potion_contents.potion must be a string".to_string())?;
                let potion_id = mc_data::registry::protocol_id("minecraft:potion", potion)
                    .ok_or_else(|| format!("unknown potion {potion}"))?;
                let component_id = mc_protocol::item::component_id("minecraft:potion_contents")
                    .ok_or_else(|| "minecraft:potion_contents is not a data component".to_string())?;
                out.entries.push((
                    component_id,
                    DataComponent::PotionContents(PotionContents {
                        potion: Some(potion_id),
                        custom_color: None,
                        custom_effects: Vec::new(),
                        custom_name: None,
                    }),
                ));
            }
            other => return Err(format!("unsupported trade cost component {other}")),
        }
    }
    Ok(out)
}

fn parse_provider(v: &Value) -> Result<NumberProvider, String> {
    crate::model::parse_number_provider_pub(v).map_err(|e| e.0)
}
/// `merchant_predicate.entity_properties.predicate["minecraft:predicates"]
/// ["minecraft:villager/variant"]` — `EntityPartialComponentsPredicate`
/// a single value or a list.
fn parse_variant_predicate(v: &Value) -> Result<Vec<String>, String> {
    let preds = &v["predicate"]["minecraft:predicates"]["minecraft:villager/variant"];
    let mut out = Vec::new();
    match preds {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => {
            for e in a {
                out.push(
                    e.as_str()
                        .ok_or_else(|| "variant entry must be a string".to_string())?
                        .to_string(),
                );
            }
        }
        _ => return Err("unsupported merchant_predicate".into()),
    }
    Ok(out)
}

fn parse_modifier(v: &Value) -> Result<TradeModifier, String> {
    // 26.3 dispatches on `type` (`LootItemFunctions.TYPED_CODEC`); the 26.2 assets and the
    // crate's own fixtures spell it `function`.
    let f = v["type"]
        .as_str()
        .or_else(|| v["function"].as_str())
        .ok_or_else(|| "modifier without type".to_string())?
        .trim_start_matches("minecraft:");
    Ok(match f {
        "discard" => TradeModifier::Discard,
        "filtered" => {
            let filter = &v["item_filter"];
            let mut items = Vec::new();
            match filter.get("items") {
                Some(Value::String(s)) => {
                    let name = s.trim_start_matches('#');
                    if s.starts_with('#') {
                        for item in item_tag_entries(name)
                            .ok_or_else(|| format!("unknown item tag {name}"))?
                        {
                            if let Some(i) = Item::from_name(&item) {
                                items.push(i);
                            }
                        }
                    } else if let Some(i) = Item::from_name(s) {
                        items.push(i);
                    }
                }
                Some(Value::Array(a)) => {
                    for e in a {
                        if let Some(s) = e.as_str()
                            && let Some(i) = Item::from_name(s)
                        {
                            items.push(i);
                        }
                    }
                }
                // 26.3's `item_filter` may list only `predicates` (no `items`): the filter
                // then accepts any item that carries the components
                // (`data/minecraft/villager_trade/cartographer/2/*.json`:
                // `{"predicates": {"minecraft:map_id": {}}}`), so `items` stays empty.
                _ => {}
            }
            let mut components = Vec::new();
            if let Some(p) = filter.get("predicates").and_then(|p| p.as_object()) {
                for (k, _) in p {
                    components.push(k.clone());
                }
            }
            let on_fail = match v.get("on_fail") {
                Some(Value::Null) | None => None,
                Some(f) => Some(Box::new(parse_modifier(f)?)),
            };
            TradeModifier::Filtered { items, components, on_fail }
        }
        "enchant_randomly" => TradeModifier::EnchantRandomly {
            options: parse_enchant_ref(v.get("options"))?,
            only_compatible: v.get("only_compatible").and_then(|b| b.as_bool()).unwrap_or(true),
            include_additional_cost_component: v
                .get("include_additional_cost_component")
                .and_then(|b| b.as_bool())
                .unwrap_or(false),
        },
        "enchant_with_levels" => TradeModifier::EnchantWithLevels {
            levels: parse_provider(&v["levels"])?,
            options: parse_enchant_ref(v.get("options"))?,
            include_additional_cost_component: v
                .get("include_additional_cost_component")
                .and_then(|b| b.as_bool())
                .unwrap_or(false),
        },
        "set_random_dyes" => TradeModifier::SetRandomDyes {
            number_of_dyes: parse_provider(&v["number_of_dyes"])?,
        },
        "set_potion" => TradeModifier::SetPotion {
            potion: v["id"].as_str().ok_or("set_potion without id")?.to_string(),
        },
        "set_random_potion" => TradeModifier::SetRandomPotion {
            options: v.get("options").and_then(|o| o.as_str()).map(|s| s.trim_start_matches('#').to_string()),
        },
        "set_stew_effect" => {
            let mut effects = Vec::new();
            if let Some(list) = v.get("effects").and_then(|e| e.as_array()) {
                for e in list {
                    let ty = e["type"].as_str().ok_or("stew effect without type")?;
                    // `SetStewEffectFunction.EffectEntry` `duration` is a ContextIntProvider
                    // vanilla writes a constant int.
                    let duration = match e.get("duration") {
                        None | Some(Value::Null) => 0,
                        Some(d) => match parse_provider(d)? {
                            NumberProvider::Constant(c) => c.round() as i32,
                            _ => return Err("stew effect duration must be constant".into()),
                        },
                    };
                    effects.push((ty.to_string(), duration));
                }
            }
            TradeModifier::SetStewEffect { effects }
        }
        // `ExplorationMapFunction` codec defaults.
        "exploration_map" => TradeModifier::ExplorationMap(ExplorationMap {
            destination: v["destination"]
                .as_str()
                .unwrap_or("minecraft:on_treasure_maps")
                .trim_start_matches('#')
                .to_string(),
            decoration: v["decoration"].as_str().unwrap_or("minecraft:mansion").to_string(),
            zoom: v["zoom"].as_i64().unwrap_or(2) as u8,
            search_radius: v["search_radius"].as_i64().unwrap_or(50) as i32,
            skip_existing: v["skip_existing_chunks"].as_bool().unwrap_or(true),
        }),
        "set_name" => {
            if v["target"].as_str() != Some("item_name") {
                return Err("set_name with a target other than item_name".to_string());
            }
            let key = v["name"]["translate"].as_str().ok_or("set_name without a translate key")?;
            TradeModifier::SetName { key: key.to_string() }
        }
        other => return Err(format!("unsupported trade modifier `{other}`")),
    })
}

fn parse_enchant_ref(v: Option<&Value>) -> Result<Option<Vec<String>>, String> {
    match v {
        Some(Value::Null) | None => Ok(None),
        Some(Value::String(s)) => {
            let name = s.trim_start_matches('#');
            let list = tag_entries("minecraft:enchantment", name)
                .ok_or_else(|| format!("unknown enchantment tag {name}"))?;
            Ok(Some(list))
        }
        Some(Value::Array(a)) => {
            let mut out = Vec::new();
            for e in a {
                out.push(
                    e.as_str()
                        .ok_or_else(|| "enchantment entry must be a string".to_string())?
                        .to_string(),
                );
            }
            Ok(Some(out))
        }
        Some(_) => Err("enchantment reference must be a tag string".into()),
    }
}

/// Tag values (`{"values": [...]}` or a bare list).
fn collect_tag_values(v: &Value, out: &mut Vec<String>) {
    let values = v.get("values").unwrap_or(v);
    if let Some(a) = values.as_array() {
        for e in a {
            match e {
                Value::String(s) => out.push(s.clone()),
                Value::Object(o) => {
                    if let Some(s) = o.get("id").and_then(|i| i.as_str()) {
                        out.push(s.to_string());
                    }
                }
                _ => {}
            }
        }
    }
}

/// Flatten `"#<tag>"` member references in place (the vanilla tag loader
/// resolves nested tag references before the `HolderSet` reaches
/// `TradeSet.getTrades()`). A reference names a tag of the same registry;
/// cycles are dropped silently (the vanilla loader rejects them at load).
fn flatten_tag_refs(tags: &mut HashMap<String, Vec<String>>) -> Result<(), String> {
    let names: Vec<String> = tags.keys().cloned().collect();
    for name in names {
        let mut out = Vec::new();
        let mut stack = vec![name.clone()];
        flatten_tag_into(tags, &name, &mut out, &mut stack)?;
        tags.insert(name, out);
    }
    Ok(())
}

fn flatten_tag_into(
    tags: &HashMap<String, Vec<String>>,
    name: &str,
    out: &mut Vec<String>,
    stack: &mut Vec<String>,
) -> Result<(), String> {
    let Some(list) = tags.get(name) else {
        return Err(format!("trade tag {name}: missing"));
    };
    for member in list.clone() {
        match member.strip_prefix('#') {
            None => {
                if !out.contains(&member) {
                    out.push(member);
                }
            }
            Some(ref_name) => {
                let ref_name = norm_name(ref_name);
                if stack.contains(&ref_name) {
                    continue;
                }
                stack.push(ref_name.clone());
                flatten_tag_into(tags, &ref_name, out, stack)?;
                stack.pop();
            }
        }
    }
    Ok(())
}

/// The entry names of a registry tag, resolved through the full registry
/// (`TagLoader` order, as `tag_entries`); used for the potion tags, which the
/// synced subset does not carry.
fn registry_tag_names(registry: &str, tag: &str) -> Option<Vec<String>> {
    let short = tag.strip_prefix("minecraft:").unwrap_or(tag);
    let full = format!("minecraft:{short}");
    let reg = mc_data::tags::registry(registry)?;
    let row = reg.iter().find(|(name, _)| *name == full || *name == short)?;
    Some(
        row.1
            .iter()
            .filter_map(|id| mc_data::registry::entry_name(registry, *id as i32).map(str::to_string))
            .collect(),
    )
}

/// The potion ids a random-potion roll picks from: the `minecraft:potion` tag named by `tag`, or
/// every potion when `tag` is `None`. `None` when the tag does not exist. The potion registry is
/// not in the synced subset, so names come from the full registry.
pub(crate) fn potion_choices(tag: Option<&str>) -> Option<Vec<String>> {
    match tag {
        Some(tag) => registry_tag_names("minecraft:potion", tag),
        None => Some(
            (0..)
                .map_while(|id| mc_data::registry::entry_name("minecraft:potion", id))
                .map(str::to_string)
                .collect(),
        ),
    }
}

/// The resource names of a registry tag (`minecraft:enchantment` etc.).
fn tag_entries(registry: &str, tag: &str) -> Option<Vec<String>> {
    let short = tag.strip_prefix("minecraft:").unwrap_or(tag);
    let full = if tag.starts_with("minecraft:") { tag.to_string() } else { format!("minecraft:{tag}") };
    let reg = mc_data::tags::registry(registry)?;
    let row = reg.iter().find(|(name, _)| *name == full || *name == short)?;
    let synced = mc_data::synced::ALL.iter().find(|r| r.name == registry)?;
    Some(
        row.1
            .iter()
            .filter_map(|id| synced.entries.get(*id as usize).map(|s| (*s).to_string()))
            .collect(),
    )
}

fn item_tag_entries(tag: &str) -> Option<Vec<String>> {
    let full = if tag.contains(':') { tag.to_string() } else { format!("minecraft:{tag}") };
    tag_entries("minecraft:item", &full).or_else(|| {
        let short = tag.strip_prefix("minecraft:").unwrap_or(tag);
        let ids = mc_data::tags::get("minecraft:item", short)?;
        let synced = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:item")?;
        Some(ids.iter().filter_map(|id| synced.entries.get(*id as usize).map(|s| (*s).to_string())).collect())
    })
}

/// Membership of a plain enchantment registry id in a resolved tag list.
fn enchant_id_in(names: &[String], id: i32) -> bool {
    let Some(reg) = mc_data::synced::ALL.iter().find(|r| r.name == "minecraft:enchantment") else {
        return false;
    };
    match reg.entries.get(id as usize) {
        Some(name) => names.iter().any(|n| n == name || n == *name),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Modifier evaluation
// ---------------------------------------------------------------------------

fn empty_stack() -> ItemStack {
    ItemStack { item: Item::AIR, count: 0, patch: Default::default() }
}

/// Apply one modifier; `None` = an empty result (the offer is dropped,
/// `VillagerTrade.getOffer`'s `result.isEmpty()` check).
fn apply_modifier(
    m: &TradeModifier,
    stack: ItemStack,
    rng: &mut impl LootRng,
    explorers: &mut dyn ExplorerMaps,
) -> Option<ItemStack> {
    let out = match m {
        TradeModifier::Discard => empty_stack(),
        TradeModifier::Filtered { items, components, on_fail } => {
            // `ItemPredicate.test`: an absent `items` holder set is
            // no constraint; vanilla 26.3's cartographer filters carry only `predicates`.
            let item_ok = items.is_empty() || items.iter().any(|i| *i == stack.item);
            let comp_ok = components.iter().all(|c| has_component(&stack, c));
            if item_ok && comp_ok {
                stack
            } else {
                match on_fail {
                    Some(f) => apply_modifier(f, stack, rng, explorers)?,
                    None => stack,
                }
            }
        }
        TradeModifier::EnchantRandomly { options, only_compatible, include_additional_cost_component } => {
            enchant_randomly(
                mc_rules::enchant::active_registry(),
                stack,
                options.as_deref(),
                *only_compatible,
                *include_additional_cost_component,
                rng,
            )?
        }
        TradeModifier::EnchantWithLevels { levels, options, include_additional_cost_component } => {
            // `EnchantWithLevelsFunction.run`:
            // the pre-jitter cost is what the component carries.
            let cost = number_get_int(levels, 0, rng);
            let mut out = enchant_item(mc_rules::enchant::active_registry(), stack, cost, options.as_deref(), rng);
            if *include_additional_cost_component && !out.is_empty() && cost > 0 {
                crate::eval::set_component(&mut out, "additional_trade_cost", DataComponent::Int(cost));
            }
            out
        }
        TradeModifier::SetRandomDyes { number_of_dyes } => {
            let rolls = number_get_int(number_of_dyes, 0, rng);
            if rolls <= 0 {
                stack
            } else {
                let mut dyes = Vec::with_capacity(rolls as usize);
                for _ in 0..rolls {
                    dyes.push(mc_protocol::item::DYE_TEXTURE_DIFFUSE[rng.next_i32(16).max(0) as usize]);
                }
                set_random_dyes(stack, &dyes)
            }
        }
        TradeModifier::SetPotion { potion } => {
            let id = mc_data::registry::protocol_id("minecraft:potion", potion)?;
            let mut stack = stack;
            crate::eval::set_component(
                &mut stack,
                "potion_contents",
                DataComponent::PotionContents(PotionContents {
                    potion: Some(id),
                    custom_color: None,
                    custom_effects: Vec::new(),
                    custom_name: None,
                }),
            );
            stack
        }
        TradeModifier::SetRandomPotion { options } => {
            let names = potion_choices(options.as_deref())?;
            if names.is_empty() {
                return None;
            }
            let pick = &names[rng.next_i32(names.len() as i32).max(0) as usize];
            let id = mc_data::registry::protocol_id("minecraft:potion", pick)?;
            let mut stack = stack;
            crate::eval::set_component(
                &mut stack,
                "potion_contents",
                DataComponent::PotionContents(PotionContents {
                    potion: Some(id),
                    custom_color: None,
                    custom_effects: Vec::new(),
                    custom_name: None,
                }),
            );
            stack
        }
        TradeModifier::SetStewEffect { effects } => {
            if effects.is_empty() {
                return None;
            }
            let pick = &effects[rng.next_i32(effects.len() as i32).max(0) as usize];
            let mut stack = stack;
            set_stew_effect(&mut stack, &pick.0, pick.1)?;
            stack
        }
        // `ExplorationMapFunction.run`: an empty stack is
        // left alone and the map with no structure found is returned as it is; 26.3 dropped the
        // 26.2 `is(Items.MAP)` guard, so the given item (a per-structure `*_map`) keeps its id.
        TradeModifier::ExplorationMap(spec) => explorers.explorer_map(spec, stack.item).unwrap_or(stack),
        // `SetNameFunction` with `target: item_name`: a translatable name.
        TradeModifier::SetName { key } => {
            let mut stack = stack;
            stack.patch.item_name(mc_protocol::text::Text::translatable(key.as_str()));
            stack
        }
    };
    if out.is_empty() { None } else { Some(out) }
}

/// `Item.is(Items.…)`-style presence test used by `filtered` predicates: the
/// corpus only predicates on components the preceding modifier just set
/// (`stored_enchantments`, `enchantments`, `dyed_color`, `map_id`), so a patch
/// lookup is the whole test (item defaults are not consulted — documented
/// simplification).
fn has_component(stack: &ItemStack, name: &str) -> bool {
    stack.patch.get_named(name).is_some()
}

/// `DyeColor` texture-diffuse colors in enum order.
pub(crate) const DYE_COLORS: [i32; 16] = [
    16383998, 16351261, 13061821, 3847130, 16701501, 8439583, 15961002, 4673362,
    10329495, 1481884, 8991416, 3949738, 8606770, 6192150, 11546150, 1908001,
];

/// `DyedItemColor.applyDyes(stack, dyes)`; the
/// blend itself is `mc_protocol::item::apply_dyes`.
pub(crate) fn set_random_dyes(stack: ItemStack, dyes: &[i32]) -> ItemStack {
    let current = match stack.patch.get(mc_data::components::DYED_COLOR) {
        Some(DataComponent::DyedColor(rgb)) => Some(*rgb),
        _ => None,
    };
    match mc_protocol::item::apply_dyes(current, dyes) {
        Some(rgb) => {
            let mut stack = stack;
            crate::eval::set_component(&mut stack, "dyed_color", DataComponent::DyedColor(rgb));
            stack
        }
        None => stack,
    }
}

// ---------------------------------------------------------------------------
// Enchantment helpers (data-driven `Enchantment`)
// ---------------------------------------------------------------------------

/// `ItemStack.get(DataComponents.ENCHANTABLE)` (`{value: int}` default); the patch holds `Enchantable(i32)`.
pub(crate) fn enchantable(stack: &ItemStack) -> Option<i32> {
    if let Some(DataComponent::Enchantable(v)) = stack.patch.get(mc_data::components::ENCHANTABLE) {
        return Some(*v);
    }
    let snbt = stack.item.record().components_snbt()?;
    let tag = mc_nbt::snbt::parse(snbt).ok()?;
    let c = tag.as_compound()?;
    let e = c.get("minecraft:enchantable").or_else(|| c.get("enchantable"))?;
    e.as_compound().and_then(|cc| cc.get_int("value"))
}

/// [`ItemStack.is`] for the one item the enchantment source treats specially:
/// a plain `minecraft:book` (`EnchantmentHelper.selectEnchantment` /
/// `getAvailableEnchantmentResults` / `EnchantRandomlyFunction` all branch on
/// `Items.BOOK`, never on `enchanted_book`).
fn is_plain_book(stack: &ItemStack) -> bool {
    stack.item.name() == "minecraft:book"
}

/// The enchantment `source` stream in vanilla order: an explicit `options`
/// `HolderSet` keeps its list order, otherwise the whole registry streams in
/// registry order (`Registry.listElements`) — never hash order.
pub(crate) fn enchantment_candidates(
    reg: &mc_rules::enchant::Enchantments,
    options: Option<&[String]>,
) -> Vec<String> {
    match options {
        Some(list) => list.to_vec(),
        None => reg.ids().to_vec(),
    }
}

/// `EnchantmentHelper.getAvailableEnchantmentResults`
/// the shared core in [`mc_rules::enchant::available_enchantment_results`].
pub(crate) fn available_enchantments(
    reg: &mc_rules::enchant::Enchantments,
    cost: i32,
    stack: &ItemStack,
    options: Option<&[String]>,
) -> Vec<(String, i32)> {
    let candidates = enchantment_candidates(reg, options);
    mc_rules::enchant::available_enchantment_results(
        reg,
        cost,
        stack.item,
        is_plain_book(stack),
        &candidates,
    )
}

/// `EnchantmentHelper.selectEnchantment`
/// the shared core in [`mc_rules::enchant::select_enchantment`], fed from a
/// loot RNG.
pub(crate) fn select_enchantment(
    reg: &mc_rules::enchant::Enchantments,
    stack: &ItemStack,
    cost: i32,
    options: Option<&[String]>,
    rng: &mut impl LootRng,
) -> Vec<(String, i32)> {
    let candidates = enchantment_candidates(reg, options);
    let mut rng = crate::eval::EnchantRand(rng);
    mc_rules::enchant::select_enchantment(
        reg,
        &mut rng,
        enchantable(stack),
        stack.item,
        is_plain_book(stack),
        cost,
        &candidates,
    )
}

/// `EnchantmentHelper.enchantItem(random, stack, cost, source)`
/// the one item-level entry point behind
/// `enchant_with_levels` (loot and trades) and the enchantment providers: the
/// shared [`select_enchantment`] picks, a plain book is transmuted to a fresh
/// `enchanted_book` (`new ItemStack(Items.ENCHANTED_BOOK)`, count 1, no
/// components), then every pick is upgraded onto the item
/// (`ItemStack.enchant`). The `additional_trade_cost` write stays with the
/// caller, which knows whether the context allows it.
pub(crate) fn enchant_item(
    reg: &mc_rules::enchant::Enchantments,
    stack: ItemStack,
    cost: i32,
    options: Option<&[String]>,
    rng: &mut impl LootRng,
) -> ItemStack {
    let list = select_enchantment(reg, &stack, cost, options, rng);
    let mut stack = if is_plain_book(&stack) {
        ItemStack {
            item: Item::from_name("minecraft:enchanted_book").unwrap_or(stack.item),
            count: 1,
            patch: Default::default(),
        }
    } else {
        stack
    };
    for (name, level) in &list {
        enchant_stack(&mut stack, name, *level);
    }
    stack
}

/// `EnchantRandomlyFunction.run`/`enchantItem`
/// the one implementation behind the
/// chest/entity loot function and the trade corpus: filter `options` (or the
/// whole registry) by `canEnchant` unless the target is a book,
/// `Util.getRandomSafe` over the survivors, then
/// `Mth.nextInt(random, getMinLevel(), getMaxLevel())`. `None` when nothing is
/// compatible (vanilla logs and keeps the input stack). The
/// `additional_trade_cost` draw happens only when `include_additional_cost`
/// (the caller ANDs in the loot context's `ADDITIONAL_COST_COMPONENT_ALLOWED`).
pub(crate) fn enchant_randomly(
    reg: &mc_rules::enchant::Enchantments,
    stack: ItemStack,
    options: Option<&[String]>,
    only_compatible: bool,
    include_additional_cost: bool,
    rng: &mut impl LootRng,
) -> Option<ItemStack> {
    let target_is_book = is_plain_book(&stack);
    let check_compat = !target_is_book && only_compatible;
    // `stream.filter(!shouldCheckCompatibility || canEnchant(itemStack))`
    // the source is the `options`
    // HolderSet in its own order, else the whole registry in registry order.
    let candidates: Vec<String> = enchantment_candidates(reg, options)
        .into_iter()
        .filter(|n| !check_compat || reg.get(n).is_some_and(|def| def.is_supported_item(stack.item)))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    // `Util.getRandomSafe(list, random)` — no draw for an empty list, one
    // `nextInt(size)` otherwise.
    let pick = &candidates[rng.next_i32(candidates.len() as i32).max(0) as usize];
    // `Mth.nextInt(random, getMinLevel(), getMaxLevel())` — `getMinLevel` is 1
    // `min == max` returns `min` without a draw, so a max-level-1 curse
    // (binding, vanishing) consumes nothing here; `nextInt(max - min + 1) + min` otherwise.
    let max_level = reg.get(pick).map(|d| d.max_level).unwrap_or(1).max(1);
    let level = if max_level == 1 { 1 } else { 1 + rng.next_i32(max_level) };
    // `ItemStack.enchant` — a BOOK becomes an ENCHANTED_BOOK and the
    // enchantment lands in `stored_enchantments`; other items use
    // `enchantments` (`EnchantmentHelper.updateEnchantments`).
    let mut stack = if target_is_book {
        ItemStack {
            item: Item::from_name("minecraft:enchanted_book")?,
            count: 1,
            patch: Default::default(),
        }
    } else {
        stack
    };
    enchant_stack(&mut stack, pick, level);
    if include_additional_cost {
        let extra = 2 + rng.next_i32(5 + level * 10) + 3 * level;
        crate::eval::set_component(&mut stack, "additional_trade_cost", DataComponent::Int(extra));
    }
    Some(stack)
}

/// `ItemEnchantments.Mutable.upgrade(enchantment, level)` then the component
/// write — the shared tail of [`enchant_stack`] for the enchantment-provider
/// registry (`enchant_provider::EnchantmentProvider::enchant`).
pub(crate) fn enchant_stack_upgrade(stack: &mut ItemStack, enchantment: &str, level: i32) {
    enchant_stack(stack, enchantment, level);
}

/// `EnchantmentHelper.updateEnchantments` — stored for enchanted books,
/// plain `enchantments` otherwise.
pub(crate) fn enchant_stack(stack: &mut ItemStack, enchantment: &str, level: i32) {
    let Some(id) = mc_rules::enchant::active_registry().id_of(enchantment) else {
        return;
    };
    let key = if stack.item.name() == "minecraft:enchanted_book" {
        "stored_enchantments"
    } else {
        "enchantments"
    };
    let mut list = match stack.patch.get_named(key) {
        Some(DataComponent::Enchantments(l)) => l.clone(),
        _ => Vec::new(),
    };
    match list.iter_mut().find(|(i, _)| *i == id) {
        Some((_, lv)) => *lv = (*lv).max(level),
        None => list.push((id, level)),
    }
    crate::eval::set_component(stack, key, DataComponent::Enchantments(list));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exploration_map_modifier_defaults_to_mansion_decoration() {
        // The woodland-mansion trade (and the abandoned-camp secret chest's
        // mansion entry) omit `decoration`; the codec default is
        // `MapDecorationTypes.MANSION`, registry id `minecraft:mansion`.
        let v = serde_json::json!({"type": "exploration_map", "destination": "#minecraft:on_woodland_mansion_maps", "search_radius": 100});
        match parse_modifier(&v).expect("modifier parses") {
            TradeModifier::ExplorationMap(spec) => {
                assert_eq!(spec.decoration, "minecraft:mansion");
                assert_eq!(spec.destination, "minecraft:on_woodland_mansion_maps");
                assert_eq!(spec.search_radius, 100);
            }
            _ => panic!("expected an exploration_map modifier"),
        }
    }

    #[test]
    fn registry_parses_every_trade() {
        let reg = registry().expect("registry parses");
        assert!(reg.sets.len() >= 68, "sets: {}", reg.sets.len());
        assert!(reg.trades.len() >= 388, "trades: {}", reg.trades.len());
    }

    /// The world's answer to `ExplorationMapFunction.run`: a structure is found (the filled
    /// map) or it is not (the empty map, which the `filtered` modifier after it discards).
    struct Explorer {
        found: bool,
        asked: Vec<String>,
    }

    impl ExplorerMaps for Explorer {
        fn explorer_map(&mut self, spec: &ExplorationMap, item: Item) -> Option<ItemStack> {
            self.asked.push(spec.destination.clone());
            self.found.then(|| {
                let mut patch = mc_protocol::item::DataComponentPatch::default();
                patch.set_named("map_id", DataComponent::MapId(7));
                ItemStack { item, count: 1, patch }
            })
        }
    }

    /// Every cartographer explorer-map trade (`ExplorationMapFunction` + `set_name` + the
    /// `filtered` that keeps only a filled map with an id), offered for each villager variant:
    /// with a structure found the offer is the filled map; without one there is no offer.
    #[test]
    fn explorer_map_trades_offer_only_a_found_structure() {
        let reg = registry().expect("registry parses");
        let variants = [
            "minecraft:swamp",
            "minecraft:savanna",
            "minecraft:desert",
            "minecraft:plains",
            "minecraft:jungle",
            "minecraft:snow",
            "minecraft:taiga",
        ];
        let mut names: Vec<&String> = reg.trades.keys().filter(|k| k.contains("explorer")).collect();
        names.sort();
        assert!(!names.is_empty(), "explorer map trades are in the corpus");
        let mut rng = <rand::rngs::StdRng as rand::SeedableRng>::seed_from_u64(7);

        let mut found_offers = 0;
        let mut found = Explorer { found: true, asked: Vec::new() };
        for name in &names {
            for v in variants {
                if let Some(offer) = reg.offer_for(name, Some(v), &mut rng, &mut found) {
                    found_offers += 1;
                    // 26.3 gives a per-structure map item (`minecraft:jungle_pyramid_map`,
                    // `data/minecraft/villager_trade/cartographer/2/...`: `gives.id`), where 26.2
                    // gave `minecraft:filled_map`; the exploration-map modifier is unchanged.
                    let result = offer.result.item.name();
                    assert!(
                        result == "minecraft:filled_map" || result.ends_with("_map"),
                        "{name} for {v}: {result}"
                    );
                    assert!(offer.result.patch.get_named("map_id").is_some(), "{name} keeps its map id");
                }
            }
        }
        assert!(found_offers > 0, "at least one explorer trade is offered for some variant");
        assert!(!found.asked.is_empty(), "the world was asked for a structure");

        let mut none = Explorer { found: false, asked: Vec::new() };
        for name in &names {
            for v in variants {
                assert!(
                    reg.offer_for(name, Some(v), &mut rng, &mut none).is_none(),
                    "{name} for {v}: no structure, no offer"
                );
            }
        }
    }

    #[test]
    fn flatten_tag_refs_deduplicates_preserving_order() {
        let mut tags: HashMap<String, Vec<String>> = HashMap::new();
        tags.insert(
            "minecraft:farmer/level_1".to_string(),
            vec![
                "minecraft:farmer/1/wheat_emerald".to_string(),
                "#minecraft:farmer/shared".to_string(),
                "minecraft:farmer/1/wheat_emerald".to_string(),
                "minecraft:farmer/1/carrot_emerald".to_string(),
            ],
        );
        tags.insert(
            "minecraft:farmer/shared".to_string(),
            vec![
                "minecraft:farmer/1/wheat_emerald".to_string(),
                "minecraft:farmer/1/potato_emerald".to_string(),
                "minecraft:farmer/1/potato_emerald".to_string(),
            ],
        );
        let mut out = Vec::new();
        let mut stack = vec!["minecraft:farmer/level_1".to_string()];
        flatten_tag_into(&tags, "minecraft:farmer/level_1", &mut out, &mut stack)
            .expect("tag flattening succeeds");
        assert_eq!(
            out,
            vec![
                "minecraft:farmer/1/wheat_emerald".to_string(),
                "minecraft:farmer/1/potato_emerald".to_string(),
                "minecraft:farmer/1/carrot_emerald".to_string(),
            ]
        );
    }
}
