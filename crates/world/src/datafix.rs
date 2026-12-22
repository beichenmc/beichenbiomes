//! DataFixers for the 26.x versions above the 4671 lobby worlds: the fixers that rewrite data this
//! port loads and saves (item stacks and their components, block entities, entities, player data,
//! `level.dat`, and the chunk's blending heights).
//!
//! Vanilla registers them in `DataFixers.addFixers` (`vanilla-reference`).
//! A fixer keyed `K` runs on data whose DataVersion is below `K`, so every entry point here takes the
//! data's version `from` and applies each fix with `from < K`, in ascending key order. The fixes are
//! idempotent (a rewritten value no longer matches its fixer's input), so re-running them on data that
//! was saved at an older DataVersion is harmless. Newest key is 5016: `from >= 5016` changes nothing.
//!
//! Cross-checked against Horizon's `horizon-world/src/datafix/fixes_c.rs` (MIT); no code was copied.
//!
//! # Fixers in (4671, 5023] and what this module does with each
//!
//! | Key | Vanilla fixer (`DataFixers` line) | Decision |
//! |---|---|---|
//! | 4763 | `VillagerSetVillagerDataFinalized`, `ZombieVillagerSetVillagerDataFinalized` | Implemented: [`fix_entity`] |
//! | 4766 | `DayTimeToClockFix` | Implemented: [`fix_level_dat`] (`DayTime` -> `world_clocks.minecraft:overworld`) |
//! | 4769 | `NamespacedTypeRenameFix` recipes | Skipped: recipe data, never loaded by this port |
//! | 4769 | `AdvancementsRenameFix`, stonecutter recipes | Implemented in `mc-advancements` (`PlayerAdvancements::from_save`, `crates/advancements/src/player.rs`) because advancement progress is JSON, not NBT |
//! | 4771 | `LevelDatDifficultyFix` | Implemented: [`fix_level_dat`] (`Difficulty`/`hardcore`/`DifficultyLocked` -> `difficulty_settings`) |
//! | 4771 | `LevelDatToSavedDataPreparationFix` | Partly: the weather half is applied in `beichen_world::saved_data::seed_weather_from_level_dat` (called from `read_level_dat`), which writes `data/minecraft/weather.dat` from the level.dat weather keys for a pre-4771 world when that file does not exist. The in-place renames (`DragonFight`, the wandering-trader keys, `ScheduledEvents`, `WorldGenSettings`) are NOT applied: this port's readers of those keys (`ScheduledEvents` in `functions.rs:638`, `WorldGenSettings.seed` in `read_level_dat`, `DayTime` in `saved_data::clocks_from_level_dat`) read the PRE-fix shape, and the extraction that makes them safe is `LevelDatToSavedDataFileFix` (4772), not implemented here |
//! | 4772 | `ResourcePackLocationFileFix`, `DimensionStorageFileFix`, `PlayerStorageFileFix`, `LevelDatToSavedDataFileFix`, `RemoveObsoleteFilesFileFix` | `PlayerStorageFileFix` (the `playerdata/`, `advancements/`, `stats/` -> `players/*` moves) is implemented in `beichen_world::playerdata::migrate_legacy_dirs`, run at world open by `read_level_dat`. The `game_rules` extraction of `LevelDatToSavedDataFileFix`, with `GameRuleRegistryFix` (4658) for a legacy string-valued `GameRules` map, is implemented in `beichen_world::saved_data::seed_game_rules_from_level_dat` (with `gamerules::registry_fix`), run at world open by `read_level_dat`. The rest are reported open |
//! | 4899 | `ReenableSpectatorsGenerateChunksInHardcoreWorldsFileFix` | Implemented: `beichen_world::saved_data::reenable_spectators_generate_chunks`, called from `read_level_dat` |
//! | 4773 | `GeneratedStructuresRenameFileFix` | Skipped: `generated/` structure files, never read by this port |
//! | 4881 | `AddNewChoices` Sulfur Cube, Potent Sulfur | Skipped: schema choice only, rewrites no data |
//! | 4885 | `RemoveBlockEntityTagFix` bed | Skipped: the loader drops bed block entities (`nbt_conv` `block_entity_type`), as the chunk loader already does |
//! | 4888 | `RenameNameplateToNameTagFix` | Implemented: [`fix_item_stack`], [`fix_entity`], [`fix_player_data`] (attribute ids) |
//! | 4892 | `OptionsForceDefaultGraphicsApiFix` | Skipped: client `options.txt` |
//! | 4996 | `PotDecorationsComponentUnflatteningFix` | Implemented: `minecraft:pot_decorations` in [`fix_item_stack`] |
//! | 4996.1 | `PotDecorationsBlockEntityUnflatteningFix` | Skipped: `decorated_pot::from_nbt` reads the 26.2 `sherds` list and unpacks it the same way, so rewriting it here would convert twice |
//! | 4997 | `BlendingDataFix` | Done in `nbt_conv` (`blending_data_fix`) |
//! | 4997 | `AddNewChoices` Poplar boats | Skipped: schema choice only |
//! | 5000 | `AddNewChoices` Cushion | Skipped: schema choice only |
//! | 5001 | `DebugProfileRenameEntryFix` | Skipped: debug profile options, not read |
//! | 5002 | `SignsOpFlagFix` | Implemented: [`fix_block_entity`] (`allow_op_features`) |
//! | 5006 | `BlockStateFieldNamesFix` | Skipped: palette `Name`/`Properties`; `unpack_container`'s palette reader accepts both shapes |
//! | 5007 | `SwingAnimationComponentSplitFix` | Implemented: [`fix_item_stack`] |
//! | 5008 | `ExplorerMapItemFix` | Implemented: [`fix_item_stack`] |
//! | 5008 | `MapColorComponentRemovalFix` | Implemented: [`fix_item_stack`] |
//! | 5009 | `BlendingDataNoValueHeightFix` | Implemented: [`fix_chunk`] (`blending_data.heights`) |
//! | 5012 | `ItemRenameFix` explorer maps | Implemented: [`fix_item_stack`] (stack `id` only) |
//! | 5013 | `MergeTerrainChunkStatusFix` | Done in `nbt_conv` (status merge) |
//! | 5014 | `RemoveBlockTransformerComponentFix` | Implemented: [`fix_item_stack`] |
//! | 5016 | `UnfilledBuriedTreasureMapFix` | Implemented: [`fix_item_stack`] |
//!
//! Item-id renames (5012) reach only stack `id`s. The `sherds` list of a pot is an `ItemName` list
//! in vanilla too, but it holds sherd ids, which no explorer-map rename touches, so it is left alone.

use mc_nbt::{Compound, Tag};

/// Key of the newest fixer this module runs (26.4.1 `5141`: clear stale chunk heightmaps).
/// Data at or above it needs nothing from here.
const NEWEST_KEY: i32 = 5141;
const KEY_REMOVE_FLOWING_FLUIDS: i32 = 5123;
const KEY_CLEAR_LEVEL_CHUNK_HEIGHTMAPS: i32 = 5141;

/// Key of the newest level-key fixer this module runs (`LevelDatDifficultyFix`, 4771,
/// `DataFixers`; the 4771 `LevelDatToSavedDataPreparationFix` renames are NOT applied —
/// see the module table — and the 4899 fixer is a game-rules file fix, not a level key,
/// ). A `DataVersion` at or above it is read as stored, so a 26.3 save is byte-for-byte
/// the same read it was before.
pub const LEVEL_DAT_FIX_NEWEST: i32 = 4771;

/// `DayTimeToClockFix`'s schema (`DataFixers`).
const KEY_DAY_TIME_TO_CLOCK: i32 = 4766;
/// `LevelDatDifficultyFix`'s schema (`DataFixers`).
const KEY_LEVEL_DAT_DIFFICULTY: i32 = 4771;

/// `WorldClocks.OVERWORLD` (`WorldClocks`), the only clock `DayTimeToClockFix` writes.
const OVERWORLD_CLOCK: &str = "minecraft:overworld";

/// A `level.dat` `Data` compound at `from`: the two level-key fixers in the window.
///
/// - `DayTimeToClockFix` (4766, `DayTimeToClockFix`): `DayTime` becomes the overworld
///   entry of `world_clocks` — `{total_ticks, paused: false}` — and is removed. The ticks are
///   `DayTime`, else `Time`, else 0 (`asLong`'s default).
/// - `LevelDatDifficultyFix` (4771, `LevelDatDifficultyFix`): `Difficulty` (0 peaceful,
///   1 easy, 3 hard, anything else — including a missing key — normal), `hardcore` and
///   `DifficultyLocked` become `difficulty_settings` = `{difficulty, hardcore, locked}`; the three
///   legacy keys are removed.
///
/// `LevelDatToSavedDataPreparationFix` (4771) is deliberately NOT applied, see the module table.
pub fn fix_level_dat(data: &mut Compound, from: i32) {
    if from < KEY_DAY_TIME_TO_CLOCK {
        fix_day_time_to_clock(data);
    }
    if from < KEY_LEVEL_DAT_DIFFICULTY {
        fix_level_dat_difficulty(data);
    }
}

/// `DayTimeToClockFix.makeRule`/`createClock` (`DayTimeToClockFix`).
fn fix_day_time_to_clock(data: &mut Compound) {
    let game_time = data.get("Time").and_then(Tag::as_f64).unwrap_or(0.0) as i64;
    let day_time = data
        .get("DayTime")
        .and_then(Tag::as_f64)
        .map(|v| v as i64)
        .unwrap_or(game_time);
    data.remove("DayTime");
    let mut clock = Compound::default();
    clock.put_long("total_ticks", day_time);
    clock.put_bool("paused", false);
    let mut clocks = Compound::default();
    clocks.insert(OVERWORLD_CLOCK, Tag::Compound(clock));
    data.insert("world_clocks", Tag::Compound(clocks));
}

/// `LevelDatDifficultyFix.makeRule` (`LevelDatDifficultyFix`). `Difficulty` is read with
/// `asInt(2)` and the two flags with `asBoolean(false)`, i.e. a missing key keeps the default.
fn fix_level_dat_difficulty(data: &mut Compound) {
    let difficulty = data.get("Difficulty").and_then(Tag::as_f64).unwrap_or(2.0) as i32;
    let name = match difficulty {
        0 => "peaceful",
        1 => "easy",
        3 => "hard",
        _ => "normal",
    };
    let mut settings = Compound::default();
    settings.put_str("difficulty", name);
    settings.put_bool("hardcore", tag_as_bool(data.get("hardcore")));
    settings.put_bool("locked", tag_as_bool(data.get("DifficultyLocked")));
    data.insert("difficulty_settings", Tag::Compound(settings));
    data.remove("Difficulty");
    data.remove("hardcore");
    data.remove("DifficultyLocked");
}

/// DFU `Dynamic.asBoolean`: a numeric tag is true when it is not zero (`asInt`/`asLong` read the
/// other two keys the same way).
fn tag_as_bool(tag: Option<&Tag>) -> bool {
    tag.and_then(Tag::as_f64).is_some_and(|v| v != 0.0)
}

/// `VillagerSetVillagerDataFinalized` / `ZombieVillagerSetVillagerDataFinalized` (`DataFixers`).
const KEY_VILLAGER_DATA_FINALIZED: i32 = 4763;
/// `RenameNameplateToNameTagFix` (`DataFixers`).
const KEY_NAMEPLATE_ATTRIBUTE: i32 = 4888;
/// `PotDecorationsComponentUnflatteningFix` (`DataFixers`).
const KEY_POT_DECORATIONS: i32 = 4996;
/// `SignsOpFlagFix` (`DataFixers`).
const KEY_SIGN_ALLOW_OP: i32 = 5002;
/// `SwingAnimationComponentSplitFix` (`DataFixers`).
const KEY_SWING_ANIMATION: i32 = 5007;
/// `ExplorerMapItemFix` and `MapColorComponentRemovalFix` (`DataFixers`).
const KEY_EXPLORER_MAP: i32 = 5008;
const KEY_MAP_COLOR: i32 = 5008;
/// `BlendingDataNoValueHeightFix` (`DataFixers`).
const KEY_BLENDING_HEIGHTS: i32 = 5009;
/// `ItemRenameFix` for the explorer maps (`DataFixers`).
const KEY_ITEM_RENAME: i32 = 5012;
/// `RemoveBlockTransformerComponentFix` (`DataFixers`).
const KEY_BLOCK_TRANSFORMER: i32 = 5014;
/// `UnfilledBuriedTreasureMapFix` (`DataFixers`).
const KEY_BURIED_TREASURE_MAP: i32 = 5016;

/// `PotDecorationsComponentUnflatteningFix.unpackList`'s fill-in.
const BRICK: &str = "minecraft:brick";
/// The pot sides in `PotDecorations.CODEC` order: back, left, right, front (`PotDecorationsComponentUnflatteningFix`).
const POT_SIDES: [&str; 4] = ["back", "left", "right", "front"];

/// `ExplorerMapItemFix.DECORATION_TYPE_TO_ITEM_ID` and `DECORATION_TYPE_TO_LEGACY_NAME_KEY`
/// (`ExplorerMapItemFix`): decoration type → the item id it becomes, and the legacy
/// translation key that marks an item name the fixer may drop.
const EXPLORER_MAPS: [(&str, &str, &str); 11] = [
    (
        "minecraft:mansion",
        "minecraft:woodland_explorer_map",
        "filled_map.mansion",
    ),
    (
        "minecraft:monument",
        "minecraft:ocean_explorer_map",
        "filled_map.monument",
    ),
    (
        "minecraft:trial_chambers",
        "minecraft:trial_explorer_map",
        "filled_map.trial_chambers",
    ),
    (
        "minecraft:jungle_temple",
        "minecraft:jungle_explorer_map",
        "filled_map.explorer_jungle",
    ),
    (
        "minecraft:swamp_hut",
        "minecraft:swamp_explorer_map",
        "filled_map.explorer_swamp",
    ),
    (
        "minecraft:village_desert",
        "minecraft:desert_village_map",
        "filled_map.village_desert",
    ),
    (
        "minecraft:village_plains",
        "minecraft:plains_village_map",
        "filled_map.village_plains",
    ),
    (
        "minecraft:village_savanna",
        "minecraft:savanna_village_map",
        "filled_map.village_savanna",
    ),
    (
        "minecraft:village_snowy",
        "minecraft:snowy_village_map",
        "filled_map.village_snowy",
    ),
    (
        "minecraft:village_taiga",
        "minecraft:taiga_village_map",
        "filled_map.village_taiga",
    ),
    (
        "minecraft:red_x",
        "minecraft:buried_treasure_map",
        "filled_map.buried_treasure",
    ),
];

/// `ItemRenameFix.create` map of 5012 (`DataFixers`).
const ITEM_RENAMES: [(&str, &str); 5] = [
    (
        "minecraft:ocean_explorer_map",
        "minecraft:ocean_monument_map",
    ),
    ("minecraft:swamp_explorer_map", "minecraft:swamp_hut_map"),
    (
        "minecraft:trial_explorer_map",
        "minecraft:buried_trial_chambers_map",
    ),
    (
        "minecraft:woodland_explorer_map",
        "minecraft:woodland_mansion_map",
    ),
    (
        "minecraft:jungle_explorer_map",
        "minecraft:jungle_pyramid_map",
    ),
];

/// `DataFixers` 4888 `RenameNameplateToNameTagFix.rename` (`RenameNameplateToNameTagFix`).
const NAMEPLATE_DISTANCE: &str = "minecraft:nameplate_distance";
const NAME_TAG_DISTANCE: &str = "minecraft:name_tag_distance";

/// `ItemStack` data (`ItemStack.CODEC`: `id`, `count`, `components`) at `from`, with the component fixes
/// nested in it (containers, bundles, pot sides, `block_entity_data`, `entity_data`, bees).
///
/// Order follows the keys: attribute ids (4888), pot sides (4996), swing split (5007), explorer map
/// (5008, reads `minecraft:map_decorations`), map colour removal (5008), id rename (5012), block
/// transformer removal (5014), buried treasure name (5016).
pub fn fix_item_stack(stack: &mut Compound, from: i32) {
    if from >= NEWEST_KEY {
        return;
    }
    if let Some(components) = stack.get_compound_mut("components") {
        fix_components(components, from);
    }
    if from < KEY_EXPLORER_MAP {
        explorer_map(stack);
    }
    if from < KEY_ITEM_RENAME {
        item_rename(stack);
    }
    if from < KEY_BURIED_TREASURE_MAP {
        buried_treasure_map(stack);
    }
}

/// The `components` compound of an item stack at `from` (`DataComponentPatch`'s NBT form).
fn fix_components(c: &mut Compound, from: i32) {
    if from < KEY_NAMEPLATE_ATTRIBUTE {
        rename_attribute_ids(c.get_mut("minecraft:attribute_modifiers"), "type");
    }
    if from < KEY_POT_DECORATIONS {
        if let Some(slot) = c.get_mut("minecraft:pot_decorations") {
            if let Some(unpacked) = unpack_pot_decorations(slot) {
                *slot = unpacked;
            }
        }
    }
    if from < KEY_SWING_ANIMATION {
        swing_animation_split(c);
    }
    if from < KEY_MAP_COLOR {
        // `MapColorComponentRemovalFix` (`DataComponentRemainderFix`, `fixComponent` → null).
        c.remove("minecraft:map_color");
    }
    if from < KEY_BLOCK_TRANSFORMER {
        // `RemoveBlockTransformerComponentFix`.
        c.remove("minecraft:block_transformer");
    }
    // Stacks and block/entity data nested in components, as the component schema types them
    // (`schemas/V3818_3`: bees, block_entity_data, bundle_contents, charged_projectiles,
    // container, entity_data, food.using_converts_to, pot_decorations).
    for key in ["minecraft:bundle_contents", "minecraft:charged_projectiles"] {
        list_compounds(c.get_mut(key), |s| fix_item_stack(s, from));
    }
    list_compounds(c.get_mut("minecraft:container"), |slot| {
        compound_of(slot.get_mut("item"), |s| fix_item_stack(s, from));
    });
    if let Some(Tag::Compound(sides)) = c.get_mut("minecraft:pot_decorations") {
        for side in POT_SIDES {
            compound_of(sides.get_mut(side), |s| fix_item_stack(s, from));
        }
    }
    compound_of(c.get_mut("minecraft:food"), |food| {
        compound_of(food.get_mut("using_converts_to"), |s| {
            fix_item_stack(s, from)
        });
    });
    compound_of(c.get_mut("minecraft:block_entity_data"), |be| {
        fix_block_entity(be, from)
    });
    compound_of(c.get_mut("minecraft:entity_data"), |e| fix_entity(e, from));
    list_compounds(c.get_mut("minecraft:bees"), |bee| {
        compound_of(bee.get_mut("entity_data"), |e| fix_entity(e, from));
    });
}

/// `ExplorerMapItemFix.makeRule` (`ExplorerMapItemFix`): a `minecraft:filled_map` whose
/// `minecraft:map_decorations` holds an explorer marker under `+` becomes the explorer item for that
/// decoration. The legacy `minecraft:item_name` (a plain `{translate}` naming the old key) goes too.
fn explorer_map(stack: &mut Compound) {
    if stack.get_str("id") != Some("minecraft:filled_map") {
        return;
    }
    let Some(components) = stack.get_compound("components") else {
        return;
    };
    let Some(marker) = components
        .get_compound("minecraft:map_decorations")
        .and_then(|d| d.get_compound("+"))
    else {
        return;
    };
    let decoration = namespaced(marker.get_str("type").unwrap_or(""));
    let Some(&(_, new_id, legacy_key)) = EXPLORER_MAPS.iter().find(|(ty, _, _)| *ty == decoration)
    else {
        return;
    };
    let drop_name = plain_translation_is(components.get("minecraft:item_name"), legacy_key);
    stack.put_str("id", new_id);
    if drop_name {
        if let Some(components) = stack.get_compound_mut("components") {
            components.remove("minecraft:item_name");
        }
    }
}

/// `ItemRenameFix` for the explorer maps (`DataFixers`): the stack's `id` only.
fn item_rename(stack: &mut Compound) {
    let Some(id) = stack.get_str("id") else {
        return;
    };
    let Some(&(_, to)) = ITEM_RENAMES.iter().find(|(from, _)| *from == id) else {
        return;
    };
    stack.put_str("id", to);
}

/// `UnfilledBuriedTreasureMapFix.fix` (`UnfilledBuriedTreasureMapFix`): a `minecraft:map`
/// whose name is the legacy buried-treasure key gets the new key.
fn buried_treasure_map(stack: &mut Compound) {
    if stack.get_str("id") != Some("minecraft:map") {
        return;
    }
    let Some(components) = stack.get_compound_mut("components") else {
        return;
    };
    if !plain_translation_is(
        components.get("minecraft:item_name"),
        "filled_map.buried_treasure",
    ) {
        return;
    }
    if let Some(Tag::Compound(name)) = components.get_mut("minecraft:item_name") {
        name.put_str("translate", "item.minecraft.buried_treasure_map");
    }
}

/// `SwingAnimationComponentSplitFix` (`SwingAnimationComponentSplitFix`): `swing_animation`
/// becomes `attack_animation` and `interact_animation`, both holding the same value.
fn swing_animation_split(c: &mut Compound) {
    let Some(swing) = c.remove("minecraft:swing_animation") else {
        return;
    };
    c.insert("minecraft:attack_animation", swing.clone());
    c.insert("minecraft:interact_animation", swing);
}

/// `PotDecorationsComponentUnflatteningFix.unpackList`: a 26.2 list of up to four sherd ids
/// becomes the back/left/right/front templates `{id}`. A missing or non-string entry is brick. An empty
/// id leaves the value as it was. `None` when the value is not a list (already unpacked).
fn unpack_pot_decorations(original: &Tag) -> Option<Tag> {
    let Tag::List(ids) = original else {
        return None;
    };
    let mut out = Compound::new();
    for (i, side) in POT_SIDES.iter().enumerate() {
        let id = match ids.0.get(i) {
            Some(Tag::String(s)) => s.as_str(),
            _ => BRICK,
        };
        if id.is_empty() {
            return None;
        }
        let mut template = Compound::new();
        template.put_str("id", id);
        out.put_compound(*side, template);
    }
    Some(Tag::Compound(out))
}

/// `RenameNameplateToNameTagFix` (`AttributesRenameFix`): attribute modifiers (`type`) on an
/// item, or the attribute list (`id`) of an entity or player, renamed from `nameplate_distance`.
/// Only a string value is rewritten (`ExtraDataFixUtils.fixStringField`, `ExtraDataFixUtils`).
fn rename_attribute_ids(list: Option<&mut Tag>, field: &str) {
    list_compounds(list, |entry| {
        if let Some(Tag::String(id)) = entry.get_mut(field) {
            if id.as_str() == NAMEPLATE_DISTANCE {
                *id = NAME_TAG_DISTANCE.to_string();
            }
        }
    });
}

/// `SignsOpFlagFix` (`SignsOpFlagFix`) for the `minecraft:sign` and `minecraft:hanging_sign`
/// block entities: `allow_op_features` is set true.
///
/// The block entity's items (`Items`, a decorated pot's `item`, a jukebox's `RecordItem`, a lectern's
/// `Book`) get [`fix_item_stack`]. The 4996.1 pot `sherds` list is left to the decorated pot reader, see the table above.
pub fn fix_block_entity(be: &mut Compound, from: i32) {
    if from >= NEWEST_KEY {
        return;
    }
    if from < KEY_SIGN_ALLOW_OP
        && matches!(
            be.get_str("id"),
            Some("minecraft:sign" | "minecraft:hanging_sign")
        )
    {
        be.put_bool("allow_op_features", true);
    }
    list_compounds(be.get_mut("Items"), |s| fix_item_stack(s, from));
    for key in ["item", "RecordItem", "Book"] {
        compound_of(be.get_mut(key), |s| fix_item_stack(s, from));
    }
}

/// An entity compound at `from`. Covers:
/// - `VillagerSetVillagerDataFinalized` / `ZombieVillagerSetVillagerDataFinalized` (4763,
///   `VillagerSetVillagerDataFinalized`): `VillagerDataFinalized` is set true.
/// - the attribute list `attributes[].id` (4888, see [`rename_attribute_ids`]);
/// - every item stack the entity holds (`Item`, `item`, `weapon`, `Items`, `Inventory`, `ArmorItems`,
///   `HandItems`, `equipment`, `saddle`, `SaddleItem`, `body_armor_item`, `DecorItem`, `ArmorItem`,
///   `FireworksItem`);
/// - the `TileEntityData` of a falling block, and the `Passengers` (recursively).
pub fn fix_entity(entity: &mut Compound, from: i32) {
    if from >= NEWEST_KEY {
        return;
    }
    if from < KEY_VILLAGER_DATA_FINALIZED
        && matches!(
            entity.get_str("id"),
            Some("minecraft:villager" | "minecraft:zombie_villager")
        )
    {
        entity.put_byte("VillagerDataFinalized", 1);
    }
    fix_attribute_list(entity, from);
    for key in [
        "Item",
        "item",
        "weapon",
        "DecorItem",
        "ArmorItem",
        "FireworksItem",
        "SaddleItem",
        "saddle",
        "body_armor_item",
    ] {
        compound_of(entity.get_mut(key), |s| fix_item_stack(s, from));
    }
    for key in ["Items", "Inventory", "ArmorItems", "HandItems"] {
        list_compounds(entity.get_mut(key), |s| fix_item_stack(s, from));
    }
    if let Some(Tag::Compound(equipment)) = entity.get_mut("equipment") {
        for (_, slot) in equipment.iter_mut() {
            if let Tag::Compound(s) = slot {
                fix_item_stack(s, from);
            }
        }
    }
    compound_of(entity.get_mut("TileEntityData"), |be| {
        fix_block_entity(be, from)
    });
    list_compounds(entity.get_mut("Passengers"), |p| fix_entity(p, from));
}

/// The player's root compound at `from` (`playerdata/<uuid>.dat`). `Inventory` and `EnderItems` are the
/// stacks this port reads. `attributes` gets the 4888 rename, as `PLAYER` does in vanilla.
pub fn fix_player_data(root: &mut Compound, from: i32) {
    if from >= NEWEST_KEY {
        return;
    }
    fix_attribute_list(root, from);
    for key in ["Inventory", "EnderItems"] {
        list_compounds(root.get_mut(key), |s| fix_item_stack(s, from));
    }
}

/// A chunk compound's fixes that are not chunk status: the block entities (their item data),
/// `blending_data.heights` (`BlendingDataNoValueHeightFix`, 5009), flowing fluid ticks (5123), and
/// clearing stale heightmaps on pre-26.4.1 chunks (5141) so they are recomputed from sections.
pub fn fix_chunk(chunk: &mut Compound, from: i32) {
    if from >= NEWEST_KEY {
        return;
    }
    fix_blending_heights(chunk, from);
    fix_fluid_ticks(chunk, from);
    clear_level_chunk_heightmaps(chunk, from);
    list_compounds(chunk.get_mut("block_entities"), |be| {
        fix_block_entity(be, from)
    });
}

/// 26.4.1 schema 5141: drop stored `Heightmaps` from pre-26.4.1 full chunks so the loader
/// recomputes them from block sections (addresses upgraded-world rain-in-caves, missing
/// hostile spawns, and gray map terrain). Intermediate chunks (`noise`, `carvers`, `terrain`)
/// are left intact to preserve their existing upgrade behavior.
fn clear_level_chunk_heightmaps(chunk: &mut Compound, from: i32) {
    if from >= KEY_CLEAR_LEVEL_CHUNK_HEIGHTMAPS {
        return;
    }
    let status = chunk
        .get_str("Status")
        .or_else(|| chunk.get_str("status"))
        .unwrap_or("");
    if matches!(status, "full" | "minecraft:full") {
        chunk.remove("Heightmaps");
    }
}

/// 26.4 schema 5123 (`Remove flowing fluid types fix`): rewrites legacy
/// `minecraft:flowing_water` -> `minecraft:water` and `minecraft:flowing_lava` -> `minecraft:lava`
/// inside saved `fluid_ticks`.
fn fix_fluid_ticks(chunk: &mut Compound, from: i32) {
    if from >= KEY_REMOVE_FLOWING_FLUIDS {
        return;
    }
    list_compounds(chunk.get_mut("fluid_ticks"), |tick| {
        if let Some(Tag::String(id)) = tick.get_mut("i") {
            match id.as_str() {
                "minecraft:flowing_water" => *id = "minecraft:water".to_string(),
                "minecraft:flowing_lava" => *id = "minecraft:lava".to_string(),
                _ => {}
            }
        }
    });
}

/// `BlendingDataNoValueHeightFix` (`BlendingDataNoValueHeightFix`): every height becomes a
/// float. The "no value" sentinel `Double.MAX_VALUE` (and any non-number) becomes `Float.MAX_VALUE`.
/// A `heights` value that is not a list is left as it is.
fn fix_blending_heights(chunk: &mut Compound, from: i32) {
    if from >= KEY_BLENDING_HEIGHTS {
        return;
    }
    let Some(Tag::Compound(blending)) = chunk.get_mut("blending_data") else {
        return;
    };
    let Some(Tag::List(heights)) = blending.get_mut("heights") else {
        return;
    };
    for height in heights.0.iter_mut() {
        let value = height.as_f64().unwrap_or(f64::MAX);
        let fixed = if value == f64::MAX {
            f32::MAX
        } else {
            value as f32
        };
        *height = Tag::Float(fixed);
    }
}

/// The attribute list of an entity or player (`attributes`, each entry's `id`).
fn fix_attribute_list(c: &mut Compound, from: i32) {
    if from < KEY_NAMEPLATE_ATTRIBUTE {
        rename_attribute_ids(c.get_mut("attributes"), "id");
    }
}

/// `ExtraDataFixUtils.getPlainTranslationKey` (`ExtraDataFixUtils`) is `key` for a text
/// component that is exactly `{translate: key}`.
fn plain_translation_is(text: Option<&Tag>, key: &str) -> bool {
    matches!(text, Some(Tag::Compound(c)) if c.len() == 1 && c.get_str("translate") == Some(key))
}

/// `NamespacedSchema.ensureNamespaced`: a bare path is `minecraft:<path>`.
fn namespaced(id: &str) -> String {
    if id.contains(':') {
        id.to_string()
    } else {
        format!("minecraft:{id}")
    }
}

/// Run `f` on every compound entry of a list tag (absent or non-list: nothing).
fn list_compounds(tag: Option<&mut Tag>, mut f: impl FnMut(&mut Compound)) {
    if let Some(Tag::List(list)) = tag {
        for entry in list.0.iter_mut() {
            if let Tag::Compound(c) = entry {
                f(c);
            }
        }
    }
}

/// Run `f` on a compound tag (absent or other type: nothing).
fn compound_of(tag: Option<&mut Tag>, f: impl FnOnce(&mut Compound)) {
    if let Some(Tag::Compound(c)) = tag {
        f(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(id: &str) -> Compound {
        let mut c = Compound::new();
        c.put_str("id", id);
        c.put_int("count", 1);
        c
    }

    fn with_components(mut stack: Compound, components: Compound) -> Compound {
        stack.insert("components", Tag::Compound(components));
        stack
    }

    fn components_of(stack: &Compound) -> &Compound {
        stack.get_compound("components").expect("components")
    }

    fn translate(key: &str) -> Compound {
        let mut c = Compound::new();
        c.put_str("translate", key);
        c
    }

    /// `minecraft:map_decorations` with one explorer marker under `+` (`MapDecoration`: type, x, z, rotation).
    fn map_decorations(decoration: &str) -> Compound {
        let mut marker = Compound::new();
        marker.put_str("type", decoration);
        marker.put_double("x", 0.0);
        marker.put_double("z", 0.0);
        marker.put_float("rotation", 0.0);
        let mut decorations = Compound::new();
        decorations.put_compound("+", marker);
        decorations
    }

    fn explorer_map(decoration: &str, legacy_name: &str) -> Compound {
        let mut components = Compound::new();
        components.put_compound("minecraft:map_decorations", map_decorations(decoration));
        components.put_compound("minecraft:item_name", translate(legacy_name));
        with_components(stack("minecraft:filled_map"), components)
    }

    /// `ExplorerMapItemFix` (5008) then `ItemRenameFix` (5012), `ExplorerMapItemFix`.
    #[test]
    fn filled_map_with_mansion_marker_at_4671_is_woodland_mansion_map() {
        let mut s = explorer_map("minecraft:mansion", "filled_map.mansion");
        fix_item_stack(&mut s, 4671);
        assert_eq!(s.get_str("id"), Some("minecraft:woodland_mansion_map"));
        assert!(
            components_of(&s).get("minecraft:item_name").is_none(),
            "legacy name is dropped"
        );
    }

    /// The legacy name is dropped only when it names the legacy key (`ExplorerMapItemFix`).
    #[test]
    fn explorer_map_keeps_a_custom_name() {
        let mut s = explorer_map("minecraft:mansion", "filled_map.mansion");
        s.get_compound_mut("components")
            .unwrap()
            .put_compound("minecraft:item_name", translate("My map"));
        fix_item_stack(&mut s, 4671);
        assert_eq!(s.get_str("id"), Some("minecraft:woodland_mansion_map"));
        assert_eq!(
            components_of(&s).get_compound("minecraft:item_name"),
            Some(&translate("My map"))
        );
    }

    /// `ExplorerMapItemFix`: a decoration that is not an explorer marker leaves the stack alone.
    #[test]
    fn filled_map_with_other_decoration_is_unchanged() {
        let mut s = explorer_map("minecraft:player", "filled_map.mansion");
        fix_item_stack(&mut s, 4671);
        assert_eq!(s.get_str("id"), Some("minecraft:filled_map"));
    }

    /// `ItemRenameFix` 5012 (`DataFixers`): a 5008 to 5011 id renames; at 5012 it does not.
    #[test]
    fn explorer_map_id_before_5012_is_renamed() {
        let mut s = stack("minecraft:ocean_explorer_map");
        fix_item_stack(&mut s, 5011);
        assert_eq!(s.get_str("id"), Some("minecraft:ocean_monument_map"));

        let mut current = stack("minecraft:ocean_explorer_map");
        fix_item_stack(&mut current, 5012);
        assert_eq!(current.get_str("id"), Some("minecraft:ocean_explorer_map"));
    }

    /// `SwingAnimationComponentSplitFix`: `swing_animation` becomes attack and interact.
    #[test]
    fn swing_animation_splits_into_attack_and_interact() {
        let mut swing = Compound::new();
        swing.put_str("type", "whack");
        swing.put_int("duration", 6);
        let mut components = Compound::new();
        components.put_compound("minecraft:swing_animation", swing.clone());
        let mut s = with_components(stack("minecraft:diamond_sword"), components);
        fix_item_stack(&mut s, 5006);
        let c = components_of(&s);
        assert!(c.get("minecraft:swing_animation").is_none());
        assert_eq!(c.get_compound("minecraft:attack_animation"), Some(&swing));
        assert_eq!(c.get_compound("minecraft:interact_animation"), Some(&swing));
    }

    /// `PotDecorationsComponentUnflatteningFix.unpackList`: missing sides are brick.
    #[test]
    fn pot_decorations_list_unpacks_into_four_sides() {
        let mut components = Compound::new();
        components.insert(
            "minecraft:pot_decorations",
            Tag::List(mc_nbt::List::from_vec(vec![
                Tag::String("minecraft:angler_pottery_sherd".into()),
                Tag::String("minecraft:arms_up_pottery_sherd".into()),
            ])),
        );
        let mut s = with_components(stack("minecraft:decorated_pot"), components);
        fix_item_stack(&mut s, 4995);
        let pot = components_of(&s)
            .get_compound("minecraft:pot_decorations")
            .expect("unpacked");
        let side = |k: &str| {
            pot.get_compound(k)
                .and_then(|c| c.get_str("id"))
                .map(str::to_string)
        };
        assert_eq!(
            side("back").as_deref(),
            Some("minecraft:angler_pottery_sherd")
        );
        assert_eq!(
            side("left").as_deref(),
            Some("minecraft:arms_up_pottery_sherd")
        );
        assert_eq!(side("right").as_deref(), Some(BRICK));
        assert_eq!(side("front").as_deref(), Some(BRICK));
    }

    /// `PotDecorationsComponentUnflatteningFix`: an empty id leaves the value unchanged.
    #[test]
    fn pot_decorations_with_empty_id_is_unchanged() {
        let list = Tag::List(mc_nbt::List::from_vec(vec![Tag::String(String::new())]));
        assert_eq!(unpack_pot_decorations(&list), None);
    }

    /// `RemoveBlockTransformerComponentFix` at 5014, not at 5015.
    #[test]
    fn block_transformer_component_is_removed_before_5014() {
        let mut components = Compound::new();
        components.put_compound("minecraft:block_transformer", Compound::new());
        let mut s = with_components(stack("minecraft:stone"), components);
        fix_item_stack(&mut s, 5013);
        assert!(
            components_of(&s)
                .get("minecraft:block_transformer")
                .is_none()
        );

        let mut kept = Compound::new();
        kept.put_compound("minecraft:block_transformer", Compound::new());
        let mut current = with_components(stack("minecraft:stone"), kept);
        fix_item_stack(&mut current, 5014);
        assert!(
            components_of(&current)
                .get("minecraft:block_transformer")
                .is_some()
        );
    }

    /// `MapColorComponentRemovalFix` (`DataComponentRemainderFix`) removes `minecraft:map_color`.
    #[test]
    fn map_color_component_is_removed_before_5008_only() {
        let mut components = Compound::new();
        components.put_int("minecraft:map_color", 0x123456);
        let mut s = with_components(stack("minecraft:filled_map"), components.clone());
        fix_item_stack(&mut s, 5007);
        assert!(components_of(&s).get("minecraft:map_color").is_none());

        let mut current = with_components(stack("minecraft:filled_map"), components);
        fix_item_stack(&mut current, 5008);
        assert!(components_of(&current).get("minecraft:map_color").is_some());
    }

    /// `UnfilledBuriedTreasureMapFix`: a `minecraft:map` named with the legacy key gets the new one.
    #[test]
    fn unfilled_buried_treasure_map_gets_the_new_name_key() {
        let mut components = Compound::new();
        components.put_compound(
            "minecraft:item_name",
            translate("filled_map.buried_treasure"),
        );
        let mut s = with_components(stack("minecraft:map"), components);
        fix_item_stack(&mut s, 5015);
        assert_eq!(
            components_of(&s).get_compound("minecraft:item_name"),
            Some(&translate("item.minecraft.buried_treasure_map"))
        );

        let mut current = with_components(stack("minecraft:map"), {
            let mut c = Compound::new();
            c.put_compound(
                "minecraft:item_name",
                translate("filled_map.buried_treasure"),
            );
            c
        });
        fix_item_stack(&mut current, 5016);
        assert_eq!(
            components_of(&current).get_compound("minecraft:item_name"),
            Some(&translate("filled_map.buried_treasure"))
        );
    }

    /// `RenameNameplateToNameTagFix` (4888): the item attribute modifier `type` is renamed.
    #[test]
    fn nameplate_distance_modifier_is_renamed_on_an_item() {
        let mut modifier = Compound::new();
        modifier.put_str("type", "minecraft:nameplate_distance");
        modifier.put_str("id", "minecraft:x");
        let mut components = Compound::new();
        components.insert(
            "minecraft:attribute_modifiers",
            Tag::List(mc_nbt::List::from_vec(vec![Tag::Compound(modifier)])),
        );
        let mut s = with_components(stack("minecraft:spyglass"), components);
        fix_item_stack(&mut s, 4671);
        let Some(Tag::List(list)) = components_of(&s).get("minecraft:attribute_modifiers") else {
            panic!("modifiers list");
        };
        let entry = list.get_compound(0).expect("modifier");
        assert_eq!(entry.get_str("type"), Some("minecraft:name_tag_distance"));
    }

    /// `VillagerSetVillagerDataFinalized`: a villager below 4763 gets `VillagerDataFinalized` true;
    /// at 4763 it does not; a non-villager never does.
    #[test]
    fn villager_data_finalized_is_set_below_4763() {
        let mut villager = Compound::new();
        villager.put_str("id", "minecraft:villager");
        fix_entity(&mut villager, 4671);
        assert_eq!(villager.get_byte("VillagerDataFinalized"), Some(1));

        let mut zombie = Compound::new();
        zombie.put_str("id", "minecraft:zombie_villager");
        fix_entity(&mut zombie, 4762);
        assert_eq!(zombie.get_byte("VillagerDataFinalized"), Some(1));

        let mut current = Compound::new();
        current.put_str("id", "minecraft:villager");
        fix_entity(&mut current, 4763);
        assert!(current.get("VillagerDataFinalized").is_none());

        let mut cow = Compound::new();
        cow.put_str("id", "minecraft:cow");
        fix_entity(&mut cow, 4671);
        assert!(cow.get("VillagerDataFinalized").is_none());
    }

    /// `SignsOpFlagFix`: a sign or hanging sign below 5002 gets `allow_op_features` true.
    #[test]
    fn sign_block_entities_get_allow_op_features_below_5002() {
        for id in ["minecraft:sign", "minecraft:hanging_sign"] {
            let mut sign = Compound::new();
            sign.put_str("id", id);
            fix_block_entity(&mut sign, 5001);
            assert_eq!(sign.get_bool("allow_op_features"), Some(true), "{id}");
        }
        let mut current = Compound::new();
        current.put_str("id", "minecraft:sign");
        fix_block_entity(&mut current, 5002);
        assert!(current.get("allow_op_features").is_none());
    }

    /// `BlendingDataNoValueHeightFix`: the `Double.MAX_VALUE` sentinel becomes `Float.MAX_VALUE`,
    /// other doubles become floats.
    #[test]
    fn blending_heights_become_floats_with_the_sentinel_mapped() {
        let mut blending = Compound::new();
        blending.insert(
            "heights",
            Tag::List(mc_nbt::List::from_vec(vec![
                Tag::Double(f64::MAX),
                Tag::Double(1.5),
                Tag::Int(2),
            ])),
        );
        let mut chunk = Compound::new();
        chunk.put_compound("blending_data", blending);
        fix_chunk(&mut chunk, 5008);
        let Some(Tag::Compound(b)) = chunk.get("blending_data") else {
            panic!("blending")
        };
        let Some(Tag::List(heights)) = b.get("heights") else {
            panic!("heights")
        };
        assert_eq!(
            heights.0,
            vec![Tag::Float(f32::MAX), Tag::Float(1.5), Tag::Float(2.0)]
        );
    }

    /// Container and bundle stacks inside an item component take the same item fixes.
    #[test]
    fn nested_stacks_in_components_are_fixed() {
        let inner = stack("minecraft:ocean_explorer_map");
        let mut slot = Compound::new();
        slot.put_byte("slot", 0);
        slot.put_compound("item", inner);
        let mut components = Compound::new();
        components.insert(
            "minecraft:container",
            Tag::List(mc_nbt::List::from_vec(vec![Tag::Compound(slot)])),
        );
        components.insert(
            "minecraft:bundle_contents",
            Tag::List(mc_nbt::List::from_vec(vec![Tag::Compound(stack(
                "minecraft:woodland_explorer_map",
            ))])),
        );
        let mut shulker = with_components(stack("minecraft:shulker_box"), components);
        fix_item_stack(&mut shulker, 5011);

        let c = components_of(&shulker);
        let Some(Tag::List(container)) = c.get("minecraft:container") else {
            panic!("container")
        };
        let item = container
            .get_compound(0)
            .and_then(|s| s.get_compound("item"))
            .expect("item");
        assert_eq!(item.get_str("id"), Some("minecraft:ocean_monument_map"));
        let Some(Tag::List(bundle)) = c.get("minecraft:bundle_contents") else {
            panic!("bundle")
        };
        assert_eq!(
            bundle.get_compound(0).and_then(|s| s.get_str("id")),
            Some("minecraft:woodland_mansion_map")
        );
    }

    /// Data at 5016 or later is untouched (no fixer keys above 5016).
    #[test]
    fn current_data_is_untouched() {
        let mut s = stack("minecraft:ocean_explorer_map");
        fix_item_stack(&mut s, 5016);
        assert_eq!(s.get_str("id"), Some("minecraft:ocean_explorer_map"));
    }

    /// `ExtraDataFixUtils.getPlainTranslationKey`: a component with a second key is not plain.
    #[test]
    fn plain_translation_needs_exactly_one_key() {
        let mut two = translate("filled_map.buried_treasure");
        two.put_str("color", "gold");
        assert!(!plain_translation_is(
            Some(&Tag::Compound(two)),
            "filled_map.buried_treasure"
        ));
    }

    /// `DayTimeToClockFix` (4766, `DayTimeToClockFix`): `DayTime` becomes
    /// `world_clocks.minecraft:overworld` = `{total_ticks: DayTime, paused: false}`.
    #[test]
    fn day_time_becomes_the_overworld_clock_below_4766() {
        let mut data = Compound::new();
        data.put_long("Time", 99_999);
        data.put_long("DayTime", 12_000);
        fix_level_dat(&mut data, 4671);
        assert!(data.get("DayTime").is_none(), "DayTime is removed");
        let clock = data
            .get_compound("world_clocks")
            .and_then(|c| c.get_compound(OVERWORLD_CLOCK))
            .expect("world_clocks.minecraft:overworld");
        assert_eq!(
            clock.get("total_ticks").and_then(Tag::as_f64),
            Some(12_000.0)
        );
        assert_eq!(clock.get_byte("paused"), Some(0), "paused is written false");
    }

    /// `DayTimeToClockFix`: without `DayTime` the clock takes `Time` (`asLong`'s default).
    #[test]
    fn clock_defaults_to_game_time_without_day_time() {
        let mut data = Compound::new();
        data.put_long("Time", 700);
        fix_level_dat(&mut data, 4671);
        let ticks = data
            .get_compound("world_clocks")
            .and_then(|c| c.get_compound(OVERWORLD_CLOCK))
            .and_then(|c| c.get("total_ticks"))
            .and_then(Tag::as_f64);
        assert_eq!(ticks, Some(700.0));
    }

    /// `LevelDatDifficultyFix`: the int maps to the name, the two flags follow, and the
    /// three legacy keys are removed.
    #[test]
    fn difficulty_keys_become_difficulty_settings_below_4771() {
        let mut data = Compound::new();
        data.put_int("Difficulty", 3);
        data.put_byte("hardcore", 1);
        data.put_byte("DifficultyLocked", 1);
        fix_level_dat(&mut data, 4671);
        let settings = data
            .get_compound("difficulty_settings")
            .expect("difficulty_settings");
        assert_eq!(settings.get_str("difficulty"), Some("hard"));
        assert_eq!(settings.get_bool("hardcore"), Some(true));
        assert_eq!(settings.get_bool("locked"), Some(true));
        assert!(data.get("Difficulty").is_none());
        assert!(data.get("hardcore").is_none());
        assert!(data.get("DifficultyLocked").is_none());
    }

    /// `LevelDatDifficultyFix`: 0/1/3 map to peaceful/easy/hard, everything else
    /// (including a missing key, `asInt(2)`) to normal.
    #[test]
    fn difficulty_names_follow_the_vanilla_switch() {
        for (raw, want) in [
            (0, "peaceful"),
            (1, "easy"),
            (2, "normal"),
            (3, "hard"),
            (7, "normal"),
        ] {
            let mut data = Compound::new();
            data.put_int("Difficulty", raw);
            fix_level_dat(&mut data, 4671);
            assert_eq!(
                data.get_compound("difficulty_settings")
                    .and_then(|d| d.get_str("difficulty")),
                Some(want),
                "Difficulty {raw}"
            );
        }
        let mut missing = Compound::new();
        fix_level_dat(&mut missing, 4671);
        assert_eq!(
            missing
                .get_compound("difficulty_settings")
                .and_then(|d| d.get_str("difficulty")),
            Some("normal"),
            "a missing Difficulty reads as 2 (normal)"
        );
    }

    /// A 4766 world is past `DayTimeToClockFix` but still gets `LevelDatDifficultyFix`.
    #[test]
    fn day_time_is_kept_at_4766_and_difficulty_still_fixed() {
        let mut data = Compound::new();
        data.put_long("DayTime", 5_000);
        data.put_int("Difficulty", 1);
        fix_level_dat(&mut data, 4766);
        assert!(
            data.get("DayTime").is_some(),
            "4766 does not run the clock fixer"
        );
        assert!(data.get("world_clocks").is_none());
        assert_eq!(
            data.get_compound("difficulty_settings")
                .and_then(|d| d.get_str("difficulty")),
            Some("easy")
        );
    }

    /// A 4771 world is past both fixers: nothing is rewritten.
    #[test]
    fn level_dat_at_4771_is_untouched() {
        let mut data = Compound::new();
        data.put_long("DayTime", 5_000);
        data.put_int("Difficulty", 1);
        fix_level_dat(&mut data, 4771);
        assert!(data.get("DayTime").is_some());
        assert!(data.get("Difficulty").is_some());
        assert!(data.get("difficulty_settings").is_none());
        assert!(data.get("world_clocks").is_none());
    }
}
