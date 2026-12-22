//! `mc-loot` — data-driven evaluation of vanilla loot tables for block and
//! entity drops.
//!
//! Ports `net.minecraft.world.level.storage.loot.*` (26.3) for two param
//! sets: `LootContextParamSets.BLOCK` (block drops) and
//! `LootContextParamSets.ENTITY` (mob drops — this_entity, origin,
//! damage_source, attacking_entity, direct_attacking_entity,
//! last_damage_player). All 1201 vanilla
//! `data/minecraft/loot_table/blocks/*.json` and all 109
//! `data/minecraft/loot_table/entities/**/*.json` files (sheep color
//! subtables included) are loaded at runtime via
//! `mc_data::resolve_asset_path("loot/...", ...)`,
//! plus the 22 `data/minecraft/loot_table/shearing/**` tables
//! (`Sheep.shear`/`MushroomCow` shear drops) and the 56
//! `data/minecraft/loot_table/chests/**` tables
//! (`RandomizableContainer.unpackLootTable`, `ContainerEntity
//! .unpackChestVehicleLootTable`) and the five
//! `data/minecraft/loot_table/spawners/**` tables
//! (`TrialSpawner.ejectReward`, `TrialSpawnerConfigs.lootTablesToEject`).
//!
//! # Model
//!
//! ```text
//! LootTable { pools: [LootPool { rolls, bonus_rolls, conditions, entries,
//!                                functions }], functions }
//! ```
//! Evaluation mirrors `LootTable.getRandomItemsRaw` → `LootPool.
//! addRandomItems` → `addRandomItem`: per roll, entries expand (composites
//! `alternatives`/`group`/`sequence` behave per `ComposableEntryContainer`),
//! a singleton leaf is picked weighted (`floor(weight + quality*luck)`), the
//! base stack is created, and it flows through leaf → pool → table functions
//! before `createStackSplitter` splits oversized stacks.
//!
//! # Harvest gating
//!
//! Vanilla decides *whether drops happen at all* in
//! `ServerPlayerGameMode.destroyBlock` via `Player.hasCorrectToolForDrops`
//! (`!state.requiresCorrectToolForDrops() || tool.isCorrectToolForDrops`) —
//! `block_drops` applies the same gate for player-style breaks
//! (`tool: Some(..)`, `explosion_radius: None`). The data for
//! `requiresCorrectToolForDrops` isn't in `mc-data`, so we ship a table dumped
//! from the vanilla block registry (see `tools/extractor/gen_loot.js`); the
//! tool side is the `minecraft:tool` component (patch or item defaults).
//! Non-player paths (`dropResources`, `onExplosionHit`) are ungated, matching
//! vanilla.
//!
//! # Enchantments
//!
//! data component (`ItemEnchantments` on the wire = `(enchantment id,
//! level)` pairs; ids are plain `minecraft:enchantment` synced-registry
//! indices — `Enchantment.STREAM_CODEC` is `holderRegistry`).

#![forbid(unsafe_code)]

mod eval;
mod model;
mod predicates;
mod tool;
mod trade;
pub mod enchant_provider;
pub use trade::{ExplorationMap, ExplorerMaps, NoOrigin};
mod xp;

use std::sync::LazyLock;

use mc_data::block::BlockState;
use mc_data::pack::{utf8_strip_bom, PackStack, MAX_ENTRY_BYTES};
use mc_protocol::item::ItemStack;
use rustc_hash::FxHashMap;

pub use eval::{set_component_decoder, set_smelting_lookup, ComponentDecoder, SmeltingLookup};
pub use eval::{
    set_reference_accepts,
    add_enchantment, enchantment_level, number_get_float, number_get_float_in_context, number_get_int,
    number_get_int_for_block_state, number_get_int_in_context, strip_named_enchants,
    ActiveEffect,
    DamageSourceInfo, EntityEquipment, EntityFlagsState, EntityInfo, EquippedItem, Eval,
    LootContext, LootRng, RaiderState, PRESENT_ENTITY, EMPTY_STACK,
};
pub use tool::{
    can_destroy_blocks_in_creative, has_correct_tool_for_drops, is_correct_tool_for_drops,
    requires_correct_tool_for_drops, tool_damage_per_block, tool_mining_speed,
};
pub use xp::{base_experience_reward, process_block_experience, should_drop_experience};
pub use eval::{
    conditions_match, damage_predicate_matches, damage_source_matches, entity_predicate_matches,
    item_predicate_matches, location_predicate_matches, stack_damage_value, stack_max_damage,
};
pub use eval::{block_predicate_matches, mob_effects_match, state_properties_match};
pub use eval::{
    apply_item_modifier, vanilla_predicate, EntityComponentSource, EntityRole,
    EnvironmentAttributeLookup, ItemModifierLookup, PredicateLookup, PredicateResolve,
    ENTITY_SAVE_NBT,
};
pub use mc_rules::enchant::Enchantments;
pub use model::{parse_block_predicate, parse_item_modifier, parse_item_predicate, parse_table_with_providers};
pub use model::{context_provider_ids, context_provider_json};
pub use eval::{context_float_value, context_int_value};
pub use enchant_provider::{
    enchant_item_from_provider, get as enchantment_provider, parse_int_provider,
    parse_provider, registry as enchantment_provider_registry, EnchantmentProvider, IntProvider,
};
pub use trade::{
    debug_available_enchantments, debug_enchant_info, debug_enchant_randomly,
    debug_enchant_with_levels, debug_enchantable, debug_tag_entries,

    registry as trade_registry,
    registry_error as trade_registry_error, TradeCostDef, TradeDef, TradeModifier, TradeRegistry,
    TradeSetDef,
};
/// One datapack `predicate/*.json` document (`LootItemCondition.DIRECT_CODEC`).
pub fn parse_predicate_condition(json: &serde_json::Value) -> Result<model::LootCondition, model::ParseError> {
    model::parse_condition(json)
}

pub use predicates::{
    parse_condition_list, parse_damage_predicate_json, parse_damage_source_json, parse_distance_predicate_json,
    parse_double_bounds_json, parse_entity_predicate_json, parse_int_bounds_json, parse_item_predicate_json,
    parse_location_predicate_json, parse_mob_effects_json, parse_state_properties_json,
};
// 26.3 registry-reference decoders (used by the whole-corpus test and by server-side pack
// loading): a `minecraft:predicate` entry, a `minecraft:context_*_provider` entry, a
// `villager_trade` / `trade_set` / trade tag entry.
pub fn parse_predicate_entry(v: &serde_json::Value) -> Result<(), ParseError> {
    model::parse_condition(v).map(|_| ())
}

/// A `minecraft:context_int_provider`/`context_float_provider` entry
/// (`ContextIntProviders.DIRECT_CODEC`, `ContextFloatProviders.DIRECT_CODEC`): a bare number or
/// a dispatched provider object.
pub fn parse_context_provider(v: &serde_json::Value) -> Result<NumberProvider, ParseError> {
    model::parse_number_provider_pub(v)
}

/// One `minecraft:villager_trade` entry (`VillagerTrade.CODEC`).
pub fn parse_trade_entry(v: &serde_json::Value) -> Result<(), String> {
    trade::parse_trade_entry(v)
}

/// One `minecraft:trade_set` entry (`TradeSet.CODEC`).
pub fn parse_trade_set_entry(v: &serde_json::Value) -> Result<(), String> {
    trade::parse_trade_set_entry(v)
}

/// One `tags/villager_trade/*` file (`TagFile` values).
pub fn parse_trade_tag(v: &serde_json::Value) -> Result<(), String> {
    trade::parse_trade_tag(v)
}

/// One `minecraft:enchantment_provider` entry, as an NBT compound (the codec is an NBT-shaped
/// dispatch).
pub use enchant_provider::parse_provider as parse_enchantment_provider;

pub use model::{parse_slot_source, SlotSource};
pub use model::{
    parse_condition,
    parse_table, BonusFormula, BlockPredicate, Bounds, DamagePredicate, DamageSourcePredicate,
    DistancePredicate, EffectInstancePredicate, EntityPredicate, EntityTarget, EnchantmentSubPredicate,
    ContainerKind, Entry, EquipSlot, FlagField, ItemPredicate, ItemSet, LevelBasedValue,
    LocationPredicate, LootCondition, LootFunction, LootPool, LootTable, NestedTable, NestedTableData,
    NumberProvider, ParseError, PositionBounds, PropValue, PropertyMatcher, Singleton,
    TagCheck, TagEntryData, TypeSpecificPredicate,
};

/// Loot table registry: either the process-wide vanilla set (`is_vanilla_root`) or
/// a lazy zero-copy datapack overlay (`use_vanilla: true`) whose
/// `overrides` map holds only pack-added/overridden tables (`Some(table)`) and
/// `pack.mcmeta` `filter.block` tombstones (`None`).
pub struct LootTables {
    /// True for the singleton `VANILLA` table itself.
    is_vanilla_root: bool,
    /// True when lookups fall through to `LootTables::vanilla()` (resolved lazily
    /// on first access so constructing a default/overlay registry never forces
    /// eager parsing of all ~1,400 vanilla loot JSON files).
    use_vanilla: bool,
    /// True when `overrides` contains any `minecraft:blocks/*` key (gates the O(1)
    /// `VANILLA_BLOCK_LUT` fast-path in [`Self::for_block`]).
    has_block_overrides: bool,
    overrides: FxHashMap<String, Option<LootTable>>,
}

pub(crate) mod tables_data {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    pub(crate) struct ContextProvidersAssets {
        pub context_int_providers: &'static [(&'static str, &'static str)],
        pub context_float_providers: &'static [(&'static str, &'static str)],
    }

    static SMELTING: OnceLock<Box<[(Box<str>, Box<str>)]>> = OnceLock::new();
    static CONTEXT_PROVIDERS: OnceLock<ContextProvidersAssets> = OnceLock::new();

    fn walk_json(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), mc_data::DataError> {
        let entries = fs::read_dir(dir)
            .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", dir.display())))?;
        for entry in entries {
            let p = entry
                .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", dir.display())))?
                .path();
            if p.is_dir() {
                walk_json(&p, out)?;
            } else if p.extension().is_some_and(|e| e == "json") {
                out.push(p);
            }
        }
        Ok(())
    }

    fn collect_dir(
        dir: &Path,
        prefix: &str,
        sep: char,
        out: &mut Vec<(String, String)>,
    ) -> Result<(), mc_data::DataError> {
        let mut files = Vec::new();
        walk_json(dir, &mut files)?;
        files.sort();
        for path in files {
            let rel = path
                .strip_prefix(dir)
                .map_err(|e| mc_data::DataError(format!("{}: {e}", path.display())))?
                .with_extension("")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&path)
                .map_err(|e| mc_data::DataError(format!("read `{}`: {e}", path.display())))?;
            out.push((format!("{prefix}{sep}{rel}"), text));
        }
        Ok(())
    }

    fn leak_rows(mut rows: Vec<(String, String)>) -> &'static [(&'static str, &'static str)] {
        rows.sort();
        let leaked: Vec<(&'static str, &'static str)> = rows
            .into_iter()
            .map(|(k, v)| {
                (
                    &*Box::leak(k.into_boxed_str()),
                    &*Box::leak(v.into_boxed_str()),
                )
            })
            .collect();
        Box::leak(leaked.into_boxed_slice())
    }

    fn loot_path(sub: &str) -> Result<PathBuf, mc_data::DataError> {
        mc_data::resolve_asset_path(
            &format!("loot/{sub}"),
            Some(&format!("crates/loot/assets/{sub}")),
        )
    }

    /// Validates that the runtime loot asset directories exist without eagerly
    /// reading or leaking raw JSON strings into process-global memory.
    pub(crate) fn init() -> Result<(), mc_data::DataError> {
        let _ = loot_path("blocks")?;
        let _ = loot_path("smelting.json")?;
        Ok(())
    }

    pub(crate) fn load_tables() -> Result<Vec<(String, String)>, mc_data::DataError> {
        let mut table_rows = Vec::new();
        for (sub, prefix) in [
            ("blocks", "minecraft:blocks"),
            ("entities", "minecraft:entities"),
            ("gameplay", "minecraft:gameplay"),
            ("shearing", "minecraft:shearing"),
            ("harvest", "minecraft:harvest"),
            ("till", "minecraft:till"),
            ("chests", "minecraft:chests"),
            ("spawners", "minecraft:spawners"),
            ("archaeology", "minecraft:archaeology"),
            ("dispensers", "minecraft:dispensers"),
            ("pots", "minecraft:pots"),
            ("charged_creeper", "minecraft:charged_creeper"),
            ("equipment", "minecraft:equipment"),
            ("carve", "minecraft:carve"),
            ("brush", "minecraft:brush"),
            ("barrels", "minecraft:barrels"),
        ] {
            collect_dir(&loot_path(sub)?, prefix, '/', &mut table_rows)?;
        }
        table_rows.sort();
        Ok(table_rows)
    }

    pub(crate) fn load_predicates() -> Result<Vec<(String, String)>, mc_data::DataError> {
        let mut predicates = Vec::new();
        collect_dir(&loot_path("predicate")?, "minecraft", ':', &mut predicates)?;
        predicates.sort();
        Ok(predicates)
    }

    pub(crate) fn load_enchantment_providers() -> Result<Vec<(String, String)>, mc_data::DataError> {
        let mut providers = Vec::new();
        collect_dir(&loot_path("enchantment_provider")?, "minecraft", ':', &mut providers)?;
        providers.sort();
        Ok(providers)
    }

    pub(crate) fn load_trade_assets(
    ) -> Result<(Vec<(String, String)>, Vec<(String, String)>, Vec<(String, String)>), mc_data::DataError>
    {
        let mut trades = Vec::new();
        collect_dir(&loot_path("trades")?, "minecraft", '/', &mut trades)?;
        trades.sort();

        let mut trade_sets = Vec::new();
        collect_dir(&loot_path("trade_sets")?, "minecraft", '/', &mut trade_sets)?;
        trade_sets.sort();

        let mut trade_tags = Vec::new();
        collect_dir(&loot_path("trade_tags")?, "minecraft", '/', &mut trade_tags)?;
        trade_tags.sort();

        Ok((trades, trade_sets, trade_tags))
    }

    pub(crate) fn smelting() -> &'static [(Box<str>, Box<str>)] {
        SMELTING.get_or_init(|| {
            let smelt_path = loot_path("smelting.json")
                .unwrap_or_else(|e| panic!("failed to locate smelting.json: {e}"));
            let smelt_text = fs::read_to_string(&smelt_path)
                .unwrap_or_else(|e| panic!("read `{}`: {e}", smelt_path.display()));
            let smelt_val: serde_json::Value = serde_json::from_str(&smelt_text)
                .unwrap_or_else(|e| panic!("parse `{}`: {e}", smelt_path.display()));
            let smelt_obj = smelt_val
                .as_object()
                .unwrap_or_else(|| panic!("`{}` must be a JSON object", smelt_path.display()));
            let mut rows: Vec<(Box<str>, Box<str>)> = Vec::with_capacity(smelt_obj.len());
            for (k, v) in smelt_obj {
                let res = v
                    .as_str()
                    .unwrap_or_else(|| panic!("smelting result for `{k}` must be a string"));
                rows.push((k.clone().into_boxed_str(), res.into()));
            }
            rows.sort();
            rows.into_boxed_slice()
        })
    }

    pub(crate) fn context_providers() -> &'static ContextProvidersAssets {
        CONTEXT_PROVIDERS.get_or_init(|| {
            let mut context_int = Vec::new();
            collect_dir(
                &loot_path("context_int_provider").expect("context_int_provider path"),
                "minecraft",
                ':',
                &mut context_int,
            )
            .expect("load context_int_provider");

            let mut context_float = Vec::new();
            collect_dir(
                &loot_path("context_float_provider").expect("context_float_provider path"),
                "minecraft",
                ':',
                &mut context_float,
            )
            .expect("load context_float_provider");

            ContextProvidersAssets {
                context_int_providers: leak_rows(context_int),
                context_float_providers: leak_rows(context_float),
            }
        })
    }
}

/// Validates loot runtime data availability and initializes tool harvest flags.
pub fn init() -> Result<(), mc_data::DataError> {
    tables_data::init()?;
    tool::init()
}

static VANILLA: LazyLock<Result<LootTables, ParseError>> = LazyLock::new(|| {
    let tables = tables_data::load_tables()
        .map_err(|e| ParseError(format!("failed to load loot runtime data: {e}")))?;
    let mut overrides = FxHashMap::with_capacity_and_hasher(tables.len(), Default::default());
    for (name, json) in tables {
        let v: serde_json::Value = serde_json::from_str(&json)
            .map_err(|e| ParseError(format!("{name}: {e}")))?;
        overrides.insert(name, Some(parse_table(&v)?));
    }
    Ok(LootTables {
        is_vanilla_root: true,
        use_vanilla: false,
        has_block_overrides: false,
        overrides,
    })
});

/// O(1) lookup table from `Block.0` to vanilla `minecraft:blocks/*` [`LootTable`].
static VANILLA_BLOCK_LUT: LazyLock<Box<[Option<&'static LootTable>]>> = LazyLock::new(|| {
    let count = mc_data::block::Block::count();
    let mut lut = vec![None; count];
    if let Ok(vanilla) = LootTables::vanilla() {
        for id in 0..count {
            let state = mc_data::block::Block(id as u16).default_state();
            let key = format!("minecraft:blocks/{}", block_path(state));
            lut[id] = vanilla.overrides.get(&key).and_then(|s| s.as_ref());
        }
    }
    lut.into_boxed_slice()
});

#[inline]
fn map_has_block_override(overrides: &FxHashMap<String, Option<LootTable>>) -> bool {
    overrides
        .keys()
        .any(|k| k.starts_with("minecraft:blocks/") || k.starts_with("blocks/"))
}

impl Default for LootTables {
    fn default() -> Self {
        Self::vanilla_overlay()
    }
}

impl LootTables {
    /// All vanilla loot tables (lazy-parsed once, process-wide).
    pub fn vanilla() -> Result<&'static LootTables, &'static ParseError> {
        VANILLA.as_ref().map_err(|e| e)
    }

    /// Lazy zero-copy overlay over the vanilla loot tables with no pack overrides.
    /// Does not trigger parsing of `VANILLA` until the first lookup.
    pub fn vanilla_overlay() -> Self {
        Self {
            is_vanilla_root: false,
            use_vanilla: true,
            has_block_overrides: false,
            overrides: FxHashMap::default(),
        }
    }

    #[inline]
    fn vanilla_base(&self) -> Option<&'static LootTables> {
        if self.use_vanilla {
            Self::vanilla().ok()
        } else {
            None
        }
    }

    /// Overlay `overrides` (`Some(table)` to add/replace, `None` to mask a
    /// vanilla table) on top of the embedded vanilla tables without cloning
    /// vanilla entries.
    pub fn with_overlay(overrides: FxHashMap<String, Option<LootTable>>) -> Self {
        let has_block_overrides = map_has_block_override(&overrides);
        Self {
            is_vanilla_root: false,
            use_vanilla: true,
            has_block_overrides,
            overrides,
        }
    }

    /// Build a server loot-table overlay from an opened [`PackStack`], loading
    /// every `data/<ns>/loot_table/**/*.json` (plus pack-defined
    /// `context_int_provider` / `context_float_provider` documents for number
    /// provider resolution) and applying `pack.mcmeta` `filter.block` masks
    /// against the vanilla base.
    ///
    /// Malformed pack tables are logged and skipped rather than aborting load.
    pub fn load_from_stack(stack: &PackStack) -> Self {
        if stack.is_empty() {
            return Self::vanilla_overlay();
        }
        let base = Self::vanilla().ok();
        // Collect pack context number providers so custom loot tables can
        // reference pack-defined `context_int_provider` / `context_float_provider`.
        let mut extra_providers: FxHashMap<String, serde_json::Value> = FxHashMap::default();
        for layer in ["context_int_provider", "context_float_provider"] {
            let collected = stack.collect_latest_lenient(layer, "json", MAX_ENTRY_BYTES);
            for (id, bytes) in collected.entries {
                if let Ok(text) = utf8_strip_bom(bytes) {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        extra_providers.insert(id, v);
                    }
                }
            }
        }

        let collected = stack.collect_latest_lenient("loot_table", "json", MAX_ENTRY_BYTES);
        let mut keys: Vec<String> = collected.entries.keys().cloned().collect();
        keys.sort();
        let mut overrides = FxHashMap::with_capacity_and_hasher(keys.len(), Default::default());
        for id in keys {
            let Some(bytes) = collected.entries.get(&id) else {
                continue;
            };
            let text = match utf8_strip_bom(bytes.clone()) {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!("Failed to read loot_table {id}: invalid UTF-8: {e}");
                    // P2-19: tombstone failed override so it does not silently revert to vanilla.
                    overrides.insert(id, None);
                    continue;
                }
            };
            let json = match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("Failed to parse loot_table {id}: {e}");
                    overrides.insert(id, None);
                    continue;
                }
            };
            match parse_table_with_providers(&json, &extra_providers) {
                Ok(table) => {
                    overrides.insert(id, Some(table));
                }
                Err(e) => {
                    tracing::error!("Failed to parse loot_table {id}: {e}");
                    overrides.insert(id, None);
                }
            }
        }

        // Apply `pack.mcmeta` `filter.block` masks against vanilla tables not
        // re-provided by a higher-priority pack.
        if let Some(vanilla) = base {
            for (vid, _) in vanilla.iter() {
                if !overrides.contains_key(vid)
                    && stack.is_vanilla_filtered("loot_table", vid, "json")
                {
                    overrides.insert(vid.to_string(), None);
                }
            }
        }

        let has_block_overrides = map_has_block_override(&overrides);
        Self {
            is_vanilla_root: false,
            use_vanilla: base.is_some(),
            has_block_overrides,
            overrides,
        }
    }

    /// Number of pack overrides (adds, replacements, and filter tombstones).
    pub fn override_count(&self) -> usize {
        self.overrides.len()
    }

    /// `ResourceKey<LootTable>` lookup by full name (`minecraft:blocks/stone`,
    /// `custom:chests/boss`). Bare paths without `:` default to `minecraft:`.
    pub fn get(&self, name: &str) -> Option<&LootTable> {
        if !self.overrides.is_empty() {
            if let Some(slot) = self.overrides.get(name) {
                return slot.as_ref();
            }
            if !name.contains(':') {
                let full = format!("minecraft:{name}");
                if let Some(slot) = self.overrides.get(&full) {
                    return slot.as_ref();
                }
            }
        }
        if let Some(base) = self.vanilla_base() {
            if let Some(t) = base.get(name) {
                return Some(t);
            }
            if !name.contains(':') {
                return base.get(&format!("minecraft:{name}"));
            }
        }
        None
    }

    /// The table bound to this block state (`minecraft:blocks/<block path>`).
    /// O(1) LUT indexed by `Block.0` when no datapack overrides block tables.
    pub fn for_block(&self, state: BlockState) -> Option<&LootTable> {
        if !self.has_block_overrides && (self.is_vanilla_root || self.use_vanilla) {
            return VANILLA_BLOCK_LUT
                .get(state.block().0 as usize)
                .copied()
                .flatten();
        }
        self.get(&format!("minecraft:blocks/{}", block_path(state)))
    }

    /// The table bound to this entity type (`minecraft:entities/<type path>`).
    pub fn for_entity(&self, entity_type: &str) -> Option<&LootTable> {
        let path = entity_type.rsplit(':').next().unwrap_or(entity_type);
        self.get(&format!("minecraft:entities/{path}"))
    }

    /// The container table (preserves non-`minecraft:` namespaces; bare paths
    /// resolve to `minecraft:chests/<path>` unless already starting with `chests/`).
    pub fn for_chest(&self, name: &str) -> Option<&LootTable> {
        if let Some((ns, _)) = name.split_once(':') {
            if ns != "minecraft" {
                return self.get(name);
            }
        }
        let path = name.strip_prefix("minecraft:").unwrap_or(name);
        let full = if path.starts_with("chests/") {
            format!("minecraft:{path}")
        } else {
            format!("minecraft:chests/{path}")
        };
        self.get(&full)
    }

    /// Number of active tables in the merged view.
    pub fn len(&self) -> usize {
        let own = self.overrides.values().filter(|v| v.is_some()).count();
        let Some(base) = self.vanilla_base() else {
            return own;
        };
        let inherited = base
            .overrides
            .iter()
            .filter(|(k, v)| v.is_some() && !self.overrides.contains_key(k.as_str()))
            .count();
        own + inherited
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Iterate `(resource name, table)` across the merged view (pack overrides
    /// plus un-overridden/un-masked vanilla tables).
    pub fn iter(&self) -> impl Iterator<Item = (&str, &LootTable)> {
        let own = self
            .overrides
            .iter()
            .filter_map(|(k, v)| v.as_ref().map(|t| (k.as_str(), t)));
        let base_iter = self.vanilla_base().into_iter().flat_map(move |b| {
            b.overrides.iter().filter_map(move |(k, v)| {
                if self.overrides.contains_key(k.as_str()) {
                    None
                } else {
                    v.as_ref().map(|t| (k.as_str(), t))
                }
            })
        });
        own.chain(base_iter)
    }

    /// All active table ids in the merged view.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.iter().map(|(id, _)| id)
    }

    /// Named `random_sequence` declared by a block's loot table.
    pub fn block_random_sequence(&self, state: BlockState) -> Option<String> {
        self.for_block(state)?.random_sequence.clone()
    }

    /// Named `random_sequence` declared by an entity's loot table.
    pub fn entity_random_sequence(&self, entity_type: &str) -> Option<String> {
        self.for_entity(entity_type)?.random_sequence.clone()
    }

    /// Named `random_sequence` declared by an arbitrary named loot table.
    pub fn named_random_sequence(&self, name: &str) -> Option<String> {
        self.get(name)?.random_sequence.clone()
    }

    /// `LootTable.fill` resolving nested `loot_table` references against `self`.
    pub fn fill_table<R: LootRng>(
        &self,
        table: &LootTable,
        ctx: &LootContext<'_>,
        rng: &mut R,
        slots: &mut [ItemStack],
    ) {
        let mut stacks = eval_table_with_tables(table, ctx, Some(self), rng);
        distribute(&mut stacks, rng, slots);
    }

    /// [`Self::fill_table`] with a per-server enchantment registry.
    pub fn fill_table_with_enchantments<R: LootRng>(
        &self,
        table: &LootTable,
        ctx: &LootContext<'_>,
        enchantments: &mc_rules::enchant::Enchantments,
        rng: &mut R,
        slots: &mut [ItemStack],
    ) {
        let mut stacks =
            eval_table_with_tables_and_enchantments(table, ctx, Some(self), enchantments, rng);
        distribute(&mut stacks, rng, slots);
    }

    /// Evaluate a block's loot table against `self` with optional harvest gate,
    /// block-entity components, dynamic drops, and server registries.
    #[allow(clippy::too_many_arguments)]
    pub fn block_drops_full<R: LootRng>(
        &self,
        state: BlockState,
        tool: Option<&ItemStack>,
        explosion_radius: Option<f32>,
        this_entity: Option<&EntityInfo<'_>>,
        components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>>,
        dynamic_drop: Option<&dyn Fn(&str, &mut Vec<ItemStack>)>,
        enchantments: Option<&mc_rules::enchant::Enchantments>,
        item_modifiers: Option<&dyn ItemModifierLookup>,
        predicates: Option<&dyn PredicateLookup>,
        raining: Option<bool>,
        thundering: Option<bool>,
        day_time: Option<i64>,
        rng: &mut R,
        keep_empty: bool,
        harvest_gate: bool,
    ) -> Vec<ItemStack> {
        if harvest_gate
            && explosion_radius.is_none()
            && tool.is_some()
            && !has_correct_tool_for_drops(state, tool)
        {
            return Vec::new();
        }
        let Some(table) = self.for_block(state) else {
            return Vec::new();
        };
        let ctx = LootContext {
            block_state: Some(state),
            tool: match tool {
                Some(t) => Some(t),
                None => Some(&EMPTY_STACK),
            },
            this_entity,
            explosion_radius,
            block_entity_components: components,
            dynamic_drop,
            item_modifiers,
            predicates,
            raining,
            thundering,
            day_time,
            ..Default::default()
        };
        let mut eval = Eval::new(&ctx, Some(self), rng);
        if let Some(ench) = enchantments {
            eval = eval.with_enchantments(ench);
        }
        if keep_empty {
            eval = eval.with_keep_empty();
        }
        eval.eval(table)
    }

    /// Evaluate an entity's default loot table against `self`.
    pub fn entity_drops<R: LootRng>(
        &self,
        entity_type: &str,
        ctx: &LootContext<'_>,
        rng: &mut R,
    ) -> Vec<ItemStack> {
        let Some(table) = self.for_entity(entity_type) else {
            return Vec::new();
        };
        eval_table_with_tables(table, ctx, Some(self), rng)
    }

    /// Evaluate an arbitrary named loot table against `self`.
    pub fn named_table_drops<R: LootRng>(
        &self,
        name: &str,
        ctx: &LootContext<'_>,
        rng: &mut R,
    ) -> Vec<ItemStack> {
        let Some(table) = self.get(name) else {
            return Vec::new();
        };
        eval_table_with_tables(table, ctx, Some(self), rng)
    }

    /// Evaluate an arbitrary named loot table against `self` with a per-server
    /// enchantment registry.
    pub fn named_table_drops_with_enchantments<R: LootRng>(
        &self,
        name: &str,
        ctx: &LootContext<'_>,
        enchantments: &mc_rules::enchant::Enchantments,
        rng: &mut R,
    ) -> Vec<ItemStack> {
        let Some(table) = self.get(name) else {
            return Vec::new();
        };
        eval_table_with_tables_and_enchantments(table, ctx, Some(self), enchantments, rng)
    }

    /// Evaluate an arbitrary named loot table against `self`, keeping empty
    /// count-0 stacks for scatter-draw parity.
    pub fn named_table_drops_keep_empty<R: LootRng>(
        &self,
        name: &str,
        ctx: &LootContext<'_>,
        rng: &mut R,
    ) -> Vec<ItemStack> {
        let Some(table) = self.get(name) else {
            return Vec::new();
        };
        eval_table_with_tables_keep_empty(table, ctx, Some(self), rng)
    }

    /// Same as [`Self::named_table_drops_keep_empty`] with a per-server
    /// enchantment registry.
    pub fn named_table_drops_keep_empty_with_enchantments<R: LootRng>(
        &self,
        name: &str,
        ctx: &LootContext<'_>,
        enchantments: &mc_rules::enchant::Enchantments,
        rng: &mut R,
    ) -> Vec<ItemStack> {
        let Some(table) = self.get(name) else {
            return Vec::new();
        };
        Eval::new(ctx, Some(self), rng)
            .with_enchantments(enchantments)
            .with_keep_empty()
            .eval(table)
    }
}

/// Path of the vanilla `blocks/` loot table for `state`. A wall torch has no table of its
/// own: vanilla binds it to the standing torch's table (the oracle's
/// `D minecraft:blocks/redstone_torch` for a `redstone_wall_torch`).
pub fn block_path(state: BlockState) -> String {
    let name = state.block().name();
    let path = name.rsplit(':').next().unwrap_or(name);
    // `wallVariant(standingBlock,...)` overrides the loot table with the standing block's, so
    // wall banners, wall signs, hanging wall signs and coral wall fans drop like their standing forms.
    if let Some(base) = path.strip_suffix("_wall_banner") {
        return format!("{base}_banner");
    }
    if let Some(base) = path.strip_suffix("_wall_sign") {
        return format!("{base}_sign");
    }
    if let Some(base) = path.strip_suffix("_wall_hanging_sign") {
        return format!("{base}_hanging_sign");
    }
    if let Some(base) = path.strip_suffix("_wall_fan") {
        return format!("{base}_fan");
    }
    // `wallVariant(TORCH, true)` ( and the copper and redstone/soul forms): every `*_wall_torch` takes the
    // standing torch's loot table.
    if let Some(base) = path.strip_suffix("_wall_torch") {
        return format!("{base}_torch");
    }
    match path {
        "wall_torch" => "torch",
        other => other,
    }
    .to_string()
}

/// Normalize a resource name to `namespace:path` (`minecraft:` default).
fn ns_of(s: &str) -> String {
    if s.contains(':') {
        s.to_owned()
    } else {
        format!("minecraft:{s}")
    }
}

/// Evaluate a parsed table with a context.
///
/// Equivalent to `LootTable.getRandomItems(LootParams)` — full pool/entry/
/// function evaluation; returned stacks are already count-split to
/// `max_stack_size`.
pub fn eval_table<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    rng: &mut R,
) -> Vec<ItemStack> {
    eval_table_with_tables(table, ctx, None, rng)
}

/// Same, resolving `loot_table` entry references through `tables`. `R: LootRng`
/// (not `rand::Rng`) so `mc_random::RandomSource` can drive it; every `rand::Rng`
/// still qualifies through the blanket impl.
/// [`eval_table`] with the server's enchantment registry (vanilla set + pack
/// entries) — `enchant_randomly` resolves its ids (and `Enchantment.STREAM_CODEC`
/// indices) against it.
pub fn eval_table_with_enchantments<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    enchantments: &mc_rules::enchant::Enchantments,
    rng: &mut R,
) -> Vec<ItemStack> {
    Eval::new(ctx, None, rng).with_enchantments(enchantments).eval(table)
}

/// [`eval_table_with_tables`] with the server's enchantment registry.
pub fn eval_table_with_tables_and_enchantments<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    tables: Option<&LootTables>,
    enchantments: &mc_rules::enchant::Enchantments,
    rng: &mut R,
) -> Vec<ItemStack> {
    Eval::new(ctx, tables, rng).with_enchantments(enchantments).eval(table)
}

pub fn eval_table_with_tables<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    tables: Option<&LootTables>,
    rng: &mut R,
) -> Vec<ItemStack> {
    Eval::new(ctx, tables, rng).eval(table)
}

/// [`eval_table_with_tables`] for a `dropResources` or `dropFromBlockInteractLootTable` caller: the count-0 stacks
/// `LootTable.createStackSplitter` accepts stay in the list, and each still costs its
/// `popResource` scatter draws.
pub fn eval_table_with_tables_keep_empty<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    tables: Option<&LootTables>,
    rng: &mut R,
) -> Vec<ItemStack> {
    Eval::new(ctx, tables, rng).with_keep_empty().eval(table)
}

/// `LootTable.fill`: roll the table with `rng`,
/// then distribute the stacks over the container's empty slots in vanilla's
/// exact RNG order (`getAvailableSlots` → `Util.shuffle`,
/// `shuffleAndSplitItems` → `Util.shuffle`, pop from the end).
///
/// `rng` is the context random vanilla gets from `LootContext.getRandom()`:
/// the caller seeds it (`RandomSource.create(LootTableSeed)` for a non-zero
/// seed, the level random for 0). `slots` is the container surface
/// (`Container.getItem`/`setItem` over its fixed size).
pub fn fill_table<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    rng: &mut R,
    slots: &mut [ItemStack],
) {
    let tables = LootTables::vanilla().ok();
    let mut stacks = eval_table_with_tables(table, ctx, tables, rng);
    distribute(&mut stacks, rng, slots);
}

/// [`fill_table`] with the server's enchantment registry (vanilla set + pack entries): the
/// container paths roll with the same registry the rest of the server uses, so
/// `enchant_randomly` resolves pack ids and `enchanted_count_increase` reads pack levels.
pub fn fill_table_with_enchantments<R: LootRng>(
    table: &LootTable,
    ctx: &LootContext<'_>,
    enchantments: &mc_rules::enchant::Enchantments,
    rng: &mut R,
    slots: &mut [ItemStack],
) {
    let tables = LootTables::vanilla().ok();
    let mut stacks = eval_table_with_tables_and_enchantments(table, ctx, tables, enchantments, rng);
    distribute(&mut stacks, rng, slots);
}

/// `LootTable.fill`'s second half: the rolled stacks land in the
/// container's empty slots in vanilla's RNG order.
fn distribute<R: LootRng>(stacks: &mut Vec<ItemStack>, rng: &mut R, slots: &mut [ItemStack]) {
    // `getAvailableSlots` then `Util.shuffle`.
    let mut available: Vec<usize> = (0..slots.len()).filter(|i| slots[*i].is_empty()).collect();
    shuffle(&mut available, rng);
    shuffle_and_split_items(stacks, available.len(), rng);
    for stack in stacks.drain(..) {
        // Vanilla logs "Tried to over-fill a container" and stops.
        let Some(slot) = available.pop() else { break };
        slots[slot] = stack;
    }
}

/// `Util.shuffle(List, RandomSource)`: Fisher-Yates
/// from the back, `nextInt(i)` per step.
fn shuffle<T, R: LootRng>(list: &mut [T], rng: &mut R) {
    for i in (2..=list.len()).rev() {
        let swap_to = rng.next_i32(i as i32) as usize;
        list.swap(i - 1, swap_to.min(i - 1));
    }
}

/// `LootTable.shuffleAndSplitItems`: oversized
/// stacks are split while there is room left, then everything is shuffled.
fn shuffle_and_split_items<R: LootRng>(result: &mut Vec<ItemStack>, available_slots: usize, rng: &mut R) {
    let mut splittable: Vec<ItemStack> = Vec::new();
    let mut i = 0;
    while i < result.len() {
        let stack = result[i].clone();
        if stack.is_empty() {
            result.remove(i);
        } else if stack.count > 1 {
            splittable.push(stack);
            result.remove(i);
        } else {
            i += 1;
        }
    }
    while available_slots as i64 - result.len() as i64 - splittable.len() as i64 > 0
        && !splittable.is_empty()
    {
        // `Mth.nextInt(random, 0, splittableItems.size() - 1)`.
        let idx = mth_next_int(rng, 0, splittable.len() as i32 - 1) as usize;
        let mut stack = splittable.remove(idx.min(splittable.len() - 1));
        // `Mth.nextInt(random, 1, itemStack.getCount() / 2)`.
        let remove = mth_next_int(rng, 1, stack.count / 2).min(stack.count);
        // `ItemStack.split(remove)`.
        let mut copy = stack.clone();
        copy.count = remove;
        stack.count -= remove;
        if stack.count > 1 && rng.next_bool() {
            splittable.push(stack);
        } else if !stack.is_empty() {
            result.push(stack);
        }
        if copy.count > 1 && rng.next_bool() {
            splittable.push(copy);
        } else if !copy.is_empty() {
            result.push(copy);
        }
    }
    result.extend(splittable);
    shuffle(result, rng);
}

/// `Mth.nextInt(RandomSource, min, max)`.
fn mth_next_int<R: LootRng>(rng: &mut R, min: i32, max: i32) -> i32 {
    if min >= max {
        min
    } else {
        rng.next_i32(max - min + 1) + min
    }
}

/// The drops for breaking `state` with `tool` — the main entry point.
///
/// - `tool`: the breaking item; `None` = vanilla's `ItemStack.EMPTY` tool
///   param (non-player breaks, explosions). Enchantments are read from the
///   `minecraft:enchantments` component.
/// - `explosion_radius`: `Some(r)` for the `DESTROY_WITH_DECAY` explosion
///   path (`explosion_decay` / `survives_explosion` roll `1/radius`).
///
/// `THIS_ENTITY` is set to "present" (a breaker exists) — the common player /
/// projectile case; use [`LootContext`] + [`eval_table`] for full control
/// (e.g. piston breaks, where vanilla has no breaker and `entity_properties`
/// conditions fail).
///
/// Harvest gating mirrors vanilla's split (`ServerPlayerGameMode.
/// destroyBlock` → `Player.hasCorrectToolForDrops`):
/// - `tool: Some(stack)` + `explosion_radius: None` — a player-ish break:
///   drops only when `has_correct_tool_for_drops(state, tool)` (stone by hand
///   → nothing).
/// - `tool: None` or `explosion_radius: Some` — piston/decay/explosion paths
///   (`Block.dropResources`/`onExplosionHit`): no harvest check, vanilla
///   drops regardless of tool.
/// If you need the raw table evaluation without the gate, use [`eval_table`]
/// with a [`LootContext`] directly.
pub fn block_drops<R: LootRng>(
    state: BlockState,
    tool: Option<&ItemStack>,
    explosion_radius: Option<f32>,
    this_entity: Option<&EntityInfo<'_>>,
    rng: &mut R,
) -> Vec<ItemStack> {
    block_drops_with_components(state, tool, explosion_radius, this_entity, None, None, rng)
}

/// [`block_drops`] with a `block_entity` component source for
/// `copy_components` (`Block.getDrops(..., blockEntity, ...)` — e.g. the
/// shulker-box `container` transfer). `components` is called with a
/// component name (`minecraft:container`) and returns the decoded value.
pub fn block_drops_with_components<R: LootRng>(
    state: BlockState,
    tool: Option<&ItemStack>,
    explosion_radius: Option<f32>,
    this_entity: Option<&EntityInfo<'_>>,
    components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>>,
    dynamic_drop: Option<&dyn Fn(&str, &mut Vec<ItemStack>)>,
    rng: &mut R,
) -> Vec<ItemStack> {
    block_drops_split(state, tool, explosion_radius, this_entity, components, dynamic_drop, rng, false, true)
}

/// [`block_drops_with_components`] for `Block.dropResources` (the destroy and break paths): the count-0 stacks stay in
/// the list, so each one's `popResource` draws its scatter (see [`eval_table_with_tables_keep_empty`]).
pub fn block_drops_keep_empty_with_components<R: LootRng>(
    state: BlockState,
    tool: Option<&ItemStack>,
    explosion_radius: Option<f32>,
    this_entity: Option<&EntityInfo<'_>>,
    components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>>,
    dynamic_drop: Option<&dyn Fn(&str, &mut Vec<ItemStack>)>,
    rng: &mut R,
) -> Vec<ItemStack> {
    block_drops_split(state, tool, explosion_radius, this_entity, components, dynamic_drop, rng, true, true)
}

#[allow(clippy::too_many_arguments)]
fn block_drops_split<R: LootRng>(
    state: BlockState,
    tool: Option<&ItemStack>,
    explosion_radius: Option<f32>,
    this_entity: Option<&EntityInfo<'_>>,
    components: Option<&dyn Fn(&str) -> Option<mc_protocol::item::DataComponent>>,
    dynamic_drop: Option<&dyn Fn(&str, &mut Vec<ItemStack>)>,
    rng: &mut R,
    keep_empty: bool,
    harvest_gate: bool,
) -> Vec<ItemStack> {
    if harvest_gate && explosion_radius.is_none() && tool.is_some()
        && !has_correct_tool_for_drops(state, tool)
    {
        return Vec::new();
    }
    let ctx = LootContext {
        block_state: Some(state),
        tool: match tool {
            Some(t) => Some(t),
            None => Some(&EMPTY_STACK),
        },
        this_entity,
        attacker: None,
        explosion_radius,
        block_entity_components: components,
        dynamic_drop,
        block_at: None,
        luck: 0.0,
        enchantment_level: 0,
        ..Default::default()
    };
    let Ok(tables) = LootTables::vanilla() else {
        return Vec::new();
    };
    let Some(table) = tables.for_block(state) else {
        return Vec::new();
    };
    if keep_empty {
        eval_table_with_tables_keep_empty(table, &ctx, Some(tables), rng)
    } else {
        eval_table_with_tables(table, &ctx, Some(tables), rng)
    }
}

/// `BlockState.getDrops(LootParams)` (`Block.getDrops`): the block's loot table evaluated with the given tool stack
/// and without the harvest gate, for a breaker that is not a harvesting player. `Enderman.dropCustomDeathLoot`
///  drops its carried block with an enchanted fake diamond axe. The `ORIGIN` parameter is
/// not set: no block table in the vanilla data reads it.
pub fn block_get_drops<R: LootRng>(
    state: BlockState,
    tool: &ItemStack,
    this_entity: Option<&EntityInfo<'_>>,
    rng: &mut R,
) -> Vec<ItemStack> {
    block_drops_split(state, Some(tool), None, this_entity, None, None, rng, false, false)
}

/// The drops for killing `entity_type` — the entity-side entry point.
///
/// Equivalent to `Entity.dropFromLootTable(DamageSource, boolean)`
/// looks up the mob's `entities/<type>` table (the
/// caller resolves the sheep color subtable by setting the
/// `minecraft:sheep/color` component on `this_entity`, exactly as vanilla's
/// dispatch pool reads it) and evaluates with `tables` so nested
/// `loot_table` entries resolve.
///
/// The caller fills the `LootContextParamSets.ENTITY` params:
/// `this_entity` (required), `origin`, `damage_source`, `attacker`
/// (`damageSource.getEntity()`), `direct_attacker`
/// (`getDirectEntity()`), `attacking_player` (`lastHurtByPlayer`).
/// Missing optional params behave like vanilla's absent optional params
/// (predicates on them fail); missing `attacking_player` also fails
/// `killed_by_player`, matching `LootItemKilledByPlayerCondition`.
pub fn entity_drops<R: LootRng>(
    entity_type: &str,
    ctx: &LootContext<'_>,
    rng: &mut R,
) -> Vec<ItemStack> {
    let Ok(tables) = LootTables::vanilla() else {
        return Vec::new();
    };
    let Some(table) = tables.for_entity(entity_type) else {
        return Vec::new();
    };
    eval_table_with_tables(table, ctx, Some(tables), rng)
}

/// The drops of an arbitrary named table (``minecraft:charged_creeper/root``,
/// the composite a powered creeper rolls on its victim
/// `Creeper.killedEntity` → `dropFromLootTable(level, source, false,
/// BuiltInLootTables.CHARGED_CREEPER, …)`).
pub fn named_table_drops<R: LootRng>(
    name: &str,
    ctx: &LootContext<'_>,
    rng: &mut R,
) -> Vec<ItemStack> {
    let Ok(tables) = LootTables::vanilla() else {
        return Vec::new();
    };
    let Some(table) = tables.get(name) else {
        return Vec::new();
    };
    eval_table_with_tables(table, ctx, Some(tables), rng)
}

/// [`named_table_drops`] for a `dropFromBlockInteractLootTable` caller: count-0 stacks stay (see
/// [`eval_table_with_tables_keep_empty`]).
pub fn named_table_drops_keep_empty<R: LootRng>(
    name: &str,
    ctx: &LootContext<'_>,
    rng: &mut R,
) -> Vec<ItemStack> {
    let Ok(tables) = LootTables::vanilla() else {
        return Vec::new();
    };
    let Some(table) = tables.get(name) else {
        return Vec::new();
    };
    eval_table_with_tables_keep_empty(table, ctx, Some(tables), rng)
}

/// The named `random_sequence` the block's drop table declares (`LootTable.randomSequence`). `LootContext.Builder.create`
/// draws from the server's named sequence of that key when there is one, and from the level
/// random otherwise.
pub fn block_table_random_sequence(state: BlockState) -> Option<String> {
    let tables = LootTables::vanilla().ok()?;
    tables.for_block(state)?.random_sequence.clone()
}

/// [`block_table_random_sequence`] for `Entity.dropFromLootTable` (`entities/<type>`).
pub fn entity_table_random_sequence(entity_type: &str) -> Option<String> {
    let tables = LootTables::vanilla().ok()?;
    tables.for_entity(entity_type)?.random_sequence.clone()
}

/// [`block_table_random_sequence`] for an arbitrary named table (`named_table_drops`).
pub fn named_table_random_sequence(name: &str) -> Option<String> {
    let tables = LootTables::vanilla().ok()?;
    tables.get(name)?.random_sequence.clone()
}

#[cfg(test)]
mod block_lut_tests {
    use super::*;

    #[test]
    fn block_lut_matches_string_lookup_for_every_block() {
        let vanilla = LootTables::vanilla().expect("vanilla loot");
        let overlay = LootTables::vanilla_overlay();
        for id in 0..mc_data::block::Block::count() {
            let state = mc_data::block::Block(id as u16).default_state();
            let key = format!("minecraft:blocks/{}", block_path(state));
            let expected = vanilla.get(&key).map(|t| t as *const LootTable);
            assert_eq!(vanilla.for_block(state).map(|t| t as *const LootTable), expected);
            assert_eq!(overlay.for_block(state).map(|t| t as *const LootTable), expected);
        }
    }
}
