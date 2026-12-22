//! A world whose player data still lives in the legacy `playerdata/` directory boots, finds the
//! player's inventory, and ends with the files under vanilla's `players/` paths
//! (`PlayerStorageFileFix`, 4772, `PlayerStorageFileFix`; `LevelResource`).

use std::path::{Path, PathBuf};

use beichen_world::playerdata::{advancements_path, read_player_data};
use mc_nbt::{Compound, List, Tag};
use uuid::Uuid;

fn temp_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "beichen-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

/// A 4671 `level.dat`: the Java UHC lobby's version, the oldest world this port loads.
fn write_level_dat(dir: &Path) {
    let mut data = Compound::new();
    data.put_int("DataVersion", 4671);
    data.put_byte("initialized", 1);
    let mut root = Compound::new();
    root.insert("Data", Tag::Compound(data));
    let bytes = mc_nbt::write_gzip_named("", &root).unwrap();
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("level.dat"), bytes).unwrap();
}

/// `World::open` (which runs `read_level_dat`, where the migration is wired) finds the inventory
/// that was saved in the legacy directory and leaves every file under `players/`.
#[test]
fn a_legacy_playerdata_world_boots_and_ends_under_players() {
    let dir = temp_dir("legacy-playerdata");
    let _ = std::fs::remove_dir_all(&dir);
    write_level_dat(&dir);
    let uuid = Uuid::from_u128(0x0000_0000_0000_0000_0000_0000_0000_00c1);

    // The legacy layout: `<world>/playerdata/<uuid>.dat` with one inventory stack.
    let mut stack = Compound::new();
    stack.put_byte("Slot", 0);
    stack.put_str("id", "minecraft:gold_ingot");
    stack.put_int("count", 5);
    let mut player = Compound::new();
    player.put_int("DataVersion", 4671);
    player.insert(
        "Inventory",
        Tag::List(List::from_vec(vec![Tag::Compound(stack)])),
    );
    let bytes = mc_nbt::write_gzip_named("", &player).unwrap();
    std::fs::create_dir_all(dir.join("playerdata")).unwrap();
    std::fs::write(dir.join("playerdata").join(format!("{uuid}.dat")), bytes).unwrap();
    std::fs::create_dir_all(dir.join("advancements")).unwrap();
    std::fs::write(dir.join("advancements").join(format!("{uuid}.json")), b"{}").unwrap();
    std::fs::create_dir_all(dir.join("stats")).unwrap();
    std::fs::write(dir.join("stats").join(format!("{uuid}.json")), b"{}").unwrap();

    let world = beichen_world::World::open(dir.clone(), None).expect("world opens");

    let data = read_player_data(&dir, &uuid);
    let slot = data.inventory[0]
        .0
        .as_ref()
        .expect("the inventory came from the legacy file");
    assert_eq!(slot.item.name(), "minecraft:gold_ingot");
    assert_eq!(slot.count, 5);

    assert!(
        dir.join("players/data")
            .join(format!("{uuid}.dat"))
            .is_file(),
        "playerdata -> players/data"
    );
    assert!(
        advancements_path(&dir, &uuid).is_file(),
        "advancements -> players/advancements"
    );
    assert!(
        dir.join("players/stats")
            .join(format!("{uuid}.json"))
            .is_file(),
        "stats -> players/stats"
    );
    assert!(
        !dir.join("playerdata").exists(),
        "the emptied legacy directory is removed"
    );
    assert!(!dir.join("advancements").exists());
    assert!(!dir.join("stats").exists());

    // Idempotent: a second open (a restart) is a no-op.
    drop(world);
    let _world = beichen_world::World::open(dir.clone(), None).expect("reopen");
    assert!(
        dir.join("players/data")
            .join(format!("{uuid}.dat"))
            .is_file()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
