//! The `minecraft:enchantment_provider` registry.
//!
//! Vanilla loads `data/<ns>/enchantment_provider/**/*.json` through
//! `RegistryDataLoader` and resolves
//! `EnchantmentHelper.enchantItemFromProvider`
//! against it. The port embeds the seven vanilla entries
//!  and applies a provider's
//! `enchant` to an `ItemStack`'s `enchantments` component exactly as
//! `EnchantmentHelper.updateEnchantments` does (the component must
//! be present or the call is a no-op, and `ItemEnchantments.Mutable.upgrade`
//! keeps the maximum level per enchantment).
//!
//! Provider types (`EnchantmentProviderTypes.bootstrap`):
//! - `minecraft:single` → [`SingleEnchantment`] — one enchantment, its level
//!   sampled from an int provider and clamped to the enchantment's
//!   `[getMinLevel, getMaxLevel]`.
//! - `minecraft:by_cost` → [`EnchantmentsByCost`] — an
//!   `EnchantmentHelper.selectEnchantment` roll at
//!   `cost.sample(random)`.
//! - `minecraft:by_cost_with_difficulty` → [`EnchantmentsByCostWithDifficulty`]
//! the same roll at
//!   `Mth.randomBetweenInclusive(random, minCost, minCost + (int)(difficulty
//! .getSpecialMultiplier() * maxCostSpan))`

use std::collections::HashMap;
use std::sync::LazyLock;

use mc_nbt::Tag;
use mc_protocol::item::ItemStack;

use crate::eval::LootRng;

/// `EnchantmentProvider` — the three vanilla record shapes, decoded once.
#[derive(Clone, Debug, PartialEq)]
pub enum EnchantmentProvider {
    /// `SingleEnchantment(holder, level)`.
    Single { enchantment: String, level: IntProvider },
    /// `EnchantmentsByCost(holderSet, cost)`.
    ByCost { enchantments: Vec<String>, cost: IntProvider },
    /// `EnchantmentsByCostWithDifficulty(holders, minCost, maxCostSpan)`
    ByCostWithDifficulty {
        enchantments: Vec<String>,
        min_cost: i32,
        max_cost_span: i32,
    },
}

/// `IntProvider` — the seven vanilla
/// codecs, decoded from the same JSON the registry files use.
#[derive(Clone, Debug, PartialEq)]
pub enum IntProvider {
    /// `ConstantInt` — the bare-int codec form (`IntProviders.CODEC`'s
    /// `Either<Integer, IntProvider>` left side) or `{value: n}`.
    Constant(i32),
    /// `UniformInt` — `Mth.randomBetweenInclusive`.
    Uniform { min_inclusive: i32, max_inclusive: i32 },
    /// `BiasedToBottomInt` — `min + nextInt(nextInt(span + 1) + 1)`.
    BiasedToBottom { min_inclusive: i32, max_inclusive: i32 },
    /// `ClampedInt` — `Mth.clamp(source.sample, min, max)`.
    Clamped { source: Box<IntProvider>, min_inclusive: i32, max_inclusive: i32 },
    /// `TrapezoidInt`.
    Trapezoid { min: i32, max: i32, plateau: i32 },
    /// `ClampedNormalInt` — `(int)Mth.clamp(Mth.normal(…), min, max)`.
    ClampedNormal { mean: f32, deviation: f32, min_inclusive: i32, max_inclusive: i32 },
    /// `WeightedListInt` — a weighted pick over sub-providers.
    WeightedList { distribution: Vec<(IntProvider, i32)> },
}

impl IntProvider {
    /// `IntProvider.sample(RandomSource)`.
    pub fn sample(&self, rng: &mut impl LootRng) -> i32 {
        match self {
            IntProvider::Constant(v) => *v,
            IntProvider::Uniform { min_inclusive, max_inclusive } => {
                random_between_inclusive(rng, *min_inclusive, *max_inclusive)
            }
            // `BiasedToBottomInt.sample`.
            IntProvider::BiasedToBottom { min_inclusive, max_inclusive } => {
                let span = max_inclusive - min_inclusive + 1;
                let inner = rng.next_i32(span);
                min_inclusive + rng.next_i32(inner + 1)
            }
            // `ClampedInt.sample`.
            IntProvider::Clamped { source, min_inclusive, max_inclusive } => {
                source.sample(rng).clamp(*min_inclusive, *max_inclusive)
            }
            // `TrapezoidInt.sample`.
            IntProvider::Trapezoid { min, max, plateau } => {
                if *plateau == 0 && *max == -*min {
                    return rng.next_i32(max + 1) - rng.next_i32(max + 1);
                }
                let range = max - min;
                if *plateau == range {
                    return random_between_inclusive(rng, *min, *max);
                }
                let plateau_start = (range - plateau) / 2;
                let plateau_end = range - plateau_start;
                min + random_between_inclusive(rng, 0, plateau_end)
                    + random_between_inclusive(rng, 0, plateau_start)
            }
            // `ClampedNormalInt.sample`:
            // `(int)Mth.clamp(Mth.normal(random, mean, deviation), min, max)`.
            IntProvider::ClampedNormal {
                mean,
                deviation,
                min_inclusive,
                max_inclusive,
            } => {
                let n = normal(rng, *mean, *deviation);
                (n.clamp(*min_inclusive as f32, *max_inclusive as f32)) as i32
            }
            // `WeightedListInt.sample` — a weighted pick, then its sample.
            IntProvider::WeightedList { distribution } => {
                let total: i32 = distribution.iter().map(|(_, w)| *w).sum();
                if total <= 0 {
                    return distribution.first().map(|(p, _)| p.sample(rng)).unwrap_or(0);
                }
                let mut roll = rng.next_i32(total);
                for (provider, weight) in distribution {
                    roll -= *weight;
                    if roll < 0 {
                        return provider.sample(rng);
                    }
                }
                distribution.last().map(|(p, _)| p.sample(rng)).unwrap_or(0)
            }
        }
    }
}

/// `Mth.randomBetweenInclusive(random, min, max)`:
/// `random.nextInt(max - min + 1) + min`.
fn random_between_inclusive(rng: &mut impl LootRng, min: i32, max: i32) -> i32 {
    rng.next_i32(max - min + 1) + min
}

/// `Mth.normal(random, mean, deviation)` — `mean + deviation *
/// (float)random.nextGaussian()`. [`LootRng`] carries no gaussian, so the
/// two-`nextFloat` Box–Muller of `mc_rules::enchant::Rand::next_gaussian`
/// is reproduced here; no vanilla enchantment provider samples a normal
/// (the seven embedded files use `single` and `by_cost_with_difficulty`), so
/// this arm only serves datapack entries.
fn normal(rng: &mut impl LootRng, mean: f32, deviation: f32) -> f32 {
    let u1 = (1.0 - rng.next_f32() as f64).max(f64::MIN_POSITIVE);
    let u2 = rng.next_f32() as f64;
    let g = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
    mean + deviation * g as f32
}

impl EnchantmentProvider {
    /// `EnchantmentProvider.enchant(item, itemEnchantments, random, difficulty)`
    /// applied to `stack` through
    /// `EnchantmentHelper.updateEnchantments`'s component rules
    ///
    /// `special_multiplier` is `DifficultyInstance.getSpecialMultiplier()`
    /// only the
    /// `by_cost_with_difficulty` arm reads it.
    pub fn enchant(
        &self,
        stack: &mut ItemStack,
        rng: &mut impl LootRng,
        special_multiplier: f32,
    ) {
        // `updateEnchantments` returns early when the component is absent.
        if !has_enchantments_component(stack) {
            return;
        }
        match self {
            // `SingleEnchantment.enchant`.
            EnchantmentProvider::Single { enchantment, level } => {
                let level = level.sample(rng);
                let (min_level, max_level) = enchantment_levels(enchantment);
                let level = level.clamp(min_level, max_level);
                if level > 0 {
                    crate::trade::enchant_stack_upgrade(stack, enchantment, level);
                }
            }
            // `EnchantmentsByCost.enchant`.
            EnchantmentProvider::ByCost { enchantments, cost } => {
                let cost = cost.sample(rng);
                self.apply_selection(stack, rng, cost, enchantments);
            }
            // `EnchantmentsByCostWithDifficulty.enchant`
            EnchantmentProvider::ByCostWithDifficulty {
                enchantments,
                min_cost,
                max_cost_span,
            } => {
                let span = (*min_cost as f32 + special_multiplier * *max_cost_span as f32) as i32;
                let cost = random_between_inclusive(rng, *min_cost, span);
                self.apply_selection(stack, rng, cost, enchantments);
            }
        }
    }

    /// The shared tail of the two cost providers: `EnchantmentHelper
    /// .selectEnchantment(random, item, cost, enchantments.stream())` then
    /// `itemEnchantments.upgrade(instance.enchantment(), instance.level())`.
    fn apply_selection(
        &self,
        stack: &mut ItemStack,
        rng: &mut impl LootRng,
        cost: i32,
        enchantments: &[String],
    ) {
        let picked = crate::trade::select_enchantment(
            mc_rules::enchant::active_registry(),
            stack,
            cost,
            Some(enchantments),
            rng,
        );
        for (name, level) in picked {
            crate::trade::enchant_stack_upgrade(stack, &name, level);
        }
    }
}

/// `EnchantmentHelper.getComponentType(stack)` — `stored_enchantments` for an
/// enchanted book, `enchantments` otherwise.
fn enchantment_component(stack: &ItemStack) -> &'static str {
    if stack.item.name() == "minecraft:enchanted_book" {
        "stored_enchantments"
    } else {
        "enchantments"
    }
}

/// `itemStack.get(componentType) != null` — a patch write or the item's own
/// generated default (`ItemStack.get` falls back to the item's components).
fn has_enchantments_component(stack: &ItemStack) -> bool {
    let key = enchantment_component(stack);
    if stack.patch.get_named(key).is_some() {
        return true;
    }
    stack
        .item
        .record()
        .components_snbt()
        .and_then(|snbt| mc_nbt::snbt::parse(snbt).ok())
        .and_then(|tag| tag.as_compound().map(|c| c.contains_key(key) || c.contains_key(&format!("minecraft:{key}"))))
        .unwrap_or(false)
}

/// `Enchantment.getMinLevel()`/`getMaxLevel()`:
/// `1` and `definition.max_level`.
fn enchantment_levels(name: &str) -> (i32, i32) {
    let reg = mc_rules::enchant::active_registry();
    (1, reg.get(name).map(|d| d.max_level).unwrap_or(1).max(1))
}

/// The embedded registry: id (e.g. `minecraft:raid/vindicator`) → provider.
static PROVIDERS: LazyLock<HashMap<String, EnchantmentProvider>> = LazyLock::new(|| {
    let providers = crate::tables_data::load_enchantment_providers()
        .unwrap_or_else(|e| panic!("failed to load enchantment_provider assets: {e}"));
    let mut map = HashMap::with_capacity(providers.len());
    for (id, body) in providers {
        match serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|json| mc_nbt::json::json_to_nbt(&json).as_compound().cloned())
            .and_then(|c| parse_provider(&c))
        {
            Some(p) => {
                map.insert(id, p);
            }
            // A shipped asset that fails to decode is a build-time bug; the
            // registry simply omits it, and `get` returns `None` (the vanilla
            // `if (provider != null)` no-op).
            None => {}
        }
    }
    map
});

static HAS_OVERLAY_PROVIDERS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static OVERLAY_PROVIDERS: std::sync::RwLock<Option<&'static HashMap<String, EnchantmentProvider>>> =
    std::sync::RwLock::new(None);

/// Load datapack `data/<ns>/enchantment_provider/**/*.json` overrides and
/// `filter.block` masks from `stack` and install them as the active provider
/// registry (`P2-18`). Clears the overlay when no pack modifies providers.
pub fn install_overlay_from_stack(stack: &mc_data::pack::PackStack) {
    if stack.is_empty() {
        let mut guard = OVERLAY_PROVIDERS.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        HAS_OVERLAY_PROVIDERS.store(false, std::sync::atomic::Ordering::Release);
        return;
    }
    let collected =
        stack.collect_latest_lenient("enchantment_provider", "json", mc_data::pack::MAX_ENTRY_BYTES);
    let any_filtered = PROVIDERS
        .keys()
        .any(|id| stack.is_vanilla_filtered("enchantment_provider", id, "json"));
    if collected.entries.is_empty() && !any_filtered {
        let mut guard = OVERLAY_PROVIDERS.write().unwrap_or_else(|e| e.into_inner());
        *guard = None;
        HAS_OVERLAY_PROVIDERS.store(false, std::sync::atomic::Ordering::Release);
        return;
    }
    let mut merged: HashMap<String, EnchantmentProvider> = HashMap::new();
    for (id, prov) in PROVIDERS.iter() {
        if !stack.is_vanilla_filtered("enchantment_provider", id, "json") {
            merged.insert(id.clone(), prov.clone());
        }
    }
    let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
    keys.sort();
    for id in keys {
        let Some(bytes) = collected.entries.get(&id) else {
            continue;
        };
        let Ok(text) = mc_data::pack::utf8_strip_bom(bytes.clone()) else {
            continue;
        };
        let parsed = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|json| mc_nbt::json::json_to_nbt(&json).as_compound().cloned())
            .and_then(|c| parse_provider(&c));
        match parsed {
            Some(p) => {
                merged.insert(id, p);
            }
            None => {
                // Failed override removes vanilla fallback rather than silently reverting.
                merged.remove(&id);
            }
        }
    }
    let leaked: &'static HashMap<String, EnchantmentProvider> = Box::leak(Box::new(merged));
    let mut guard = OVERLAY_PROVIDERS.write().unwrap_or_else(|e| e.into_inner());
    *guard = Some(leaked);
    HAS_OVERLAY_PROVIDERS.store(true, std::sync::atomic::Ordering::Release);
}

/// The `minecraft:enchantment_provider` registry, keyed by resource id.
pub fn registry() -> &'static HashMap<String, EnchantmentProvider> {
    if HAS_OVERLAY_PROVIDERS.load(std::sync::atomic::Ordering::Relaxed)
        && let Some(ov) = *OVERLAY_PROVIDERS.read().unwrap_or_else(|e| e.into_inner())
    {
        return ov;
    }
    &PROVIDERS
}

/// `RegistryAccess.lookupOrThrow(Registries.ENCHANTMENT_PROVIDER).getValue(key)`
pub fn get(id: &str) -> Option<&'static EnchantmentProvider> {
    let reg = registry();
    if let Some(p) = reg.get(id) {
        return Some(p);
    }
    if !id.contains(':') {
        return reg.get(&format!("minecraft:{id}"));
    }
    None
}

/// `EnchantmentHelper.enchantItemFromProvider(itemStack, registry, provider,
/// difficulty, random)`: a missing
/// provider id is a no-op (`if (provider!= null)`).
pub fn enchant_item_from_provider(
    stack: &mut ItemStack,
    provider: &str,
    special_multiplier: f32,
    rng: &mut impl LootRng,
) {
    if let Some(p) = get(provider) {
        p.enchant(stack, rng, special_multiplier);
    }
}

/// `EnchantmentProvider.DIRECT_CODEC`'s dispatch on `type`
/// (`EnchantmentProviderTypes.bootstrap`).
pub fn parse_provider(c: &mc_nbt::Compound) -> Option<EnchantmentProvider> {
    let ty = c.get_str("type")?;
    let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
    match ty {
        // `SingleEnchantment.CODEC`.
        "single" => Some(EnchantmentProvider::Single {
            enchantment: c.get_str("enchantment")?.to_string(),
            level: parse_int_provider(c.get("level")?)?,
        }),
        // `EnchantmentsByCost.CODEC`.
        "by_cost" => Some(EnchantmentProvider::ByCost {
            enchantments: parse_holder_set(c.get("enchantments")?),
            cost: parse_int_provider(c.get("cost")?)?,
        }),
        // `EnchantmentsByCostWithDifficulty.CODEC`.
        "by_cost_with_difficulty" => Some(EnchantmentProvider::ByCostWithDifficulty {
            enchantments: parse_holder_set(c.get("enchantments")?),
            min_cost: int_field(c, "min_cost")?,
            max_cost_span: int_field(c, "max_cost_span")?,
        }),
        _ => None,
    }
}

/// A `HolderSet<Enchantment>` reference list: a bare id, a `#tag`, or a list
/// of either. Tags are expanded through the synced tag table, so the cost
/// providers see concrete ids (`HolderSet::stream`).
fn parse_holder_set(tag: &Tag) -> Vec<String> {
    let raw: Vec<String> = match tag {
        Tag::String(s) => vec![s.clone()],
        Tag::List(l) => l.iter().filter_map(|t| t.as_str().map(String::from)).collect(),
        Tag::Compound(c) => c.get_str("id").map(|s| vec![s.to_string()]).unwrap_or_default(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for name in raw {
        let Some(tag_name) = name.strip_prefix('#') else {
            out.push(name);
            continue;
        };
        // `minecraft:enchantment` tag ids are SYNCHRONIZED-registry indices
        // (`Enchantment.STREAM_CODEC`'s holder ids), so the name lookup goes
        // through `synced`, not the raw `registries.json` table.
        if let Some(ids) = mc_data::tags::sorted("minecraft:enchantment", tag_name) {
            for &id in ids {
                if let Some(n) = synced_entry_name("minecraft:enchantment", id) {
                    out.push(n.to_string());
                }
            }
        }
    }
    out
}

/// A JSON integer field: `mc_nbt::json::json_to_nbt` narrows to the smallest
/// A JSON integer field: `mc_nbt::json::json_to_nbt` narrows to the smallest
/// NBT number type (`JsonOps.convertTo`), so `Compound::get_int`'s `Tag::Int`
/// check misses the usual `Byte`.
fn int_field(c: &mc_nbt::Compound, key: &str) -> Option<i32> {
    match c.get(key)? {
        Tag::Byte(v) => Some(*v as i32),
        Tag::Short(v) => Some(*v as i32),
        Tag::Int(v) => Some(*v),
        Tag::Long(v) => Some(*v as i32),
        _ => None,
    }
}

/// The name of synchronized-registry entry `id` (`mc_data::synced`'s `entries`
/// list is the wire order, so index == id).
fn synced_entry_name(registry: &str, id: u16) -> Option<&'static str> {
    let reg = mc_data::synced::ALL.iter().find(|r| r.name == registry)?;
    reg.entries.get(id as usize).copied()
}

/// `IntProviders.CODEC` — `Codec.either(Codec.INT, INT_PROVIDER_TYPE
/// .byNameCodec().dispatch(...))`: a bare int is
/// a `ConstantInt`.
pub fn parse_int_provider(tag: &Tag) -> Option<IntProvider> {
    match tag {
        // `mc_nbt::json::json_to_nbt` narrows a JSON integer to the smallest
        // NBT type (`JsonOps.convertTo`: byte → short → int → long), so a
        // `"level": 1` arrives as a `Byte`.
        Tag::Byte(v) => Some(IntProvider::Constant(*v as i32)),
        Tag::Short(v) => Some(IntProvider::Constant(*v as i32)),
        Tag::Int(v) => Some(IntProvider::Constant(*v)),
        Tag::Long(v) => Some(IntProvider::Constant(*v as i32)),
        Tag::Compound(c) => {
            let ty = c.get_str("type").unwrap_or("minecraft:constant");
            let ty = ty.strip_prefix("minecraft:").unwrap_or(ty);
            Some(match ty {
                "constant" => IntProvider::Constant(int_field(c, "value")?),
                "uniform" => IntProvider::Uniform {
                    min_inclusive: int_field(c, "min_inclusive")?,
                    max_inclusive: int_field(c, "max_inclusive")?,
                },
                "biased_to_bottom" => IntProvider::BiasedToBottom {
                    min_inclusive: int_field(c, "min_inclusive")?,
                    max_inclusive: int_field(c, "max_inclusive")?,
                },
                "clamped" => IntProvider::Clamped {
                    source: Box::new(parse_int_provider(c.get("source")?)?),
                    min_inclusive: int_field(c, "min_inclusive")?,
                    max_inclusive: int_field(c, "max_inclusive")?,
                },
                "trapezoid" => IntProvider::Trapezoid {
                    min: int_field(c, "min")?,
                    max: int_field(c, "max")?,
                    plateau: int_field(c, "plateau")?,
                },
                "clamped_normal" => IntProvider::ClampedNormal {
                    mean: c.get("mean").and_then(Tag::as_f64)? as f32,
                    deviation: c.get("deviation").and_then(Tag::as_f64)? as f32,
                    min_inclusive: int_field(c, "min_inclusive")?,
                    max_inclusive: int_field(c, "max_inclusive")?,
                },
                "weighted_list" => {
                    let list = c.get_list("distribution")?;
                    let mut distribution = Vec::with_capacity(list.len());
                    for entry in list.iter() {
                        let entry = entry.as_compound()?;
                        let provider = entry.get("data").and_then(parse_int_provider)?;
                        distribution.push((provider, int_field(entry, "weight").unwrap_or(1)));
                    }
                    IntProvider::WeightedList { distribution }
                }
                _ => return None,
            })
        }
        _ => None,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::item::DataComponentPatch;

    /// Deterministic RNG for the pinned-draw assertions: a queue of floats
    /// and ints in draw order.
    struct PinnedRng {
        floats: Vec<f32>,
        ints: Vec<i32>,
        fi: usize,
        ii: usize,
        drawn_ints: Vec<i32>,
    }

    impl PinnedRng {
        fn new(floats: Vec<f32>, ints: Vec<i32>) -> Self {
            Self { floats, ints, fi: 0, ii: 0, drawn_ints: Vec::new() }
        }
    }

    impl LootRng for PinnedRng {
        fn next_f32(&mut self) -> f32 {
            let v = self.floats.get(self.fi).copied().unwrap_or(0.5);
            self.fi += 1;
            v
        }
        fn next_i32(&mut self, bound: i32) -> i32 {
            let v = self.ints.get(self.ii).copied().unwrap_or(0) % bound.max(1);
            self.ii += 1;
            self.drawn_ints.push(v);
            v
        }
        fn next_bool(&mut self) -> bool {
            false
        }
    }

    fn stack(name: &str) -> ItemStack {
        ItemStack {
            item: mc_data::item::Item::from_name(name).expect("item"),
            count: 1,
            patch: DataComponentPatch::default(),
        }
    }

    fn levels(stack: &ItemStack) -> Vec<(String, i32)> {
        let Some(mc_protocol::item::DataComponent::Enchantments(list)) =
            stack.patch.get_named("enchantments")
        else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|(id, lv)| {
                synced_entry_name("minecraft:enchantment", *id as u16)
                    .map(|n| (n.to_string(), *lv))
            })
            .collect()
    }

    /// Every vanilla `enchantment_provider` file decodes: the seven entries
    /// of `VanillaEnchantmentProviders`, with the record shapes
    /// `EnchantmentProviderTypes.bootstrap` dispatches on.
    #[test]
    fn every_vanilla_provider_decodes() {
        let reg = registry();
        assert_eq!(reg.len(), 7, "seven vanilla providers");
        for id in [
            "minecraft:mob_spawn_equipment",
            "minecraft:pillager_spawn_crossbow",
            "minecraft:raid/pillager_post_wave_3",
            "minecraft:raid/pillager_post_wave_5",
            "minecraft:raid/vindicator",
            "minecraft:raid/vindicator_post_wave_5",
            "minecraft:enderman_loot_drop",
        ] {
            assert!(get(id).is_some(), "{id} is in the registry");
        }
        // `RAID_VINDICATOR` / `RAID_VINDICATOR_POST_WAVE_5`
        // sharpness 1 / 2.
        assert_eq!(
            get("minecraft:raid/vindicator"),
            Some(&EnchantmentProvider::Single {
                enchantment: "minecraft:sharpness".into(),
                level: IntProvider::Constant(1),
            })
        );
        assert_eq!(
            get("minecraft:raid/vindicator_post_wave_5"),
            Some(&EnchantmentProvider::Single {
                enchantment: "minecraft:sharpness".into(),
                level: IntProvider::Constant(2),
            })
        );
        // `RAID_PILLAGER_POST_WAVE_3` / `_5`: quick_charge 1 / 2.
        assert_eq!(
            get("minecraft:raid/pillager_post_wave_3"),
            Some(&EnchantmentProvider::Single {
                enchantment: "minecraft:quick_charge".into(),
                level: IntProvider::Constant(1),
            })
        );
        // `MOB_SPAWN_EQUIPMENT`: by_cost_with_difficulty over
        // `#minecraft:on_mob_spawn_equipment`, min 5, span 17.
        match get("minecraft:mob_spawn_equipment").expect("provider") {
            EnchantmentProvider::ByCostWithDifficulty { enchantments, min_cost, max_cost_span } => {
                assert!(!enchantments.is_empty(), "the tag expands to concrete ids");
                assert!(enchantments.iter().all(|n| n.starts_with("minecraft:")));
                assert_eq!((*min_cost, *max_cost_span), (5, 17));
            }
            other => panic!("wrong shape: {other:?}"),
        }
    }

    /// `SingleEnchantment.enchant`: the
    /// sampled level is clamped to `[getMinLevel, getMaxLevel]` and written
    /// through `ItemEnchantments.Mutable.upgrade`.
    #[test]
    fn a_single_provider_writes_the_clamped_level() {
        let mut s = stack("minecraft:iron_axe");
        let mut rng = PinnedRng::new(Vec::new(), Vec::new());
        // sharpness max_level is 5 (`minecraft:sharpness`, definition
        // `max_level: 5`), so a constant 2 lands as 2.
        get("minecraft:raid/vindicator_post_wave_5")
            .expect("provider")
            .enchant(&mut s, &mut rng, 0.0);
        assert_eq!(levels(&s), vec![("minecraft:sharpness".to_string(), 2)]);

        // A level above the definition's max clamps down.
        let mut s = stack("minecraft:crossbow");
        let p = EnchantmentProvider::Single {
            enchantment: "minecraft:quick_charge".into(),
            level: IntProvider::Constant(99),
        };
        p.enchant(&mut s, &mut rng, 0.0);
        let max = mc_rules::enchant::registry()
            .get("minecraft:quick_charge")
            .map(|d| d.max_level)
            .expect("quick_charge is registered");
        assert_eq!(levels(&s), vec![("minecraft:quick_charge".to_string(), max)]);

        // `upgrade` keeps the maximum: a second, lower write is a no-op.
        p.enchant(&mut s, &mut rng, 0.0);
        let p1 = EnchantmentProvider::Single {
            enchantment: "minecraft:quick_charge".into(),
            level: IntProvider::Constant(1),
        };
        p1.enchant(&mut s, &mut rng, 0.0);
        assert_eq!(
            levels(&s),
            vec![("minecraft:quick_charge".to_string(), max)],
            "ItemEnchantments.Mutable.upgrade keeps the max"
        );
    }

    /// `EnchantmentHelper.updateEnchantments` reads the component
    /// through the item's own defaults when the patch has none: every vanilla
    /// item ships `"minecraft:enchantments": {}`, so the guard is true for
    /// every real stack and a provider write always lands.
    #[test]
    fn the_enchantments_component_is_source_from_the_item_defaults() {
        let s = stack("minecraft:stick");
        assert!(s.patch.get_named("enchantments").is_none(), "no patch write yet");
        assert!(
            has_enchantments_component(&s),
            "the item's generated defaults carry `enchantments: {{}}`"
        );
        // A book reads `stored_enchantments`.
        let book = stack("minecraft:enchanted_book");
        assert!(has_enchantments_component(&book));
        let mut book = book;
        let mut rng = PinnedRng::new(Vec::new(), Vec::new());
        get("minecraft:raid/vindicator")
            .expect("provider")
            .enchant(&mut book, &mut rng, 0.0);
        assert!(
            book.patch.get_named("stored_enchantments").is_some(),
            "an enchanted book's provider write goes to `stored_enchantments`"
        );
    }

    /// A missing provider id is the vanilla `if (provider!= null)` no-op
    #[test]
    fn an_unknown_provider_is_a_noop() {
        let mut s = stack("minecraft:iron_axe");
        let mut rng = PinnedRng::new(Vec::new(), Vec::new());
        enchant_item_from_provider(&mut s, "minecraft:does_not_exist", 0.0, &mut rng);
        assert_eq!(levels(&s), Vec::new());
    }

    /// `IntProviders.CODEC`'s bare-int arm is a `ConstantInt`
    /// the record form carries its `type`.
    #[test]
    fn int_providers_decode_both_codec_forms() {
        assert_eq!(
            parse_int_provider(&Tag::Int(2)),
            Some(IntProvider::Constant(2)),
            "a bare int is ConstantInt"
        );
        let c = mc_nbt::snbt::parse("{type:\"minecraft:uniform\",min_inclusive:1,max_inclusive:3}")
            .expect("snbt");
        assert_eq!(
            parse_int_provider(&c),
            Some(IntProvider::Uniform { min_inclusive: 1, max_inclusive: 3 })
        );
        let c = mc_nbt::snbt::parse("{type:\"minecraft:constant\",value:7}").expect("snbt");
        assert_eq!(parse_int_provider(&c), Some(IntProvider::Constant(7)));
        // A `clamped` wrapper nests its source.
        let c = mc_nbt::snbt::parse(
            "{type:\"minecraft:clamped\",source:{type:\"minecraft:uniform\",min_inclusive:1,max_inclusive:9},min_inclusive:2,max_inclusive:4}",
        )
        .expect("snbt");
        let p = parse_int_provider(&c).expect("clamped");
        // Clamping runs at sample time: every draw lands in [2, 4].
        let mut rng = PinnedRng::new(Vec::new(), vec![8, 0, 8, 0]);
        for _ in 0..2 {
            let v = p.sample(&mut rng);
            assert!((2..=4).contains(&v), "ClampedInt.sample clamps (got {v})");
        }
    }

    /// `Mth.randomBetweenInclusive` is
    /// `nextInt(max - min + 1) + min` — the bound the draw is taken against.
    #[test]
    fn uniform_draws_against_the_inclusive_span() {
        let p = IntProvider::Uniform { min_inclusive: 3, max_inclusive: 7 };
        let mut rng = PinnedRng::new(Vec::new(), vec![4]);
        assert_eq!(p.sample(&mut rng), 7, "3 + 4");
        assert_eq!(rng.drawn_ints, vec![4]);
    }
}
