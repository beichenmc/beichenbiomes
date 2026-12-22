//! Every 26.3 vanilla data file this crate's decoders cover must decode, with the exact file
//! counts asserted so a skipped or silently-dropped file cannot hide.
//!
//! Root: `.vanilla/generated/data/minecraft`, the active 26.3 tree the assets were regenerated from
//! (`tools/extractor/gen_loot.js`). The crate's own `assets/` copies are checked separately by
//! `vanilla_guard`, `block_drops` and `trades`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

fn generated(dir: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let primary = root.join(".vanilla/generated/data/minecraft").join(dir);
    if primary.exists() {
        primary
    } else {
        root.join(format!(".vanilla-cache/{}/generated/data/minecraft", mc_data::GAME_VERSION)).join(dir)
    }
}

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

fn decode_all(dir: &str, want: usize, decode: impl Fn(&Value) -> Result<(), String>) {
    let files = json_files(&generated(dir));
    assert_eq!(files.len(), want, "{dir}: file count");
    let failures: Vec<String> = files
        .iter()
        .filter_map(|f| decode(&read_json(f)).err().map(|e| format!("{}: {e}", f.display())))
        .collect();
    assert!(failures.is_empty(), "{} of {} {dir} files failed:\n{}", failures.len(), files.len(), failures.join("\n"));
}

#[test]
fn every_26_3_loot_table_decodes() {
    decode_all("loot_table", 1473, |v| {
        mc_loot::parse_table(v).map(|_| ()).map_err(|e| format!("{e:?}"))
    });
}

#[test]
fn every_26_3_predicate_decodes() {
    decode_all("predicate", 3, |v| {
        mc_loot::parse_predicate_entry(v).map(|_| ()).map_err(|e| format!("{e:?}"))
    });
}

#[test]
fn every_26_3_item_modifier_decodes() {
    // Vanilla 26.3 ships no item modifiers; the directory is absent, and the decoder is still
    // exercised through the trade and loot-function corpora above.
    decode_all("item_modifier", 0, |v| {
        mc_loot::parse_item_modifier(v).map(|_| ()).map_err(|e| format!("{e:?}"))
    });
}

#[test]
fn every_26_3_trade_and_trade_set_decodes() {
    decode_all("villager_trade", 393, |v| {
        mc_loot::parse_trade_entry(v).map(|_| ()).map_err(|e| e)
    });
    decode_all("trade_set", 68, |v| {
        mc_loot::parse_trade_set_entry(v).map(|_| ()).map_err(|e| e)
    });
}

#[test]
fn every_26_3_trade_tag_decodes() {
    decode_all("tags/villager_trade", 73, |v| {
        mc_loot::parse_trade_tag(v).map(|_| ()).map_err(|e| e)
    });
}

#[test]
fn every_26_3_context_provider_decodes() {
    // 26.3's `minecraft:context_int_provider` / `context_float_provider` registries: the number
    // providers the loot pool `rolls`/`count` fields and the cooking recipes reference.
    decode_all("context_int_provider", 26, |v| {
        mc_loot::parse_context_provider(v).map(|_| ()).map_err(|e| format!("{e:?}"))
    });
    decode_all("context_float_provider", 4, |v| {
        mc_loot::parse_context_provider(v).map(|_| ()).map_err(|e| format!("{e:?}"))
    });
}

#[test]
fn every_26_3_enchantment_provider_decodes() {
    decode_all("enchantment_provider", 7, |v| {
        let tag = mc_nbt::json::json_to_nbt(v);
        match tag.as_compound().and_then(mc_loot::parse_enchantment_provider) {
            Some(_) => Ok(()),
            None => Err("provider did not decode".to_string()),
        }
    });
}
