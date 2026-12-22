//! Coverage matrix vs the extracted block/item/entity registries.
//!
//! Fails listing ids when a registry entry has no coverage row or no valid
//! status, when a coverage row names an id missing from the registry, or when
//! a `ported` row has an empty `rust` list / a path that does not exist
//! relative to the repo root.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use mc_data::block::Block;
use mc_data::entity::EntityType;
use mc_data::item::Item;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn coverage_path(kind: &str) -> PathBuf {
    let name = match kind {
        "block" => "blocks.toml",
        "item" => "items.toml",
        "entity" => "entities.toml",
        other => panic!("unknown coverage kind {other}"),
    };
    repo_root().join("coverage").join(name)
}

#[derive(Debug)]
struct Entry {
    status: Option<String>,
    note: String,
    rust: Vec<String>,
}

fn load(kind: &str) -> Result<(PathBuf, toml::map::Map<String, toml::Value>), String> {
    let path = coverage_path(kind);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    let v: toml::Value = text
        .parse()
        .map_err(|e| format!("parse {}: {e}", path.display()))?;
    let table = v
        .get(kind)
        .and_then(|x| x.as_table())
        .cloned()
        .ok_or_else(|| format!("{}: missing [{kind}.…] tables", path.display()))?;
    Ok((path, table))
}

fn parse_entry(row: &toml::Value) -> Entry {
    let table = row.as_table();
    Entry {
        status: table
            .and_then(|t| t.get("status"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        note: table
            .and_then(|t| t.get("note"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_default(),
        rust: table
            .and_then(|t| t.get("rust"))
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn check_kind(kind: &str, registry: BTreeSet<String>) {
    let (path, table) = load(kind).unwrap_or_else(|e| panic!("{e}"));
    let root = repo_root();
    let mut missing_entry = Vec::new();
    let mut bad_status = Vec::new();
    let mut unknown_id = Vec::new();
    let mut bad_rust = Vec::new();

    for id in &registry {
        match table.get(id) {
            None => missing_entry.push(id.clone()),
            Some(row) => {
                let e = parse_entry(row);
                match e.status.as_deref() {
                    Some("ported") | Some("inert") | Some("accepted") => {
                        if e.status.as_deref() == Some("accepted") && e.note.trim().is_empty() {
                            bad_status.push(format!("{id}: accepted without a note"));
                        }
                        if e.status.as_deref() == Some("ported") {
                            if e.rust.is_empty() {
                                bad_rust.push(format!("{id}: empty rust list"));
                            }
                            for p in &e.rust {
                                if !root.join(p).exists() {
                                    bad_rust.push(format!("{id}: missing {p}"));
                                }
                            }
                        }
                    }
                    other => bad_status.push(format!("{id}: {:?}", other)),
                }
            }
        }
    }
    for (id, row) in &table {
        if let Some(tbl) = row.as_table() {
            assert!(
                !tbl.contains_key("java"),
                "{kind} {id}: coverage entry must not contain Mojang `java` path field"
            );
        }
    }
    for id in table.keys() {
        if !registry.contains(id) {
            unknown_id.push(id.clone());
        }
    }

    let mut msg = String::new();
    if !missing_entry.is_empty() {
        msg.push_str(&format!(
            "\n{} registry ids have no coverage entry in {}:\n  {}\n",
            missing_entry.len(),
            path.display(),
            missing_entry.join("\n  ")
        ));
    }
    if !bad_status.is_empty() {
        msg.push_str(&format!(
            "\n{} coverage entries have no valid status (ported|inert|accepted):\n  {}\n",
            bad_status.len(),
            bad_status.join("\n  ")
        ));
    }
    if !unknown_id.is_empty() {
        msg.push_str(&format!(
            "\n{} coverage entries have no registry id:\n  {}\n",
            unknown_id.len(),
            unknown_id.join("\n  ")
        ));
    }
    if !bad_rust.is_empty() {
        msg.push_str(&format!(
            "\n{} ported entries have empty/missing rust paths:\n  {}\n",
            bad_rust.len(),
            bad_rust.join("\n  ")
        ));
    }
    if !msg.is_empty() {
        panic!("coverage {kind} failed:{msg}");
    }
}

#[test]
fn blocks_covered() {
    let ids = (0..Block::count())
        .map(|i| Block(i as u16).name().to_string())
        .collect();
    check_kind("block", ids);
}

#[test]
fn items_covered() {
    let ids = (0..Item::count())
        .map(|i| Item(i as u16).name().to_string())
        .collect();
    check_kind("item", ids);
}

#[test]
fn entities_covered() {
    let ids = (0..EntityType::count())
        .map(|i| EntityType(i as u16).name().to_string())
        .collect();
    check_kind("entity", ids);
}

#[test]
fn coverage_files_live_at_repo_root() {
    for kind in ["block", "item", "entity"] {
        let p = coverage_path(kind);
        assert!(p.is_file(), "missing {}", p.display());
        assert!(Path::new(p.file_name().unwrap()).extension().unwrap() == "toml");
    }
}
