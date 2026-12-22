//! Whole-corpus guard for the 26.3 loot tables (`data/minecraft/loot_table/**`,
//! 1447 files). The expected set is read from the vanilla files on disk, not from
//! the port's own tables (rule 20: a regression guard, not an oracle comparison).
//!
//! 1. every corpus file is embedded under its resource name, and nothing else is;
//! 2. every `minecraft:<table dir>/…` string in the corpus names an embedded table,
//!    so a nested `loot_table` reference cannot silently resolve to nothing;
//! 3. every embedded table evaluates with the default context over several seeds
//!    without panicking, and each emitted stack is non-empty and no larger than its
//!    item's max stack size (`LootTable.createStackSplitter`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use mc_loot::{eval_table_with_tables_and_enchantments, LootContext, LootTables};
use rand::rngs::StdRng;
use rand::SeedableRng;
use serde_json::Value;

/// Pinned file count of `data/minecraft/loot_table/**` in the 26.4 corpus.
const CORPUS_FILES: usize = 1473;
/// Seeds per table for the evaluation pass.
const SEEDS: u64 = 8;

fn corpus_root() -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let primary = root.join(".vanilla/generated/data/minecraft/loot_table");
    if primary.is_dir() {
        primary
    } else {
        root.join(format!(".vanilla-cache/{}/generated/data/minecraft/loot_table", mc_data::GAME_VERSION))
    }
}

/// Collect `(minecraft:<path without .json>, file)` for every JSON file under `dir`.
fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(dir).expect("readable corpus directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            walk(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "json") {
            let rel = path.strip_prefix(root).expect("under corpus root").with_extension("");
            let rel = rel.to_str().expect("utf-8 corpus path");
            out.push((format!("minecraft:{rel}"), path));
        }
    }
}

fn corpus() -> Vec<(String, PathBuf)> {
    let root = corpus_root();
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    assert_eq!(files.len(), CORPUS_FILES, "pinned 26.3 loot_table file count");
    files
}

fn embedded() -> BTreeSet<String> {
    LootTables::vanilla()
        .expect("every embedded table parses")
        .iter()
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// Table directories: the first path segment of each `minecraft:<dir>/…` name.
fn table_dirs(names: &BTreeSet<String>) -> BTreeSet<String> {
    names
        .iter()
        .filter_map(|name| {
            let (dir, _) = name.strip_prefix("minecraft:")?.split_once('/')?;
            Some(dir.to_owned())
        })
        .collect()
}

/// Every string value that names a table under one of `dirs`.
fn table_refs(value: &Value, dirs: &BTreeSet<String>, out: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => {
            let names_a_table = s
                .strip_prefix("minecraft:")
                .and_then(|path| path.split_once('/'))
                .is_some_and(|(dir, _)| dirs.contains(dir));
            if names_a_table {
                out.insert(s.clone());
            }
        }
        Value::Array(items) => items.iter().for_each(|v| table_refs(v, dirs, out)),
        Value::Object(map) => map.values().for_each(|v| table_refs(v, dirs, out)),
        _ => {}
    }
}

#[test]
fn every_26_3_loot_table_is_embedded_under_its_resource_name() {
    let corpus: BTreeSet<String> = corpus().into_iter().map(|(name, _)| name).collect();
    let embedded = embedded();
    let missing: Vec<&String> = corpus.difference(&embedded).collect();
    let extra: Vec<&String> = embedded.difference(&corpus).collect();
    assert!(missing.is_empty(), "corpus tables not embedded: {missing:?}");
    assert!(extra.is_empty(), "embedded tables not in the corpus: {extra:?}");
}

#[test]
fn every_loot_table_reference_in_the_corpus_resolves_to_an_embedded_table() {
    let names: BTreeSet<String> = corpus().into_iter().map(|(name, _)| name).collect();
    let dirs = table_dirs(&names);
    let mut refs = BTreeSet::new();
    for (_, path) in corpus() {
        let text = fs::read_to_string(&path).expect("readable corpus file");
        let json: Value = serde_json::from_str(&text).expect("valid corpus JSON");
        table_refs(&json, &dirs, &mut refs);
    }
    assert!(!refs.is_empty(), "the walk found loot_table references");
    let embedded = embedded();
    let dangling: Vec<&String> = refs.iter().filter(|r| !embedded.contains(*r)).collect();
    assert!(
        dangling.is_empty(),
        "references to tables that are not embedded: {dangling:?}"
    );
}

#[test]
fn every_embedded_loot_table_evaluates_to_valid_stacks() {
    let tables = LootTables::vanilla().expect("every embedded table parses");
    let enchantments = mc_rules::enchant::registry();
    let ctx = LootContext::default();
    let mut stacks_seen = 0usize;
    let mut violations = Vec::new();
    for (name, table) in tables.iter() {
        for seed in 0..SEEDS {
            let mut rng = StdRng::seed_from_u64(seed);
            let stacks =
                eval_table_with_tables_and_enchantments(table, &ctx, Some(tables), enchantments, &mut rng);
            for stack in stacks {
                stacks_seen += 1;
                let max = i32::from(stack.item.max_stack_size());
                if stack.count < 1 || stack.count > max {
                    violations.push(format!(
                        "{name} seed {seed}: item {} count {} (max {max})",
                        stack.item.0, stack.count
                    ));
                }
            }
        }
    }
    assert!(stacks_seen > 0, "the corpus produced stacks");
    assert!(
        violations.is_empty(),
        "{} invalid stacks, first: {:?}",
        violations.len(),
        violations.iter().take(10).collect::<Vec<_>>()
    );
}

/// Table names the server rolls by literal resource name (`named_table_drops` and
/// `tables.get` in `crates/server/src/gameplay`). `charged_creeper/root` was not
/// embedded before 2d, so the powered-creeper mob head drop (`mobs/creeper.rs:340`)
/// silently came back empty. Regression guard, self-derived from the call sites.
#[test]
fn named_tables_the_server_rolls_by_name_are_embedded() {
    const NAMED: &[&str] = &[
        "minecraft:charged_creeper/root",
        "minecraft:harvest/beehive",
        "minecraft:harvest/cave_vine",
        "minecraft:harvest/sweet_berry_bush",
        "minecraft:gameplay/piglin_bartering",
        "minecraft:gameplay/fishing",
        "minecraft:gameplay/cat_morning_gift",
        "minecraft:gameplay/sniffer_digging",
        "minecraft:shearing/sheep",
    ];
    let tables = LootTables::vanilla().expect("every embedded table parses");
    let missing: Vec<&str> = NAMED.iter().copied().filter(|name| tables.get(name).is_none()).collect();
    assert!(missing.is_empty(), "server-named tables not embedded: {missing:?}");
}
