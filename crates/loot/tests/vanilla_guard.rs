//! Guard over the vanilla data the port must read: every loot function id registered in
//! `LootItemFunctions.bootstrap` is recognised, and every generated vanilla loot table and item
//! modifier JSON parses with no unknown function (`.vanilla/generated/data/minecraft`).

use std::fs;
use std::path::{Path, PathBuf};

use mc_loot::{parse_item_modifier, parse_table};
use serde_json::{json, Value};

/// The `LootItemFunctions.bootstrap` registrations, in source order
/// (`world/level/storage/loot/functions/LootItemFunctions`).
const VANILLA_FUNCTIONS: [&str; 43] = [
    "set_count",
    "set_item",
    "enchant_with_levels",
    "enchant_randomly",
    "set_enchantments",
    "set_custom_data",
    "set_components",
    "furnace_smelt",
    "enchanted_count_increase",
    "set_damage",
    "set_attributes",
    "set_name",
    "exploration_map",
    "set_stew_effect",
    "copy_name",
    "set_contents",
    "modify_contents",
    "filtered",
    "limit_count",
    "apply_bonus",
    "set_loot_table",
    "explosion_decay",
    "set_lore",
    "fill_player_head",
    "copy_custom_data",
    "copy_state",
    "set_banner_pattern",
    "set_potion",
    "set_random_dyes",
    "set_random_potion",
    "set_instrument",
    "reference",
    "sequence",
    "copy_components",
    "set_fireworks",
    "set_firework_explosion",
    "set_book_cover",
    "set_written_book_pages",
    "set_writable_book_pages",
    "toggle_tooltips",
    "set_ominous_bottle_amplifier",
    "set_custom_model_data",
    "discard",
];

/// Vanilla functions the port does not evaluate yet. Every one of the 43 is implemented, so the
/// list is empty; the guard keeps the shape for the next function that lands unported.
const UNPORTED: [&str; 0] = [];

/// `.vanilla/generated/data/minecraft/<dir>` (or `.vanilla-cache/26.3/generated/...`) from the workspace root.
fn generated(dir: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let primary = root.join(".vanilla/generated/data/minecraft").join(dir);
    if primary.exists() {
        primary
    } else {
        root.join(format!(".vanilla-cache/{}/generated/data/minecraft", mc_data::GAME_VERSION)).join(dir)
    }
}

/// Every `.json` under `dir`, sorted. An absent directory holds nothing.
fn json_files(dir: &Path) -> Vec<PathBuf> {
    if !dir.exists() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(d) = pending.pop() {
        for entry in fs::read_dir(&d).unwrap_or_else(|e| panic!("read {}: {e}", d.display())) {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|x| x == "json") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()))
}

#[test]
fn vanilla_function_ids_parse_except_the_named_gaps() {
    let mut unsupported = Vec::new();
    for name in VANILLA_FUNCTIONS {
        if let Err(e) = parse_item_modifier(&json!({ "function": format!("minecraft:{name}") })) {
            if format!("{e:?}").contains("unsupported loot function") {
                unsupported.push(name);
            }
        }
    }
    assert_eq!(unsupported, UNPORTED, "vanilla function ids the port does not recognise");
}

#[test]
fn every_vanilla_loot_table_parses_with_no_unknown_function() {
    let dir = generated("loot_table");
    let files = json_files(&dir);
    assert!(!files.is_empty(), "no vanilla loot tables under {}", dir.display());
    let failures: Vec<String> = files
        .iter()
        .filter_map(|f| parse_table(&read_json(f)).err().map(|e| format!("{}: {e:?}", f.display())))
        .collect();
    assert!(failures.is_empty(), "{} of {} loot tables failed:\n{}", failures.len(), files.len(), failures.join("\n"));
}

#[test]
fn every_vanilla_item_modifier_parses_with_no_unknown_function() {
    // Vanilla ships no item modifiers (`data/minecraft/item_modifier` is absent); the walk still
    // covers any that appear in the generated data.
    let files = json_files(&generated("item_modifier"));
    let failures: Vec<String> = files
        .iter()
        .filter_map(|f| parse_item_modifier(&read_json(f)).err().map(|e| format!("{}: {e:?}", f.display())))
        .collect();
    assert!(failures.is_empty(), "{} of {} item modifiers failed:\n{}", failures.len(), files.len(), failures.join("\n"));
}
