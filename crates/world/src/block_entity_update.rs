//! Which block-entity data reaches the client, per type, as vanilla 26.3 sends it.
//!
//! Two packets carry block-entity data, and both take their payload from `BlockEntity.getUpdateTag`:
//! - the chunk packet's block-entity list (`ClientboundLevelChunkPacketData`,
//!   `BlockEntityInfo.create`), for every block entity in the chunk;
//! - the per-block `ClientboundBlockEntityDataPacket` (`ClientboundBlockEntityDataPacket`,
//!   `create(blockEntity)` = `getUpdateTag`), sent by `ChunkHolder.broadcastBlockEntity`
//!   (`ChunkHolder`) only when `getUpdatePacket()` is non-null.
//!
//! `BlockEntity.getUpdateTag` is an empty compound (`BlockEntity`) unless the type
//! overrides it, so chests, hoppers, dispensers, shulker boxes, barrels, furnaces, brewing stands and
//! the rest send nothing. A type that overrides it sends a subset of its save: the keys its
//! `getUpdateTag` writes, in the order it writes them. Every override below cites its class.
//!
//! The stored compound keeps the full save (`id`/`x`/`y`/`z`, internal bookkeeping, container items);
//! this module only chooses what goes on the wire. The stored bytes are not touched.

use mc_nbt::{Compound, List, Tag};

/// Whether vanilla 26.3 overrides `getUpdatePacket` for this block-entity type, so a block change or
/// an explicit `sendBlockUpdated` ships its data (`ChunkHolder.broadcastBlockEntity`,
/// `ChunkHolder`). Every other type sends no per-block block-entity packet.
pub fn has_update_packet(block_entity_type: &str) -> bool {
    matches!(
        block_entity_type,
        "minecraft:banner"
            | "minecraft:beacon"
            | "minecraft:brushable_block"
            | "minecraft:campfire"
            | "minecraft:conduit"
            | "minecraft:copper_golem_statue"
            | "minecraft:creaking_heart"
            | "minecraft:decorated_pot"
            | "minecraft:end_gateway"
            | "minecraft:hanging_sign"
            | "minecraft:jigsaw"
            | "minecraft:mob_spawner"
            | "minecraft:shelf"
            | "minecraft:sign"
            | "minecraft:skull"
            | "minecraft:structure_block"
            | "minecraft:test_block"
            | "minecraft:test_instance_block"
            | "minecraft:trial_spawner"
            | "minecraft:vault"
    )
}

/// `ClientboundBlockEntityDataPacket` payload for one block entity, or `None` when the type sends no
/// per-block packet ([`has_update_packet`]). The payload is [`update_tag`], which may be empty: vanilla
/// still sends an empty compound for the types that have a packet (e.g. the copper golem statue).
pub fn update_packet_tag(block_entity_type: &str, trial_spawner_active: bool, stored: &Compound) -> Option<Compound> {
    has_update_packet(block_entity_type).then(|| update_tag(block_entity_type, trial_spawner_active, stored))
}

/// `BlockEntity.getUpdateTag` over a stored compound: the keys the type's override writes, in its
/// write order, from the stored value. Empty for every type that does not override it.
///
/// `trial_spawner_active` is the block state's `trial_spawner_state == active`; it is read only for
/// `minecraft:trial_spawner` (`TrialSpawnerBlockEntity.getUpdateTag`, passes the state).
pub fn update_tag(block_entity_type: &str, trial_spawner_active: bool, stored: &Compound) -> Compound {
    match block_entity_type {
        // `SignBlockEntity.saveAdditional` (`SignBlockEntity`) through `saveCustomOnly`
        // (`SignBlockEntity`).
        "minecraft:sign" | "minecraft:hanging_sign" => {
            keep(stored, &["allow_op_features", "front_text", "back_text", "is_waxed"])
        }
        // `BeaconBlockEntity.saveAdditional` (`BeaconBlockEntity`), `getUpdateTag` = `saveCustomOnly`
        // .
        "minecraft:beacon" => keep(stored, &["primary_effect", "secondary_effect", "Levels", "CustomName", "lock"]),
        // `ConduitBlockEntity.saveAdditional` (`ConduitBlockEntity`), `getUpdateTag`.
        "minecraft:conduit" => keep(stored, &["Target"]),
        // `CreakingHeartBlockEntity.saveAdditional`, `getUpdateTag`.
        "minecraft:creaking_heart" => keep(stored, &["creaking"]),
        // `DecoratedPotBlockEntity.saveAdditional`: `sherds`, then the loot table pair
        // (`RandomizableContainer.trySaveLootTable`, `RandomizableContainer-`) or `item`.
        // `getUpdateTag` = `saveCustomOnly`.
        "minecraft:decorated_pot" => {
            // `trySaveLootTable` returns true when a loot table is set, and then `item` is not written.
            let mut out = keep(stored, &["sherds", "LootTable", "LootTableSeed"]);
            if out.get("LootTable").is_none() {
                out = keep(stored, &["sherds", "item"]);
            }
            out
        }
        // `JigsawBlockEntity.saveAdditional`, `getUpdateTag`.
        "minecraft:jigsaw" => keep(
            stored,
            &[
                "name",
                "target",
                "pool",
                "final_state",
                "joint",
                "placement_priority",
                "selection_priority",
            ],
        ),
        // `SkullBlockEntity.saveAdditional`, `getUpdateTag`. Nullable fields are
        // written only when set (`storeNullable`), so `keep` drops the absent ones.
        "minecraft:skull" => keep(stored, &["profile", "note_block_sound", "custom_name"]),
        // `SpawnerBlockEntity.getUpdateTag` (`SpawnerBlockEntity`): `saveCustomOnly` minus
        // `SpawnPotentials`. The full save also carries the metadata and `components`, which
        // `saveCustomOnly` does not write.
        "minecraft:mob_spawner" => {
            let mut out = stored.clone();
            for k in ["id", "x", "y", "z", "keepPacked", "components", "SpawnPotentials"] {
                out.remove(k);
            }
            out
        }
        // `StructureBlockEntity.saveAdditional`, `getUpdateTag`.
        "minecraft:structure_block" => keep(
            stored,
            &[
                "name",
                "author",
                "metadata",
                "posX",
                "posY",
                "posZ",
                "sizeX",
                "sizeY",
                "sizeZ",
                "rotation",
                "mirror",
                "mode",
                "ignoreEntities",
                "strict",
                "powered",
                "showair",
                "showboundingbox",
                "integrity",
                "seed",
            ],
        ),
        // `TestBlockEntity.saveAdditional`, `getUpdateTag`.
        "minecraft:test_block" => keep(stored, &["mode", "message", "powered"]),
        // `TestInstanceBlockEntity.saveAdditional`, `getUpdateTag`.
        "minecraft:test_instance_block" => keep(stored, &["data", "errors"]),
        // `TheEndGatewayBlockEntity.saveAdditional`, `getUpdateTag`.
        "minecraft:end_gateway" => keep(stored, &["Age", "exit_portal", "ExactTeleport"]),
        // `TrialSpawnerStateData.getUpdateTag(state)` (`TrialSpawnerStateData`):
        // `next_mob_spawns_at` only while ACTIVE, then `spawn_data` when a next spawn is set.
        "minecraft:trial_spawner" => {
            if trial_spawner_active {
                keep(stored, &["next_mob_spawns_at", "spawn_data"])
            } else {
                keep(stored, &["spawn_data"])
            }
        }
        // `VaultBlockEntity.getUpdateTag` (`VaultBlockEntity`): `shared_data` only.
        "minecraft:vault" => keep(stored, &["shared_data"]),
        // `BannerBlockEntity.getUpdateTag` = `saveWithoutMetadata` (`BannerBlockEntity`):
        // `saveAdditional` (`patterns`, `CustomName`, `BannerBlockEntity`), then
        // `components`, which `DataComponentMap.CODEC` always writes (`BlockEntity`).
        "minecraft:banner" => {
            let mut out = keep(stored, &["patterns", "CustomName"]);
            let components = stored
                .get("components")
                .cloned()
                .unwrap_or_else(|| Tag::Compound(Compound::new()));
            out.insert("components", components);
            out
        }
        // `CampfireBlockEntity.getUpdateTag`: `ContainerHelper.saveAllItems(.., true)`
        // always writes `Items`, even empty; the cook arrays are not sent.
        "minecraft:campfire" => {
            let mut out = Compound::new();
            out.insert("Items", items_or_empty(stored));
            out
        }
        // `ShelfBlockEntity.getUpdateTag`: `Items` (always), then `align_items_to_bottom`.
        "minecraft:shelf" => {
            let mut out = Compound::new();
            out.insert("Items", items_or_empty(stored));
            let align = stored
                .get("align_items_to_bottom")
                .cloned()
                .unwrap_or(Tag::Byte(0));
            out.insert("align_items_to_bottom", align);
            out
        }
        // `BrushableBlockEntity.getUpdateTag`: `hit_direction` when set, then `item` when
        // non-empty. The loot table is not sent.
        "minecraft:brushable_block" => keep(stored, &["hit_direction", "item"]),
        // Every other type: `BlockEntity.getUpdateTag` is empty (`BlockEntity`).
        _ => Compound::new(),
    }
}

/// Copy the listed keys that are present, in the order given.
fn keep(stored: &Compound, keys: &[&str]) -> Compound {
    let mut out = Compound::new();
    for k in keys {
        if let Some(v) = stored.get(k) {
            out.insert(*k, v.clone());
        }
    }
    out
}

/// `ContainerHelper.saveAllItems(output, items, true)`: the `Items` list is always present.
fn items_or_empty(stored: &Compound) -> Tag {
    stored
        .get("Items")
        .cloned()
        .unwrap_or_else(|| Tag::List(List(Vec::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(id: &str) -> Tag {
        let mut c = Compound::new();
        c.put_str("id", id);
        c.insert("count", Tag::Int(1));
        Tag::Compound(c)
    }

    fn items() -> Tag {
        let mut slot = Compound::new();
        slot.insert("Slot", Tag::Byte(0));
        slot.insert("item", stack("minecraft:diamond"));
        Tag::List(List(vec![Tag::Compound(slot)]))
    }

    fn placed(id: &str) -> Compound {
        let mut c = Compound::new();
        c.put_str("id", id);
        c.insert("x", Tag::Int(4));
        c.insert("y", Tag::Int(64));
        c.insert("z", Tag::Int(-9));
        c
    }

    /// Containers and every other type without an override send no tag, whatever they store.
    #[test]
    fn containers_send_no_block_entity_tag() {
        for ty in [
            "minecraft:chest",
            "minecraft:trapped_chest",
            "minecraft:ender_chest",
            "minecraft:barrel",
            "minecraft:hopper",
            "minecraft:dispenser",
            "minecraft:dropper",
            "minecraft:shulker_box",
            "minecraft:furnace",
            "minecraft:blast_furnace",
            "minecraft:smoker",
            "minecraft:brewing_stand",
            "minecraft:crafter",
            "minecraft:chiseled_bookshelf",
            "minecraft:jukebox",
            "minecraft:lectern",
            "minecraft:command_block",
            "minecraft:copper_golem_statue",
        ] {
            let mut stored = placed(ty);
            stored.insert("Items", items());
            stored.insert("LootTable", Tag::String("minecraft:chests/simple_dungeon".into()));
            let got = update_tag(ty, false, &stored);
            assert!(got.is_empty(), "{ty} sent {got:?}");
        }
    }

    /// Chests and furnaces have no packet either, so the per-block path sends nothing for them.
    #[test]
    fn containers_have_no_update_packet() {
        for ty in ["minecraft:chest", "minecraft:furnace", "minecraft:brewing_stand", "minecraft:command_block"] {
            assert!(!has_update_packet(ty), "{ty}");
            assert!(update_packet_tag(ty, false, &placed(ty)).is_none(), "{ty}");
        }
    }

    /// The types with `getUpdatePacket` (`BlockEntity` overridden in 20 classes).
    #[test]
    fn update_packet_types_match_vanilla_overrides() {
        for ty in [
            "minecraft:banner",
            "minecraft:beacon",
            "minecraft:brushable_block",
            "minecraft:campfire",
            "minecraft:conduit",
            "minecraft:copper_golem_statue",
            "minecraft:creaking_heart",
            "minecraft:decorated_pot",
            "minecraft:end_gateway",
            "minecraft:hanging_sign",
            "minecraft:jigsaw",
            "minecraft:mob_spawner",
            "minecraft:shelf",
            "minecraft:sign",
            "minecraft:skull",
            "minecraft:structure_block",
            "minecraft:test_block",
            "minecraft:test_instance_block",
            "minecraft:trial_spawner",
            "minecraft:vault",
        ] {
            assert!(has_update_packet(ty), "{ty}");
        }
    }

    /// `SignBlockEntity.saveCustomOnly` writes the text, the wax flag and the op flag. Extra stored keys
    /// are not sent; the saved text is unchanged.
    #[test]
    fn sign_sends_only_its_text_and_flags() {
        let mut stored = placed("minecraft:sign");
        stored.insert("front_text", Tag::Compound(Compound::new()));
        stored.insert("back_text", Tag::Compound(Compound::new()));
        stored.insert("is_waxed", Tag::Byte(1));
        stored.insert("components", Tag::Compound(Compound::new()));
        stored.insert("keepPacked", Tag::Byte(0));
        let got = update_tag("minecraft:sign", false, &stored);
        let keys: Vec<&str> = got.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["front_text", "back_text", "is_waxed"]);
    }

    /// `SpawnerBlockEntity.getUpdateTag` removes `SpawnPotentials` and keeps the rest of the save.
    #[test]
    fn spawner_drops_spawn_potentials_only() {
        let mut stored = placed("minecraft:mob_spawner");
        stored.put_int("SpawnRange", 4);
        stored.insert("SpawnPotentials", Tag::List(List(vec![])));
        stored.insert("components", Tag::Compound(Compound::new()));
        let got = update_tag("minecraft:mob_spawner", false, &stored);
        assert!(got.get("SpawnPotentials").is_none());
        assert!(got.get("components").is_none());
        assert!(got.get("id").is_none() && got.get("x").is_none());
        assert_eq!(got.get("SpawnRange"), Some(&Tag::Int(4)));
    }

    /// `VaultBlockEntity.getUpdateTag`: only `shared_data` reaches the client.
    #[test]
    fn vault_sends_only_shared_data() {
        let mut stored = placed("minecraft:vault");
        stored.insert("config", Tag::Compound(Compound::new()));
        stored.insert("server_data", Tag::Compound(Compound::new()));
        stored.insert("shared_data", Tag::Compound(Compound::new()));
        let got = update_tag("minecraft:vault", false, &stored);
        let keys: Vec<&str> = got.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["shared_data"]);
    }

    /// `TrialSpawnerStateData.getUpdateTag`: `next_mob_spawns_at` only while ACTIVE.
    #[test]
    fn trial_spawner_sends_next_spawn_time_only_while_active() {
        let mut stored = placed("minecraft:trial_spawner");
        stored.insert("next_mob_spawns_at", Tag::Long(900));
        stored.insert("spawn_data", Tag::Compound(Compound::new()));
        stored.insert("normal_config", Tag::Compound(Compound::new()));
        let active = update_tag("minecraft:trial_spawner", true, &stored);
        let idle = update_tag("minecraft:trial_spawner", false, &stored);
        fn keys(c: &Compound) -> Vec<&str> {
            c.iter().map(|(k, _)| k).collect()
        }
        assert_eq!(keys(&active), ["next_mob_spawns_at", "spawn_data"]);
        assert_eq!(keys(&idle), ["spawn_data"]);
    }

    /// `ContainerHelper.saveAllItems(.., true)` (`ContainerHelper`): an empty campfire still
    /// sends `Items`, and its cook arrays stay on the server.
    #[test]
    fn campfire_always_sends_items_and_no_cook_arrays() {
        let mut stored = placed("minecraft:campfire");
        stored.insert("CookingTimes", Tag::IntArray(vec![0; 4]));
        stored.insert("CookingTotalTimes", Tag::IntArray(vec![0; 4]));
        let got = update_tag("minecraft:campfire", false, &stored);
        assert_eq!(got.get("Items"), Some(&Tag::List(List(Vec::new()))));
        assert_eq!(got.iter().count(), 1);
        let with = {
            let mut s = stored.clone();
            s.insert("Items", items());
            update_tag("minecraft:campfire", false, &s)
        };
        assert_eq!(with.get("Items"), Some(&items()));
    }

    /// `ShelfBlockEntity.getUpdateTag`: `Items` plus `align_items_to_bottom` (a byte, always).
    #[test]
    fn shelf_sends_items_and_alignment_always() {
        let got = update_tag("minecraft:shelf", false, &placed("minecraft:shelf"));
        assert_eq!(got.get("Items"), Some(&Tag::List(List(Vec::new()))));
        assert_eq!(got.get("align_items_to_bottom"), Some(&Tag::Byte(0)));
    }

    /// `BannerBlockEntity.getUpdateTag` = `saveWithoutMetadata`: `components` is always written.
    #[test]
    fn banner_always_sends_components() {
        let got = update_tag("minecraft:banner", false, &placed("minecraft:banner"));
        assert_eq!(got.get("components"), Some(&Tag::Compound(Compound::new())));
    }

    /// `DecoratedPotBlockEntity.saveAdditional`: an unopened loot table replaces `item`.
    #[test]
    fn decorated_pot_sends_loot_table_and_drops_item() {
        let mut stored = placed("minecraft:decorated_pot");
        stored.insert("LootTable", Tag::String("minecraft:archaeology/desert_pyramid".into()));
        stored.insert("LootTableSeed", Tag::Long(7));
        stored.insert("item", stack("minecraft:stick"));
        let got = update_tag("minecraft:decorated_pot", false, &stored);
        let keys: Vec<&str> = got.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["LootTable", "LootTableSeed"]);

        let mut unopened = placed("minecraft:decorated_pot");
        unopened.insert("sherds", Tag::Compound(Compound::new()));
        unopened.insert("item", stack("minecraft:stick"));
        let got = update_tag("minecraft:decorated_pot", false, &unopened);
        let keys: Vec<&str> = got.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["sherds", "item"]);
    }

    /// `BrushableBlockEntity.getUpdateTag`: the loot table is not sent.
    #[test]
    fn brushable_block_omits_its_loot_table() {
        let mut stored = placed("minecraft:brushable_block");
        stored.insert("LootTable", Tag::String("minecraft:archaeology/desert_well".into()));
        stored.insert("hit_direction", Tag::Int(2));
        let got = update_tag("minecraft:brushable_block", false, &stored);
        let keys: Vec<&str> = got.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["hit_direction"]);
    }

    /// `update_packet_tag` returns `None` for a type without a packet and the update tag otherwise.
    #[test]
    fn update_packet_tag_follows_has_update_packet() {
        let mut stored = placed("minecraft:skull");
        stored.insert("profile", Tag::Compound(Compound::new()));
        stored.insert("custom_name", Tag::String("x".into()));
        let got = update_packet_tag("minecraft:skull", false, &stored).expect("skull has a packet");
        let keys: Vec<&str> = got.iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["profile", "custom_name"]);
        assert!(update_packet_tag("minecraft:hopper", false, &stored).is_none());
    }
}
