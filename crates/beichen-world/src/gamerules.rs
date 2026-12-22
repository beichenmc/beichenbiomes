//! `GameRules` store — vanilla `GameRules` subset used by Meetups.
//!
//! Vanilla anchors: `GameRules` (static rule keys + typed values),
//! `GameRuleIds` network ids. The server keeps booleans as 0/1 and the int
//! rules as their value; the `ClientboundGameEventPacket` game-rule change
//! event (type 2) carries `param` = new value (GameEventTypes).

use rustc_hash::FxHashMap;

/// All rules the server knows (Meetups subset + vanilla-adjacent kept for
/// `/gamerule` parity with the oracle).
pub const RULES: &[&str] = &[
    "pvp",
    "keep_inventory",
    "natural_health_regeneration",
    "advance_time",
    "advance_weather",
    "spawn_mobs",
    // `GameRules.SPAWN_MONSTERS` default true (`GameRules`) — the second
    // term of `ServerLevel.isSpawningMonsters` (`ServerLevel`).
    "spawn_monsters",
    "spawn_patrols",
    // `GameRules.RAIDS` (`GameRules`), default true.
    "raids",
    // `GameRules.SPAWN_PHANTOMS` default true (`GameRules`) — the
    // phantom spawner's gate (`PhantomSpawner`).
    "spawn_phantoms",
    // `GameRules.SPAWN_WARDENS` default true (`GameRules`) — the
    // sculk shrieker's `canRespond` gate (`SculkShriekerBlockEntity`).
    "spawn_wardens",
    // `GameRules.SPAWN_WANDERING_TRADERS` (`GameRules`), default true:
    // the `WanderingTraderSpawner.tick` gate (`WanderingTraderSpawner`).
    "spawn_wandering_traders",
    "fall_damage",
    "fire_damage",
    "fire_spread_radius_around_player",
    "show_death_messages",
    "immediate_respawn",
    "tnt_explodes",
    "tnt_explosion_drop_decay",
    "block_explosion_drop_decay",
    "mob_explosion_drop_decay",
    "mob_griefing",
    "universal_anger",
    "forgive_dead_players",
    "projectiles_can_break_blocks",
    "water_source_conversion",
    "lava_source_conversion",
    "max_entity_cramming",
    "random_tick_speed",
    // `GameRules.MAX_SNOW_ACCUMULATION_HEIGHT` (`GameRules`, default 1,
    // range 0..=8): the snow-layer cap `tickPrecipitation` accumulates to.
    "max_snow_accumulation_height",
    // `GameRules.MAX_COMMAND_SEQUENCE_LENGTH` (`GameRules`, default
    // 65536, min 1) — the `/execute` and command-block chain cap
    // (`CommandBlock.executeChain`, `CommandBlock`).
    "max_command_sequence_length",
    "locator_bar",
    "drowning_damage",
    "block_drops",
    "mob_drops",
    "entity_drops",
    "players_nether_portal_creative_delay",
    "spawner_blocks_work",
    "command_blocks_work",
    "players_nether_portal_default_delay",
    "show_advancement_messages",
    "players_sleeping_percentage",
    // `GameRules.MAX_BLOCK_MODIFICATIONS` (`GameRules`,
    // default 32768, min 1) — the `/clone` and `/fillbiome` area cap.
    "max_block_modifications",
    // `GameRules.PLAYER_MOVEMENT_CHECK` (`GameRules`, PLAYER
    // category, default true) — `shouldCheckPlayerMovement`'s outer gate
    // (`ServerGamePacketListenerImpl`).
    "player_movement_check",
    // `GameRules.ELYTRA_MOVEMENT_CHECK` (`GameRules`, default true) —
    // the 300 m/tick allowance for a gliding player.
    "elytra_movement_check",
    // `GameRules.ALLOW_ENTERING_NETHER_USING_PORTALS`
    // (`GameRules`, MISC, default true) — the
    // `ServerLevel.isAllowedToEnterPortal` gate (`ServerLevel`).
    "allow_entering_nether_using_portals",
];

/// Defaults matching vanilla (`GameRules` static initializers) except
/// `pvp` (Meetups default on) — vanilla has no `pvp` gamerule; Paper adds it.
/// Meetups config flips it off pre-PvP via command.
pub fn defaults() -> FxHashMap<String, i64> {
    let mut m = FxHashMap::default();
    for r in RULES {
        m.insert((*r).to_string(), vanilla_default(r));
    }
    m
}

/// `GameRules`' static-initializer default for `rule` — the value a fresh
/// vanilla level carries before any `/gamerule` write
/// (`GameRules` lava_source_conversion false,
/// water_source_conversion true, random_tick_speed 3, …). Hosts with no
/// rule store (the offline replay level) answer from here.
pub fn default_int(rule: &str) -> i64 {
    vanilla_default(rule)
}

/// Strip the vanilla `minecraft:` namespace prefix (`/gamerule
/// minecraft:keep_inventory` resolves to `keep_inventory`; vanilla rule
/// keys are namespaced and brigadier passes the resource location through).
pub fn unnamespace(rule: &str) -> &str {
    rule.split_once(':').map(|(_, r)| r).unwrap_or(rule)
}

/// Whether `rule` is a known rule name: a 26.3 registry id ([`VANILLA_RULES`]) or
/// one of the port's own names in [`RULES`]. A vanilla id the
/// port did not list (`reduced_debug_info`) was dropped here as "unknown", so
/// `parse_set` returned `None` and the write never happened.
pub fn is_rule(rule: &str) -> bool {
    let rule = unnamespace(rule);
    rule_type(rule).is_some() || RULES.contains(&rule)
}

/// `GameRuleCommand.setRule`'s pre-write compare (`GameRuleCommand`):
/// true when `value` parses to exactly the rule's current value, i.e. the value
/// vanilla this command refuses with `ERROR_GAME_RULE_NOT_SET`. An unparseable
/// or unknown value does NOT match (it fails later, with the parse error).
pub fn matches(map: &FxHashMap<String, i64>, rule: &str, value: &str) -> bool {
    let rule = unnamespace(rule);
    if !is_rule(rule) {
        return false;
    }
    let parsed = if is_int_rule(rule) {
        match value.parse::<i64>() {
            Ok(v) => v,
            Err(_) => return false,
        }
    } else {
        match value.to_ascii_lowercase().as_str() {
            "true" => 1,
            "false" => 0,
            _ => return false,
        }
    };
    let here = if is_int_rule(rule) {
        get_int(map, rule)
    } else {
        i64::from(get_bool(map, rule))
    };
    here == parsed
}

/// The integer-valued rules (`GameRules.registerInteger`), read from the 26.3
/// registry so every int rule parses as an int, not only the six listed before.
fn is_int_rule(rule: &str) -> bool {
    rule_type(rule) == Some(RuleType::Int)
}

/// `GameRules.getBoolean` — unknown rules read as 0.
pub fn get_bool(map: &FxHashMap<String, i64>, rule: &str) -> bool {
    let rule = unnamespace(rule);
    // `GameRules.get(RULE)` returns the registered rule's value, which starts at
    // the static-initializer default (`GameRules`); it never answers
    // "false" for a rule that exists and defaults true. An unset rule reads its
    // vanilla default. A second, hand-kept default list used to answer here and
    // fell back to 0 for every rule it did not name, so `send_command_feedback`,
    // `freeze_damage`, `spread_vines`, `forgive_dead_players`,
    // `ender_pearls_vanish_on_death`, `global_sound_events`,
    // `spectators_generate_chunks`, `command_block_output` and
    // `log_admin_commands` read false on a world that never wrote them.
    map.get(rule).copied().unwrap_or_else(|| vanilla_default(rule)) != 0
}

/// `GameRules.getInt`.
pub fn get_int(map: &FxHashMap<String, i64>, rule: &str) -> i64 {
    let rule = unnamespace(rule);
    map.get(rule).copied().unwrap_or_else(|| vanilla_default(rule))
}

/// `GameRules.getRule(...).setFromArgument` (bool form: "true"/"false").
/// Returns the parsed value, or `None` when the string is invalid.
pub fn parse_set(map: &mut FxHashMap<String, i64>, rule: &str, value: &str) -> Option<i64> {
    let rule = unnamespace(rule);
    if !is_rule(rule) {
        return None;
    }
    // Integer-valued rules (`GameRules.registerInteger`). Everything else
    // is boolean.
    let v = if is_int_rule(rule) {
        let v = value.parse::<i64>().ok()?;
        // `registerInteger(..., 100, 0)`: the minimum is 0 (GameRules).
        if rule == "players_sleeping_percentage" && v < 0 {
            return None;
        }
        // `registerInteger("max_block_modifications", …, 32768, 1)`
        // (`GameRules`): the minimum is 1.
        if rule == "max_block_modifications" && v < 1 {
            return None;
        }
        // `registerInteger("max_snow_accumulation_height", 1, 0, 8)`
        // (`GameRules`): 0 disables accumulation, 8 is the ceiling.
        if rule == "max_snow_accumulation_height" && !(0..=8).contains(&v) {
            return None;
        }
        v
    } else {
        match value.to_ascii_lowercase().as_str() {
            "true" => 1,
            "false" => 0,
            _ => return None,
        }
    };
    map.insert(rule.to_string(), v);
    Some(v)
}

/// `GameRule` display value ("true"/"false" or int).
pub fn display(map: &FxHashMap<String, i64>, rule: &str) -> String {
    let rule = unnamespace(rule);
    if is_int_rule(rule) {
        return get_int(map, rule).to_string();
    }
    get_bool(map, rule).to_string()
}
/// Typed rule-name constants — vanilla `GameRules` rule keys in our
/// snake_case form (callers use `get_bool(&server.gamerules, rules::X)`).
/// Strings match `RULES` exactly so `parse_set`/`display` keep working.
pub mod rules {
    pub const PVP: &str = "pvp";
    pub const KEEP_INVENTORY: &str = "keep_inventory";
    pub const NATURAL_HEALTH_REGENERATION: &str = "natural_health_regeneration";
    pub const ADVANCE_TIME: &str = "advance_time";
    pub const ADVANCE_WEATHER: &str = "advance_weather";
    /// `GameRules.MAX_SNOW_ACCUMULATION_HEIGHT` (`GameRules`).
    pub const MAX_SNOW_ACCUMULATION_HEIGHT: &str = "max_snow_accumulation_height";
    pub const SPAWN_MOBS: &str = "spawn_mobs";
    /// `GameRules.SPAWN_MONSTERS` — the second term of
    /// `ServerLevel.isSpawningMonsters` (`ServerLevel`).
    pub const SPAWN_MONSTERS: &str = "spawn_monsters";
    pub const SPAWN_PATROLS: &str = "spawn_patrols";
    pub const SPAWN_PHANTOMS: &str = "spawn_phantoms";
    pub const SPAWN_WANDERING_TRADERS: &str = "spawn_wandering_traders";
    /// `GameRules.SPECTATORS_GENERATE_CHUNKS` (`GameRules`): whether spectators keep chunks loaded and count
    /// toward the natural-spawn chunk tracker (`ChunkMap.skipPlayer`, `ChunkMap`).
    pub const SPECTATORS_GENERATE_CHUNKS: &str = "spectators_generate_chunks";
    pub const FALL_DAMAGE: &str = "fall_damage";
    pub const FIRE_DAMAGE: &str = "fire_damage";
    pub const FIRE_SPREAD_RADIUS_AROUND_PLAYER: &str = "fire_spread_radius_around_player";
    pub const DROWNING_DAMAGE: &str = "drowning_damage";
    pub const SHOW_DEATH_MESSAGES: &str = "show_death_messages";
    pub const IMMEDIATE_RESPAWN: &str = "immediate_respawn";
    pub const TNT_EXPLODES: &str = "tnt_explodes";
    pub const TNT_EXPLOSION_DROP_DECAY: &str = "tnt_explosion_drop_decay";
    pub const BLOCK_EXPLOSION_DROP_DECAY: &str = "block_explosion_drop_decay";
    pub const MOB_EXPLOSION_DROP_DECAY: &str = "mob_explosion_drop_decay";
    pub const MOB_GRIEFING: &str = "mob_griefing";
    pub const UNIVERSAL_ANGER: &str = "universal_anger";
    pub const FORGIVE_DEAD_PLAYERS: &str = "forgive_dead_players";
    pub const PROJECTILES_CAN_BREAK_BLOCKS: &str = "projectiles_can_break_blocks";
    pub const WATER_SOURCE_CONVERSION: &str = "water_source_conversion";
    pub const LAVA_SOURCE_CONVERSION: &str = "lava_source_conversion";
    pub const RANDOM_TICK_SPEED: &str = "random_tick_speed";
    pub const MAX_ENTITY_CRAMMING: &str = "max_entity_cramming";
    pub const BLOCK_DROPS: &str = "block_drops";
    pub const MOB_DROPS: &str = "mob_drops";
    pub const ENTITY_DROPS: &str = "entity_drops";
    pub const PLAYERS_NETHER_PORTAL_CREATIVE_DELAY: &str = "players_nether_portal_creative_delay";
    pub const PLAYERS_NETHER_PORTAL_DEFAULT_DELAY: &str = "players_nether_portal_default_delay";
    pub const ALLOW_ENTERING_NETHER_USING_PORTALS: &str = "allow_entering_nether_using_portals";
    pub const PLAYERS_SLEEPING_PERCENTAGE: &str = "players_sleeping_percentage";
    pub const SPAWNER_BLOCKS_WORK: &str = "spawner_blocks_work";
    pub const COMMAND_BLOCKS_WORK: &str = "command_blocks_work";
    pub const SHOW_ADVANCEMENT_MESSAGES: &str = "show_advancement_messages";
    /// `GameRules.PLAYER_MOVEMENT_CHECK` (`GameRules`, default true).
    pub const PLAYER_MOVEMENT_CHECK: &str = "player_movement_check";
    /// `GameRules.ELYTRA_MOVEMENT_CHECK` (`GameRules`, default true).
    pub const ELYTRA_MOVEMENT_CHECK: &str = "elytra_movement_check";
}

// ---------------------------------------------------------------------------
// `data/minecraft/game_rules.dat` — `GameRuleMap` saved data
// ---------------------------------------------------------------------------
//
// Vanilla keeps the rule values in a `SavedData` file, not in `level.dat`:
// `GameRuleMap.TYPE` is a `SavedDataType` with the id `minecraft:game_rules`
// (`GameRuleMap`), and `MinecraftServer` builds its `GameRules` from
// `savedDataStorage.computeIfAbsent(GameRuleMap.TYPE)`
// (`MinecraftServer`). `SavedDataStorage.getDataFile` resolves the id
// against the world's `data/` folder, so the file is
// `<world>/data/minecraft/game_rules.dat`, wrapped as
// `{data: <GameRuleMap codec output>, DataVersion: <current>}`
// (`SavedDataStorage`'s `readTagFromDisk` reads `tag.get("data")`).
//
// The codec itself is `Codec.dispatchedMap(BuiltInRegistries.GAME_RULE
// .byNameCodec(), GameRule::valueCodec)` (`GameRuleMap`): a flat
// compound of `minecraft:<rule>` -> value, where a boolean rule is a
// TAG_Byte 0/1 (`Codec.BOOL` writes a byte swizzled to 0/1,
// `BoolTag`-as-byte in NBT) and an integer rule is a TAG_Int
// (`GameRule::valueCodec`). Both shapes are reproduced here exactly: a
// `/gamerule` write must survive a vanilla boot of the same world.

/// `GameRuleMap.TYPE`'s id — the file lives under the world's `data/`.
pub const SAVED_FILE: &str = "data/minecraft/game_rules.dat";

/// Rules registered only under an experiment feature flag the default set lacks:
/// `registerInteger("max_minecart_speed", …, 8, 1, 1000,
/// FeatureFlagSet.of(FeatureFlags.MINECART_IMPROVEMENTS))` (`GameRules`), and
/// `DEFAULT_FLAGS = VANILLA_SET` (`FeatureFlags`) does not enable
/// `MINECART_IMPROVEMENTS`. Such a rule does not exist on a default dedicated
/// server — `new GameRules(enabledFeatures, map)` strips it and
/// `GameRuleCommand.buildRuleArguments` builds no literal for it — but the
/// generated command report (`CommandsReport`, every feature enabled) carries
/// it. This is the one list both sides consult: the `/gamerule` registrar
/// builds no literal for a gated rule, and consumers projecting the generated
/// report onto a default-features server drop its subtree by the same names.
pub const EXPERIMENT_GATED_RULES: &[&str] = &["max_minecart_speed"];

/// Whether `rule` (either spelling) is experiment-gated: absent from a
/// default-features world's rule set entirely (see [`EXPERIMENT_GATED_RULES`]).
pub fn is_experiment_gated(rule: &str) -> bool {
    EXPERIMENT_GATED_RULES.contains(&unnamespace(rule))
}

/// The 26.3 rule set (the same 59 rules as 26.2) with each rule's `GameRuleType` (`GameRules`).
///
/// `bool` rules are `registerBoolean(..., GameRuleType.BOOL, Codec.BOOL)`;
/// `int` rules are `registerInteger(..., GameRuleType.INT, Codec.intRange)`.
/// This is the FULL registry, wider than [`RULES`]: a file vanilla wrote
/// carries all 59, and a rule the port does not act on must still round-trip
/// instead of being dropped.
pub const VANILLA_RULES: &[(&str, RuleType)] = &[
    ("advance_time", RuleType::Bool),
    ("advance_weather", RuleType::Bool),
    ("allow_entering_nether_using_portals", RuleType::Bool),
    ("block_drops", RuleType::Bool),
    ("block_explosion_drop_decay", RuleType::Bool),
    ("command_blocks_work", RuleType::Bool),
    ("command_block_output", RuleType::Bool),
    ("drowning_damage", RuleType::Bool),
    ("elytra_movement_check", RuleType::Bool),
    ("ender_pearls_vanish_on_death", RuleType::Bool),
    ("entity_drops", RuleType::Bool),
    ("fall_damage", RuleType::Bool),
    ("fire_damage", RuleType::Bool),
    ("fire_spread_radius_around_player", RuleType::Int),
    ("forgive_dead_players", RuleType::Bool),
    ("freeze_damage", RuleType::Bool),
    ("global_sound_events", RuleType::Bool),
    ("immediate_respawn", RuleType::Bool),
    ("keep_inventory", RuleType::Bool),
    ("lava_source_conversion", RuleType::Bool),
    ("limited_crafting", RuleType::Bool),
    ("locator_bar", RuleType::Bool),
    ("log_admin_commands", RuleType::Bool),
    ("max_block_modifications", RuleType::Int),
    ("max_command_forks", RuleType::Int),
    ("max_command_sequence_length", RuleType::Int),
    ("max_entity_cramming", RuleType::Int),
    // `registerInteger("max_minecart_speed", …, 8, 1, 1000,
    // FeatureFlagSet.of(FeatureFlags.MINECART_IMPROVEMENTS))`
    // (`GameRules`): the rule only EXISTS when that flag is enabled,
    // and `DEFAULT_FLAGS = VANILLA_SET` (`FeatureFlags`) does not
    // include it, so a default world has no such key. `new
    // GameRules(enabledFeatures, map)` also STRIPS a rule the enabled set does
    // not carry (`GameRules`).
    ("max_minecart_speed", RuleType::Int),
    ("max_snow_accumulation_height", RuleType::Int),
    ("mob_drops", RuleType::Bool),
    ("mob_explosion_drop_decay", RuleType::Bool),
    ("mob_griefing", RuleType::Bool),
    ("natural_health_regeneration", RuleType::Bool),
    ("player_movement_check", RuleType::Bool),
    ("players_nether_portal_creative_delay", RuleType::Int),
    ("players_nether_portal_default_delay", RuleType::Int),
    ("players_sleeping_percentage", RuleType::Int),
    ("projectiles_can_break_blocks", RuleType::Bool),
    ("pvp", RuleType::Bool),
    ("raids", RuleType::Bool),
    ("random_tick_speed", RuleType::Int),
    ("reduced_debug_info", RuleType::Bool),
    ("respawn_radius", RuleType::Int),
    ("send_command_feedback", RuleType::Bool),
    ("show_advancement_messages", RuleType::Bool),
    ("show_death_messages", RuleType::Bool),
    ("spawner_blocks_work", RuleType::Bool),
    ("spawn_mobs", RuleType::Bool),
    ("spawn_monsters", RuleType::Bool),
    ("spawn_patrols", RuleType::Bool),
    ("spawn_phantoms", RuleType::Bool),
    ("spawn_wandering_traders", RuleType::Bool),
    ("spawn_wardens", RuleType::Bool),
    ("spectators_generate_chunks", RuleType::Bool),
    ("spread_vines", RuleType::Bool),
    ("tnt_explodes", RuleType::Bool),
    ("tnt_explosion_drop_decay", RuleType::Bool),
    ("universal_anger", RuleType::Bool),
    ("water_source_conversion", RuleType::Bool),
];

/// `GameRuleType.BOOL` / `GameRuleType.INT` — which NBT tag the codec writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleType {
    Bool,
    Int,
}

/// [`VANILLA_RULES`] entry for `rule` (unprefixed), if it is a 26.3 rule.
pub fn rule_type(rule: &str) -> Option<RuleType> {
    let rule = unnamespace(rule);
    VANILLA_RULES.iter().find(|(n, _)| *n == rule).map(|(_, t)| *t)
}

/// The default of every 26.3 rule (`GameRules` static initializers), in the
/// registry's declaration order. A rule outside [`RULES`] still gets its
/// default here, so a written file lists the full vanilla set.
pub fn vanilla_default(rule: &str) -> i64 {
    match unnamespace(rule) {
        "advance_time" | "advance_weather" | "allow_entering_nether_using_portals"
        | "block_drops" | "block_explosion_drop_decay" | "command_blocks_work"
        | "command_block_output" | "drowning_damage" | "elytra_movement_check"
        | "ender_pearls_vanish_on_death" | "entity_drops" | "fall_damage" | "fire_damage"
        | "forgive_dead_players" | "freeze_damage" | "global_sound_events"
        | "locator_bar" | "log_admin_commands" | "mob_drops" | "mob_explosion_drop_decay"
        | "mob_griefing" | "natural_health_regeneration" | "player_movement_check"
        | "projectiles_can_break_blocks" | "pvp" | "raids" | "send_command_feedback"
        | "show_advancement_messages" | "show_death_messages" | "spawner_blocks_work"
        | "spawn_mobs" | "spawn_monsters" | "spawn_patrols" | "spawn_phantoms"
        | "spawn_wandering_traders" | "spawn_wardens" | "spectators_generate_chunks"
        | "spread_vines" | "tnt_explodes" | "water_source_conversion" => 1,
        "immediate_respawn" | "keep_inventory" | "lava_source_conversion"
        | "limited_crafting" | "reduced_debug_info" | "tnt_explosion_drop_decay"
        | "universal_anger" => 0,
        "fire_spread_radius_around_player" => 128,
        "max_block_modifications" => 32768,
        "max_command_forks" | "max_command_sequence_length" => 65536,
        "max_entity_cramming" => 24,
        "max_minecart_speed" => 8,
        "max_snow_accumulation_height" => 1,
        "players_nether_portal_creative_delay" => 0,
        "players_nether_portal_default_delay" => 80,
        "players_sleeping_percentage" => 100,
        "random_tick_speed" => 3,
        "respawn_radius" => 10,
        _ => 0,
    }
}

/// `GameRuleMap` -> NBT: `{ "minecraft:<rule>": value }`, one key per 26.3
/// rule, in registry order, typed by [`rule_type`].
///
/// `values` may hold a subset (the port's [`RULES`] plus whatever a load
/// produced); a rule it does not hold is written with its vanilla default so
/// the file matches what vanilla would write for the same world.
pub fn to_nbt(values: &FxHashMap<String, i64>) -> mc_nbt::Compound {
    let mut out = mc_nbt::Compound::new();
    for (rule, ty) in VANILLA_RULES {
        // `max_minecart_speed` is gated behind `minecart_improvements`
        // (`GameRules`); a world without that feature flag has no
        // such rule and vanilla never writes it. `to_nbt` has no feature set
        // to consult, so the gated rule is written only when the caller
        // explicitly holds a value for it (which only happens when someone
        // set it, i.e. the flag was on).
        if is_experiment_gated(rule) && !values.contains_key(*rule) {
            continue;
        }
        let v = values
            .get(*rule)
            .copied()
            .unwrap_or_else(|| vanilla_default(rule));
        // `BuiltInRegistries.GAME_RULE.byNameCodec()` keys are REGISTRY ids, so
        // every key is `minecraft:<rule>` — the shape the oracle's own file
        // has. A bare key would make vanilla's dispatched map fail to resolve
        // the rule.
        let key = format!("minecraft:{rule}");
        match ty {
            // `Codec.BOOL` -> TAG_Byte 0/1.
            RuleType::Bool => out.put_byte(key, (v != 0) as i8),
            // `GameRule::valueCodec` int -> TAG_Int.
            RuleType::Int => out.put_int(key, v as i32),
        }
    }
    out
}

/// `GameRuleMap.CODEC` -> values. Reads every key it recognises, ignoring the
/// NBT type (a byte holding 0/1 and an int are both accepted so a
/// hand-edited or older file still loads); unknown keys are ignored
/// (`Codec.dispatchedMap` would reject them, and vanilla then falls back to
/// the DEFAULTS — a whole-map failure — so being tolerant is strictly safer).
pub fn from_nbt(tag: &mc_nbt::Compound) -> FxHashMap<String, i64> {
    let mut out = FxHashMap::default();
    for (rule, _ty) in VANILLA_RULES {
        // Vanilla's keys are registry ids (`minecraft:<rule>`); a bare key is
        // accepted too so a file written before the namespace was added still
        // loads.
        let namespaced = format!("minecraft:{rule}");
        for key in [namespaced.as_str(), *rule] {
            if let Some(v) = tag.get_int(key) {
                out.insert((*rule).to_string(), v as i64);
                break;
            }
            if let Some(b) = tag.get_byte(key) {
                out.insert((*rule).to_string(), (b != 0) as i64);
                break;
            }
            if let Some(l) = tag.get_long(key) {
                out.insert((*rule).to_string(), l);
                break;
            }
        }
    }
    out
}

/// How `GameRuleRegistryFix` converts one legacy string value (`GameRuleRegistryFix`).
#[derive(Clone, Copy)]
enum LegacyConv {
    /// `convertBoolean`: `Boolean.parseBoolean(asString(""))`.
    Bool,
    /// `convertBooleanInverted`: the `disable*` rules.
    BoolInverted,
    /// `convertInteger(old, min, max)`: `Integer.parseInt` clamped, or the old value kept when it does not parse.
    Int(i32, i32),
}

/// `GameRuleRegistryFix`'s `renameAndFixField` calls (`GameRuleRegistryFix`), in order:
/// pre-26.1 `level.dat` `GameRules` key -> registry id and its converter. `enableCommandBlocks` and
/// `commandBlocksEnabled` both land on `command_blocks_work`; the later entry wins, as it does in vanilla.
const LEGACY_RULES: &[(&str, &str, LegacyConv)] = &[
    ("allowEnteringNetherUsingPortals", "allow_entering_nether_using_portals", LegacyConv::Bool),
    ("announceAdvancements", "show_advancement_messages", LegacyConv::Bool),
    ("blockExplosionDropDecay", "block_explosion_drop_decay", LegacyConv::Bool),
    ("commandBlockOutput", "command_block_output", LegacyConv::Bool),
    ("enableCommandBlocks", "command_blocks_work", LegacyConv::Bool),
    ("commandBlocksEnabled", "command_blocks_work", LegacyConv::Bool),
    ("commandModificationBlockLimit", "max_block_modifications", LegacyConv::Int(1, i32::MAX)),
    ("disableElytraMovementCheck", "elytra_movement_check", LegacyConv::BoolInverted),
    ("disablePlayerMovementCheck", "player_movement_check", LegacyConv::BoolInverted),
    ("disableRaids", "raids", LegacyConv::BoolInverted),
    ("doDaylightCycle", "advance_time", LegacyConv::Bool),
    ("doEntityDrops", "entity_drops", LegacyConv::Bool),
    ("doImmediateRespawn", "immediate_respawn", LegacyConv::Bool),
    ("doInsomnia", "spawn_phantoms", LegacyConv::Bool),
    ("doLimitedCrafting", "limited_crafting", LegacyConv::Bool),
    ("doMobLoot", "mob_drops", LegacyConv::Bool),
    ("doMobSpawning", "spawn_mobs", LegacyConv::Bool),
    ("doPatrolSpawning", "spawn_patrols", LegacyConv::Bool),
    ("doTileDrops", "block_drops", LegacyConv::Bool),
    ("doTraderSpawning", "spawn_wandering_traders", LegacyConv::Bool),
    ("doVinesSpread", "spread_vines", LegacyConv::Bool),
    ("doWardenSpawning", "spawn_wardens", LegacyConv::Bool),
    ("doWeatherCycle", "advance_weather", LegacyConv::Bool),
    ("drowningDamage", "drowning_damage", LegacyConv::Bool),
    ("enderPearlsVanishOnDeath", "ender_pearls_vanish_on_death", LegacyConv::Bool),
    ("fallDamage", "fall_damage", LegacyConv::Bool),
    ("fireDamage", "fire_damage", LegacyConv::Bool),
    ("forgiveDeadPlayers", "forgive_dead_players", LegacyConv::Bool),
    ("freezeDamage", "freeze_damage", LegacyConv::Bool),
    ("globalSoundEvents", "global_sound_events", LegacyConv::Bool),
    ("keepInventory", "keep_inventory", LegacyConv::Bool),
    ("lavaSourceConversion", "lava_source_conversion", LegacyConv::Bool),
    ("locatorBar", "locator_bar", LegacyConv::Bool),
    ("logAdminCommands", "log_admin_commands", LegacyConv::Bool),
    ("maxCommandChainLength", "max_command_sequence_length", LegacyConv::Int(0, i32::MAX)),
    ("maxCommandForkCount", "max_command_forks", LegacyConv::Int(0, i32::MAX)),
    ("maxEntityCramming", "max_entity_cramming", LegacyConv::Int(0, i32::MAX)),
    ("minecartMaxSpeed", "max_minecart_speed", LegacyConv::Int(i32::MIN, i32::MAX)),
    ("mobExplosionDropDecay", "mob_explosion_drop_decay", LegacyConv::Bool),
    ("mobGriefing", "mob_griefing", LegacyConv::Bool),
    ("naturalRegeneration", "natural_health_regeneration", LegacyConv::Bool),
    ("playersNetherPortalCreativeDelay", "players_nether_portal_creative_delay", LegacyConv::Int(0, i32::MAX)),
    ("playersNetherPortalDefaultDelay", "players_nether_portal_default_delay", LegacyConv::Int(0, i32::MAX)),
    ("playersSleepingPercentage", "players_sleeping_percentage", LegacyConv::Int(0, i32::MAX)),
    ("projectilesCanBreakBlocks", "projectiles_can_break_blocks", LegacyConv::Bool),
    ("pvp", "pvp", LegacyConv::Bool),
    ("randomTickSpeed", "random_tick_speed", LegacyConv::Int(0, i32::MAX)),
    ("reducedDebugInfo", "reduced_debug_info", LegacyConv::Bool),
    ("sendCommandFeedback", "send_command_feedback", LegacyConv::Bool),
    ("showDeathMessages", "show_death_messages", LegacyConv::Bool),
    ("snowAccumulationHeight", "max_snow_accumulation_height", LegacyConv::Int(0, 8)),
    ("spawnMonsters", "spawn_monsters", LegacyConv::Bool),
    ("spawnRadius", "respawn_radius", LegacyConv::Int(i32::MIN, i32::MAX)),
    ("spawnerBlocksEnabled", "spawner_blocks_work", LegacyConv::Bool),
    ("spectatorsGenerateChunks", "spectators_generate_chunks", LegacyConv::Bool),
    ("tntExplodes", "tnt_explodes", LegacyConv::Bool),
    ("tntExplosionDropDecay", "tnt_explosion_drop_decay", LegacyConv::Bool),
    ("universalAnger", "universal_anger", LegacyConv::Bool),
    ("waterSourceConversion", "water_source_conversion", LegacyConv::Bool),
];

/// `GameRuleRegistryFix` (DataVersion 4658, `DataFixers`): a pre-26.1 `level.dat` `GameRules`
/// compound (every value a string) becomes the `game_rules` compound keyed by registry id.
///
/// The retired fire rules fold into one: `doFireTick=false` is `fire_spread_radius_around_player = 0`,
/// `doFireTick=true` with `allowFireTicksAwayFromPlayer=false` is the default 128 (not written), and anything
/// else is -1 (`GameRuleRegistryFix`). `doFireTick` defaults to true and
/// `allowFireTicksAwayFromPlayer` to false when absent. `spawnChunkRadius`, `entitiesWithPassengersCanUsePortals`,
/// `gameLoopFunction`, `doFireTick` and `allowFireTicksAwayFromPlayer` are removed.
pub fn registry_fix(legacy: &mc_nbt::Compound) -> mc_nbt::Compound {
    let text = |key: &str, default: &'static str| legacy.get(key).and_then(mc_nbt::Tag::as_str).unwrap_or(default);
    let do_fire_tick = text("doFireTick", "true").eq_ignore_ascii_case("true");
    let fire_ticks_away = text("allowFireTicksAwayFromPlayer", "false").eq_ignore_ascii_case("true");
    let radius = if !do_fire_tick {
        0
    } else if !fire_ticks_away {
        128
    } else {
        -1
    };

    let mut out = legacy.clone();
    if radius != 128 {
        out.put_int("minecraft:fire_spread_radius_around_player", radius);
    }
    for key in [
        "spawnChunkRadius",
        "entitiesWithPassengersCanUsePortals",
        "gameLoopFunction",
        "doFireTick",
        "allowFireTicksAwayFromPlayer",
    ] {
        out.remove(key);
    }
    for (old, new, conv) in LEGACY_RULES {
        let Some(value) = out.remove(old) else { continue };
        let raw = value.as_str().unwrap_or("");
        let fixed = match conv {
            LegacyConv::Bool => mc_nbt::Tag::Byte(raw.eq_ignore_ascii_case("true") as i8),
            LegacyConv::BoolInverted => mc_nbt::Tag::Byte(!raw.eq_ignore_ascii_case("true") as i8),
            LegacyConv::Int(min, max) => match raw.parse::<i32>() {
                Ok(n) => mc_nbt::Tag::Int(n.clamp(*min, *max)),
                Err(_) => value,
            },
        };
        out.insert(format!("minecraft:{new}"), fixed);
    }
    out
}

/// Load `<world>/data/minecraft/game_rules.dat` into `values`, keeping the
/// caller's defaults for everything the file does not carry.
///
/// `MinecraftServer`'s `new GameRules(enabledFeatures, map)` fills in a
/// missing rule from its default (`GameRules`), so a file from an
/// older version leaves newer rules at their defaults rather than at 0.
pub fn load_file(world_dir: &std::path::Path, values: &mut FxHashMap<String, i64>) {
    let path = world_dir.join(SAVED_FILE);
    let Ok(bytes) = std::fs::read(&path) else { return };
    let Ok((_name, root)) = mc_nbt::read_gzip_named(&bytes) else {
        tracing::warn!("game_rules: {} unreadable; keeping the defaults", path.display());
        return;
    };
    let Some(data) = root.get_compound("data") else {
        tracing::warn!("game_rules: {} has no `data` compound", path.display());
        return;
    };
    for (rule, v) in from_nbt(data) {
        values.insert(rule, v);
    }
    // The full vanilla set is present after a load, so a `/gamerule` query on
    // a rule the port does not act on answers the saved value, not 0.
    for (rule, _ty) in VANILLA_RULES {
        // A rule gated behind a feature flag the world's enabled set does not
        // carry is REMOVED by `new GameRules(enabledFeatures, map)`
        // (`GameRules`: `else if (map.has(gameRule)) map.remove`),
        // so it must not be re-added here either. `DEFAULT_FLAGS = VANILLA_SET`
        // (`FeatureFlags`) excludes `MINECART_IMPROVEMENTS`, which is
        // why the oracle's file has no `max_minecart_speed` key at all —
        // filling it made every save write a rule vanilla never writes.
        if is_experiment_gated(rule) {
            continue;
        }
        values.entry((*rule).to_string()).or_insert_with(|| vanilla_default(rule));
    }
}

/// Write `<world>/data/minecraft/game_rules.dat` (`SavedDataStorage`'s
/// `{data: <codec>, DataVersion: <current>}` wrapper).
///
/// Called from the autosave and shutdown paths only — never per tick
/// (`SavedDataStorage.scheduleSave` rides `MinecraftServer.saveEverything`).
pub fn save_file(world_dir: &std::path::Path, values: &FxHashMap<String, i64>) {
    let path = world_dir.join(SAVED_FILE);
    // Read-modify-write, like `level.dat`: rule keys this build does not
    // model (a newer build's rules, a datapack-carried entry) stay in the
    // file verbatim instead of being dropped by the first save after a
    // load. The modeled rules are overlaid with the live values.
    let mut data = to_nbt(values);
    match std::fs::read(&path) {
        Ok(bytes) => match mc_nbt::read_gzip_named(&bytes) {
            Ok((_name, existing)) => {
                if let Some(existing_data) = existing.get_compound("data") {
                    for (k, v) in existing_data.iter() {
                        if !data.contains_key(k) {
                            data.insert(k, v.clone());
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!("game_rules: {} undecodable, unknown rules cannot be preserved: {e}", path.display());
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!("game_rules: {} unreadable, unknown rules cannot be preserved: {e}", path.display());
        }
    }
    let mut root = mc_nbt::Compound::new();
    root.insert("data", mc_nbt::Tag::Compound(data));
    root.put_int("DataVersion", mc_data::DATA_VERSION);
    let bytes = match mc_nbt::write_gzip_named("", &root) {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("game_rules: encode failed: {e}");
            return;
        }
    };
    crate::fswriter::write_atomic(path, bytes, "game_rules");
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_nbt::{Compound, Tag};

    fn legacy(pairs: &[(&str, &str)]) -> Compound {
        let mut c = Compound::new();
        for (k, v) in pairs {
            c.put_str(*k, *v);
        }
        c
    }

    /// `GameRuleRegistryFix`: `doFireTick=false` is radius 0; `true` with
    /// `allowFireTicksAwayFromPlayer=false` (the defaults) is 128, which is not written; `true` with it set is -1.
    #[test]
    fn the_fire_rules_fold_into_the_spread_radius() {
        let radius = |c: &Compound| c.get_int("minecraft:fire_spread_radius_around_player");
        assert_eq!(radius(&registry_fix(&legacy(&[("doFireTick", "false")]))), Some(0));
        assert_eq!(radius(&registry_fix(&legacy(&[("doFireTick", "false"), ("allowFireTicksAwayFromPlayer", "true")]))), Some(0));
        assert_eq!(radius(&registry_fix(&legacy(&[("doFireTick", "true")]))), None);
        assert_eq!(radius(&registry_fix(&legacy(&[]))), None);
        assert_eq!(radius(&registry_fix(&legacy(&[("allowFireTicksAwayFromPlayer", "true")]))), Some(-1));
        let out = registry_fix(&legacy(&[("doFireTick", "false"), ("allowFireTicksAwayFromPlayer", "true"), ("gameLoopFunction", "a:b")]));
        for gone in ["doFireTick", "allowFireTicksAwayFromPlayer", "gameLoopFunction"] {
            assert!(!out.contains_key(gone), "{gone} is removed");
        }
    }

    /// The renames and converters (`GameRuleRegistryFix`): booleans parse case-insensitively, the
    /// `disable*` rules invert, integers clamp to their rule's minimum (`snowAccumulationHeight` also to 8), and an
    /// integer that does not parse keeps its old value.
    #[test]
    fn legacy_rules_are_renamed_and_converted() {
        let out = registry_fix(&legacy(&[
            ("keepInventory", "TRUE"),
            ("doMobLoot", "nonsense"),
            ("disableRaids", "true"),
            ("disableElytraMovementCheck", "false"),
            ("randomTickSpeed", "-5"),
            ("snowAccumulationHeight", "99"),
            ("commandModificationBlockLimit", "0"),
            ("maxEntityCramming", "abc"),
        ]));
        assert_eq!(out.get_byte("minecraft:keep_inventory"), Some(1));
        assert_eq!(out.get_byte("minecraft:mob_drops"), Some(0));
        assert_eq!(out.get_byte("minecraft:raids"), Some(0));
        assert_eq!(out.get_byte("minecraft:elytra_movement_check"), Some(1));
        assert_eq!(out.get_int("minecraft:random_tick_speed"), Some(0));
        assert_eq!(out.get_int("minecraft:max_snow_accumulation_height"), Some(8));
        assert_eq!(out.get_int("minecraft:max_block_modifications"), Some(1));
        assert_eq!(out.get("minecraft:max_entity_cramming"), Some(&Tag::String("abc".into())));
        assert!(!out.contains_key("keepInventory"), "the legacy key is gone");
        // The converted compound reads back through the file codec.
        let values = from_nbt(&out);
        assert_eq!(values.get("keep_inventory"), Some(&1));
        assert_eq!(values.get("random_tick_speed"), Some(&0));
    }

    /// 26.3 registers no `do_fire_tick` (`GameRules`).
    #[test]
    fn do_fire_tick_is_not_a_rule() {
        assert!(!is_rule("do_fire_tick"));
        assert!(!RULES.contains(&"do_fire_tick"));
        assert!(is_rule("fire_spread_radius_around_player"));
    }

    /// A stored rule this build does not model (a newer build's rule, with
    /// a non-integer value) survives the next save verbatim, while the
    /// modeled rules take the live values.
    #[test]
    fn saving_preserves_unmodeled_rules_verbatim() {
        let dir = std::env::temp_dir()
            .join(format!("beichen-gamerules-preserve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(SAVED_FILE);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut existing = Compound::new();
        existing.put_byte("minecraft:advance_time", 0);
        existing.insert("minecraft:future_rule", Tag::String("keep".into()));
        existing.put_int("datapack:custom_rule", 17);
        let mut root = Compound::new();
        root.insert("data", Tag::Compound(existing));
        root.put_int("DataVersion", mc_data::DATA_VERSION);
        std::fs::write(&path, mc_nbt::write_gzip_named("", &root).unwrap()).unwrap();

        let mut values = defaults();
        values.insert(rules::ADVANCE_TIME.into(), 1);
        save_file(&dir, &values);
        crate::fswriter::drain();

        let bytes = std::fs::read(&path).unwrap();
        let (_n, root) = mc_nbt::read_gzip_named(&bytes).unwrap();
        let data = root.get_compound("data").unwrap();
        assert_eq!(data.get_byte("minecraft:advance_time"), Some(1), "live value wins");
        assert_eq!(
            data.get("minecraft:future_rule"),
            Some(&Tag::String("keep".into())),
            "the unmodeled rule rides the save verbatim"
        );
        assert_eq!(data.get_int("datapack:custom_rule"), Some(17));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
