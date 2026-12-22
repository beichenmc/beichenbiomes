//! `VaultBlockEntity` data (`world/level/block/entity/vault/*`): the config, the
//! server-only rewarded-player and ejection data, the client-shared display item
//! and connected players, and the `vault_state` names the block-state property
//! carries (`VaultState`).
//!
//! The tick driver and the key-insert path live in `server::gameplay::vault`
//! (they need players, loot tables and level events). This module owns the data
//! and its NBT codec, plus the `World` registry the same way `trial_spawner.rs`
//! keeps trial spawners: `World.vaults` is registered on chunk load, written back
//! on chunk unload and autosave, and kept in step with the block by `sync_be_lists`.

use indexmap::IndexSet;
use mc_data::math::{BlockPos, ChunkPos};
use mc_nbt::{Compound, List, Tag};
use mc_protocol::item::ItemStack;
use uuid::Uuid;

use crate::items_nbt::{empty_stack, stack_from_nbt, stack_to_nbt};
use crate::World;

/// `VaultServerData.MAX_REWARD_PLAYERS` (`VaultServerData`).
pub const MAX_REWARD_PLAYERS: usize = 128;
/// `BuiltInLootTables.TRIAL_CHAMBERS_REWARD` (the `VaultConfig` default table).
pub const TRIAL_CHAMBERS_REWARD: &str = "minecraft:chests/trial_chambers/reward";
/// `Items.TRIAL_KEY`, the default `VaultConfig.keyItem` (`VaultConfig`).
pub const TRIAL_KEY: &str = "minecraft:trial_key";
/// `VaultConfig.DEFAULT.activationRange()` (`VaultConfig`).
pub const DEFAULT_ACTIVATION_RANGE: f64 = 4.0;
/// `VaultConfig.DEFAULT.deactivationRange()`; also the `connected_particles_range` default.
pub const DEFAULT_DEACTIVATION_RANGE: f64 = 4.5;

/// `VaultState` (`VaultState`). The block-state `vault_state` property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultState {
    Inactive,
    Active,
    Unlocking,
    Ejecting,
}

impl VaultState {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "inactive" => Self::Inactive,
            "active" => Self::Active,
            "unlocking" => Self::Unlocking,
            "ejecting" => Self::Ejecting,
            _ => return None,
        })
    }

    /// `VaultState.getSerializedName` (`VaultState`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Inactive => "inactive",
            Self::Active => "active",
            Self::Unlocking => "unlocking",
            Self::Ejecting => "ejecting",
        }
    }

    /// `VaultState.lightLevel()` (`VaultState`, `LightLevel` `HALF_LIT(6)` / `LIT(12)`).
    /// The block's emission is data-driven (`mc-data` light table); this is the vanilla value
    /// for each state, used by tests and the state docs.
    pub fn light_level(self) -> u8 {
        match self {
            Self::Inactive => 6,
            Self::Active | Self::Unlocking | Self::Ejecting => 12,
        }
    }
}

/// `VaultConfig` (`VaultConfig`).
#[derive(Clone, Debug, PartialEq)]
pub struct VaultConfig {
    /// `lootTable` — the ejection table (`ResourceKey<LootTable>`).
    pub loot_table: String,
    pub activation_range: f64,
    pub deactivation_range: f64,
    /// `keyItem`; an empty key means the vault never ejects (`canEjectReward`).
    pub key_item: ItemStack,
    /// `overrideLootTableToDisplay` — the table the display cycle reads, when set.
    pub override_loot_table_to_display: Option<String>,
}

impl Default for VaultConfig {
    /// `VaultConfig.DEFAULT` (`VaultConfig`).
    fn default() -> Self {
        Self {
            loot_table: TRIAL_CHAMBERS_REWARD.to_string(),
            activation_range: DEFAULT_ACTIVATION_RANGE,
            deactivation_range: DEFAULT_DEACTIVATION_RANGE,
            key_item: key_stack(TRIAL_KEY, 1),
            override_loot_table_to_display: None,
        }
    }
}

/// `new ItemStack(item, count)` for a registry name.
fn key_stack(name: &str, count: i32) -> ItemStack {
    let mut c = Compound::new();
    c.insert("id", Tag::String(name.to_string()));
    c.insert("count", Tag::Int(count));
    stack_from_nbt(&c).unwrap_or_else(empty_stack)
}

/// A resource key written without a namespace means `minecraft:` (`ResourceLocation`).
fn resource_id(name: &str) -> String {
    if name.contains(':') {
        name.to_string()
    } else {
        format!("minecraft:{name}")
    }
}

impl VaultConfig {
    /// `VaultConfig.CODEC` (`VaultConfig`). The lenient fields fall back to
    /// their values; a `validate` failure (activation above deactivation) fails the
    /// whole codec, and `VaultBlockEntity.loadAdditional` then uses `DEFAULT`
    /// (`VaultBlockEntity`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let d = Self::default();
        let config = Self {
            loot_table: tag.get_str("loot_table").map(resource_id).unwrap_or_else(|| d.loot_table.clone()),
            activation_range: get_f64(tag, "activation_range").unwrap_or(DEFAULT_ACTIVATION_RANGE),
            deactivation_range: get_f64(tag, "deactivation_range").unwrap_or(DEFAULT_DEACTIVATION_RANGE),
            // `ItemStack.lenientOptionalFieldOf("key_item")` defaults to `ItemStack.EMPTY`.
            key_item: tag
                .get_compound("key_item")
                .and_then(stack_from_nbt)
                .unwrap_or_else(empty_stack),
            override_loot_table_to_display: tag.get_str("override_loot_table_to_display").map(resource_id),
        };
        if config.activation_range > config.deactivation_range {
            return d;
        }
        config
    }

    pub fn to_nbt(&self) -> Compound {
        let mut c = Compound::new();
        if self.loot_table != TRIAL_CHAMBERS_REWARD {
            c.insert("loot_table", Tag::String(self.loot_table.clone()));
        }
        if self.activation_range != DEFAULT_ACTIVATION_RANGE {
            c.insert("activation_range", Tag::Double(self.activation_range));
        }
        if self.deactivation_range != DEFAULT_DEACTIVATION_RANGE {
            c.insert("deactivation_range", Tag::Double(self.deactivation_range));
        }
        if !self.key_item.is_empty() {
            c.insert("key_item", Tag::Compound(stack_to_nbt(&self.key_item)));
        }
        if let Some(t) = &self.override_loot_table_to_display {
            c.insert("override_loot_table_to_display", Tag::String(t.clone()));
        }
        c
    }
}

/// `VaultServerData` (`VaultServerData`): state the server keeps and
/// never sends to the client.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VaultServerData {
    /// `rewardedPlayers`, insertion ordered (`ObjectLinkedOpenHashSet`), capped at
    /// [`MAX_REWARD_PLAYERS`] by evicting the oldest.
    rewarded_players: IndexSet<Uuid>,
    /// `stateUpdatingResumesAt`: the state machine waits for this game time.
    pub state_updating_resumes_at: i64,
    /// `itemsToEject`; the next item is the last one (`getNextItemToEject`).
    items_to_eject: Vec<ItemStack>,
    /// `lastInsertFailTimestamp`, the 15-tick throttle of the insert-fail sounds.
    pub last_insert_fail_timestamp: i64,
    /// `totalEjectionsNeeded`, the denominator of the ejection sound pitch.
    total_ejections_needed: i32,
    /// `isDirty`: set by every mutator, read and cleared by the tick driver.
    pub is_dirty: bool,
}

impl VaultServerData {
    /// `VaultServerData.CODEC` read as `VaultBlockEntity.loadAdditional` does it: the
    /// `set(from)` copy (`VaultServerData`) keeps the resume time, the
    /// items and the rewarded players, and does not copy `totalEjectionsNeeded`.
    pub fn from_nbt(tag: &Compound) -> Self {
        let mut rewarded_players = IndexSet::new();
        if let Some(Tag::List(list)) = tag.get("rewarded_players") {
            for t in list.iter() {
                if let Some(u) = int_array_uuid(t) {
                    rewarded_players.insert(u);
                }
            }
        }
        let items_to_eject = match tag.get("items_to_eject") {
            Some(Tag::List(list)) => list
                .iter()
                .filter_map(|t| t.as_compound().and_then(stack_from_nbt))
                .collect(),
            _ => Vec::new(),
        };
        Self {
            rewarded_players,
            state_updating_resumes_at: tag.get_long("state_updating_resumes_at").unwrap_or(0),
            items_to_eject,
            last_insert_fail_timestamp: 0,
            total_ejections_needed: 0,
            is_dirty: false,
        }
    }

    pub fn to_nbt(&self) -> Compound {
        let mut c = Compound::new();
        if !self.rewarded_players.is_empty() {
            let mut rewarded = List::new();
            for u in &self.rewarded_players {
                rewarded.push(uuid_int_array(u));
            }
            c.insert("rewarded_players", Tag::List(rewarded));
        }
        if self.state_updating_resumes_at != 0 {
            c.insert(
                "state_updating_resumes_at",
                Tag::Long(self.state_updating_resumes_at),
            );
        }
        if !self.items_to_eject.is_empty() {
            let mut items = List::new();
            for s in &self.items_to_eject {
                items.push(Tag::Compound(stack_to_nbt(s)));
            }
            c.insert("items_to_eject", Tag::List(items));
        }
        if self.total_ejections_needed != 0 {
            c.insert(
                "total_ejections_needed",
                Tag::Int(self.total_ejections_needed),
            );
        }
        c
    }

    pub fn has_rewarded_player(&self, uuid: &Uuid) -> bool {
        self.rewarded_players.contains(uuid)
    }

    pub fn rewarded_players(&self) -> &IndexSet<Uuid> {
        &self.rewarded_players
    }

    /// `addToRewardedPlayers` (`VaultServerData`).
    pub fn add_rewarded_player(&mut self, uuid: Uuid) {
        self.rewarded_players.insert(uuid);
        if self.rewarded_players.len() > MAX_REWARD_PLAYERS {
            self.rewarded_players.shift_remove_index(0);
        }
        self.is_dirty = true;
    }

    /// `pauseStateUpdatingUntil` (`VaultServerData`).
    pub fn pause_state_updating_until(&mut self, game_time: i64) {
        self.state_updating_resumes_at = game_time;
        self.is_dirty = true;
    }

    pub fn items_to_eject(&self) -> &[ItemStack] {
        &self.items_to_eject
    }

    /// `setItemsToEject` (`VaultServerData`): the total is the new count.
    pub fn set_items_to_eject(&mut self, items: Vec<ItemStack>) {
        self.total_ejections_needed = items.len() as i32;
        self.items_to_eject = items;
        self.is_dirty = true;
    }

    /// `getNextItemToEject` (`VaultServerData`).
    pub fn next_item_to_eject(&self) -> ItemStack {
        self.items_to_eject.last().cloned().unwrap_or_else(empty_stack)
    }

    /// `popNextItemToEject` (`VaultServerData`).
    pub fn pop_next_item_to_eject(&mut self) -> ItemStack {
        if self.items_to_eject.is_empty() {
            return empty_stack();
        }
        self.is_dirty = true;
        self.items_to_eject.pop().unwrap_or_else(empty_stack)
    }

    /// `markEjectionFinished` (`VaultServerData`).
    pub fn mark_ejection_finished(&mut self) {
        self.total_ejections_needed = 0;
        self.is_dirty = true;
    }

    /// `ejectionProgress` (`VaultServerData`):
    /// `total == 1 ? 1 : 1 - inverseLerp(size, 1, total)`.
    pub fn ejection_progress(&self) -> f32 {
        if self.total_ejections_needed == 1 {
            return 1.0;
        }
        let size = self.items_to_eject.len() as f32;
        let total = self.total_ejections_needed as f32;
        1.0 - (size - 1.0) / (total - 1.0)
    }
}

/// `VaultSharedData` (`VaultSharedData`): the display item and the
/// connected players, synced to the client through the block entity update tag.
#[derive(Clone, Debug, PartialEq)]
pub struct VaultSharedData {
    pub display_item: ItemStack,
    /// `connectedPlayers`, the players in range that have not been rewarded yet.
    connected_players: IndexSet<Uuid>,
    connected_particles_range: f64,
    /// `isDirty`: set by every change the client must see.
    pub is_dirty: bool,
}

impl Default for VaultSharedData {
    fn default() -> Self {
        Self {
            display_item: empty_stack(),
            connected_players: IndexSet::new(),
            connected_particles_range: DEFAULT_DEACTIVATION_RANGE,
            is_dirty: false,
        }
    }
}

impl VaultSharedData {
    /// `VaultSharedData.CODEC` read (`display_item`, `connected_players`,
    /// `connected_particles_range`; `VaultSharedData`).
    pub fn from_nbt(tag: &Compound) -> Self {
        let display_item = tag
            .get_compound("display_item")
            .and_then(stack_from_nbt)
            .unwrap_or_else(empty_stack);
        let mut connected_players = IndexSet::new();
        if let Some(Tag::List(list)) = tag.get("connected_players") {
            for t in list.iter() {
                if let Some(u) = int_array_uuid(t) {
                    connected_players.insert(u);
                }
            }
        }
        Self {
            display_item,
            connected_players,
            connected_particles_range: get_f64(tag, "connected_particles_range")
                .unwrap_or(DEFAULT_DEACTIVATION_RANGE),
            is_dirty: false,
        }
    }

    pub fn to_nbt(&self) -> Compound {
        let mut c = Compound::new();
        if !self.display_item.is_empty() {
            c.insert(
                "display_item",
                Tag::Compound(stack_to_nbt(&self.display_item)),
            );
        }
        if !self.connected_players.is_empty() {
            let mut players = List::new();
            for u in &self.connected_players {
                players.push(uuid_int_array(u));
            }
            c.insert("connected_players", Tag::List(players));
        }
        if self.connected_particles_range != DEFAULT_DEACTIVATION_RANGE {
            c.insert(
                "connected_particles_range",
                Tag::Double(self.connected_particles_range),
            );
        }
        c
    }

    pub fn has_display_item(&self) -> bool {
        !self.display_item.is_empty()
    }

    /// `setDisplayItem` (`VaultSharedData`): a copy, dirty only on change.
    pub fn set_display_item(&mut self, stack: ItemStack) {
        if !same_stack(&self.display_item, &stack) {
            self.display_item = stack;
            self.is_dirty = true;
        }
    }

    pub fn has_connected_players(&self) -> bool {
        !self.connected_players.is_empty()
    }

    pub fn connected_players(&self) -> &IndexSet<Uuid> {
        &self.connected_players
    }

    pub fn connected_particles_range(&self) -> f64 {
        self.connected_particles_range
    }

    /// The set half of `updateConnectedPlayersWithinRange` (`VaultSharedData`):
    /// `detected` are the players the detector found in range; rewarded players are
    /// dropped, and the set replaces the old one (dirty) only when it differs.
    pub fn update_connected_players(&mut self, detected: &[Uuid], server: &VaultServerData) {
        let current: IndexSet<Uuid> = detected
            .iter()
            .copied()
            .filter(|u| !server.has_rewarded_player(u))
            .collect();
        if self.connected_players != current {
            self.connected_players = current;
            self.is_dirty = true;
        }
    }
}

/// `ItemStack.matches` (`ItemStack`): equal counts and the same item and components.
pub fn same_stack(a: &ItemStack, b: &ItemStack) -> bool {
    a.count == b.count && same_item_same_components(a, b)
}

/// `ItemStack.isSameItemSameComponents` (ignores the count).
pub fn same_item_same_components(a: &ItemStack, b: &ItemStack) -> bool {
    a.item == b.item && a.patch == b.patch
}

/// `VaultBlockEntity` (`VaultBlockEntity`): the three data blocks the
/// tick driver reads and writes, with the `config`/`server_data`/`shared_data` NBT
/// keys of `saveAdditional`/`loadAdditional`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VaultBlockEntity {
    pub config: VaultConfig,
    pub server: VaultServerData,
    pub shared: VaultSharedData,
}

impl VaultBlockEntity {
    /// `loadAdditional` (`VaultBlockEntity`).
    pub fn load_from_nbt(&mut self, be: &Compound) {
        self.config = be
            .get_compound("config")
            .map(VaultConfig::from_nbt)
            .unwrap_or_default();
        if let Some(c) = be.get_compound("server_data") {
            self.server = VaultServerData::from_nbt(c);
        }
        if let Some(c) = be.get_compound("shared_data") {
            self.shared = VaultSharedData::from_nbt(c);
        }
    }

    /// `saveAdditional` (`VaultBlockEntity`).
    pub fn store_to_nbt(&self, be: &mut Compound) {
        be.insert("config", Tag::Compound(self.config.to_nbt()));
        be.insert("shared_data", Tag::Compound(self.shared.to_nbt()));
        be.insert("server_data", Tag::Compound(self.server.to_nbt()));
    }

    /// `getUpdateTag` (`VaultBlockEntity`): only `shared_data` reaches the client.
    pub fn update_tag(&self) -> Compound {
        let mut c = Compound::new();
        c.insert("shared_data", Tag::Compound(self.shared.to_nbt()));
        c
    }
}

fn get_f64(tag: &Compound, key: &str) -> Option<f64> {
    tag.get(key).and_then(Tag::as_f64)
}

/// `UUIDUtil.CODEC`: `[I;most-high, most-low>` as four ints, high word first.
pub fn uuid_int_array(u: &Uuid) -> Tag {
    let (hi, lo) = u.as_u64_pair();
    Tag::IntArray(vec![
        (hi >> 32) as i32,
        hi as i32,
        (lo >> 32) as i32,
        lo as i32,
    ])
}

fn int_array_uuid(t: &Tag) -> Option<Uuid> {
    let Tag::IntArray(v) = t else { return None };
    if v.len() != 4 {
        return None;
    }
    let hi = ((v[0] as u32 as u64) << 32) | (v[1] as u32 as u64);
    let lo = ((v[2] as u32 as u64) << 32) | (v[3] as u32 as u64);
    Some(Uuid::from_u64_pair(hi, lo))
}

impl World {
    /// `Level.getBlockEntity` for a vault (`World.vaults` lookup).
    pub fn vault(&self, pos: BlockPos) -> Option<&VaultBlockEntity> {
        self.vaults.iter().find(|(p, _)| *p == pos).map(|(_, v)| v)
    }

    pub fn vault_mut(&mut self, pos: BlockPos) -> Option<&mut VaultBlockEntity> {
        self.vaults.iter_mut().find(|(p, _)| *p == pos).map(|(_, v)| v)
    }

    /// Scan a freshly loaded chunk for vault BEs (`register_trial_spawners_in_chunk` sibling).
    pub fn register_vaults_in_chunk(&mut self, chunk: ChunkPos) {
        let tags: Vec<(BlockPos, Compound)> = self
            .chunks
            .get(&chunk)
            .map(|lc| {
                lc.chunk
                    .block_entities
                    .iter()
                    .filter(|(_, t)| t.get_str("id").is_some_and(is_vault_id))
                    .map(|(p, t)| (*p, t.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (p, tag) in tags {
            if self.vaults.iter().any(|(q, _)| *q == p) {
                continue;
            }
            let mut v = VaultBlockEntity::default();
            v.load_from_nbt(&tag);
            self.vaults.push((p, v));
        }
    }

    /// Persist + drop vaults whose chunk is about to unload.
    pub fn unload_vaults_in_chunk(&mut self, chunk: ChunkPos) {
        let going: Vec<(BlockPos, VaultBlockEntity)> = self
            .vaults
            .iter()
            .filter(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) == chunk)
            .map(|(p, v)| (*p, v.clone()))
            .collect();
        for (p, v) in &going {
            self.persist_vault(*p, v);
        }
        self.vaults
            .retain(|(p, _)| ChunkPos::new(p.x >> 4, p.z >> 4) != chunk);
    }

    /// Write the vault data into its stored compound, creating `id` and the position
    /// when absent. Shared by the chunk-unload sweep and the autosave/shutdown persist.
    pub fn persist_vault(&mut self, pos: BlockPos, v: &VaultBlockEntity) {
        let mut nbt = self.block_entity(pos).cloned().unwrap_or_else(|| {
            let mut c = Compound::new();
            c.put_str("id", "minecraft:vault");
            c.put_int("x", pos.x);
            c.put_int("y", pos.y);
            c.put_int("z", pos.z);
            c
        });
        v.store_to_nbt(&mut nbt);
        self.set_block_entity(pos, nbt);
    }

    /// `sync_be_lists` arm for `minecraft:vault`.
    pub fn ensure_vault(&mut self, pos: BlockPos) {
        if self.vaults.iter().any(|(p, _)| *p == pos) {
            return;
        }
        let mut v = VaultBlockEntity::default();
        if let Some(nbt) = self.block_entity(pos) {
            v.load_from_nbt(nbt);
        }
        self.vaults.push((pos, v));
    }

    /// Discard the old BE (`LevelChunk`).
    pub fn remove_vault(&mut self, pos: BlockPos) {
        self.vaults.retain(|(p, _)| *p != pos);
    }
}

fn is_vault_id(id: &str) -> bool {
    matches!(id, "minecraft:vault" | "vault")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_protocol::item::ItemStack;

    fn uuid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn stack(name: &str, count: i32) -> ItemStack {
        let mut s = key_stack(name, 1);
        s.count = count;
        s
    }

    #[test]
    fn state_names_and_light_levels_match_vanilla() {
        for (name, state, light) in [
            ("inactive", VaultState::Inactive, 6),
            ("active", VaultState::Active, 12),
            ("unlocking", VaultState::Unlocking, 12),
            ("ejecting", VaultState::Ejecting, 12),
        ] {
            assert_eq!(VaultState::from_name(name), Some(state));
            assert_eq!(state.name(), name);
            assert_eq!(state.light_level(), light);
        }
        assert_eq!(VaultState::from_name("open"), None);
    }

    #[test]
    fn config_default_matches_vanilla_and_validation_falls_back() {
        let d = VaultConfig::default();
        assert_eq!(d.loot_table, "minecraft:chests/trial_chambers/reward");
        assert_eq!(d.activation_range, 4.0);
        assert_eq!(d.deactivation_range, 4.5);
        assert_eq!(d.key_item.item.name(), "minecraft:trial_key");
        assert_eq!(d.key_item.count, 1);

        // activation above deactivation fails `VaultConfig.validate`; the BE uses DEFAULT.
        let mut bad = d.to_nbt();
        bad.insert("activation_range", Tag::Double(5.0));
        assert_eq!(VaultConfig::from_nbt(&bad), d);
    }

    #[test]
    fn config_round_trips_and_missing_key_is_empty() {
        let mut c = VaultConfig::default();
        c.loot_table = "minecraft:chests/trial_chambers/reward_ominous".into();
        c.key_item = stack("minecraft:ominous_trial_key", 1);
        c.override_loot_table_to_display = Some("minecraft:chests/trial_chambers/reward_common".into());
        assert_eq!(VaultConfig::from_nbt(&c.to_nbt()), c);

        // `key_item` is lenient: absent means EMPTY (the vault never ejects).
        let mut no_key = c.to_nbt();
        no_key.remove("key_item");
        assert!(VaultConfig::from_nbt(&no_key).key_item.is_empty());
    }

    #[test]
    fn rewarded_players_evict_the_oldest_past_the_cap() {
        let mut s = VaultServerData::default();
        for n in 0..(MAX_REWARD_PLAYERS as u128 + 2) {
            s.add_rewarded_player(uuid(n));
        }
        assert_eq!(s.rewarded_players().len(), MAX_REWARD_PLAYERS);
        assert!(!s.has_rewarded_player(&uuid(0)));
        assert!(!s.has_rewarded_player(&uuid(1)));
        assert!(s.has_rewarded_player(&uuid(2)));
        assert!(s.is_dirty);
    }

    #[test]
    fn rewarded_players_persist_in_order_as_int_arrays() {
        let mut s = VaultServerData::default();
        s.add_rewarded_player(uuid(7));
        s.add_rewarded_player(uuid(3));
        s.pause_state_updating_until(1234);
        let back = VaultServerData::from_nbt(&s.to_nbt());
        assert_eq!(back.rewarded_players().iter().copied().collect::<Vec<_>>(), vec![uuid(7), uuid(3)]);
        assert_eq!(back.state_updating_resumes_at, 1234);
        // `VaultServerData.set` does not copy the ejection total (`VaultServerData`).
        assert_eq!(back.total_ejections_needed, 0);
    }

    #[test]
    fn ejection_progress_follows_the_total() {
        let mut s = VaultServerData::default();
        s.set_items_to_eject(vec![stack("minecraft:emerald", 1); 3]);
        assert_eq!(s.ejection_progress(), 0.0);
        s.pop_next_item_to_eject();
        assert_eq!(s.ejection_progress(), 0.5);
        s.pop_next_item_to_eject();
        assert_eq!(s.ejection_progress(), 1.0);
        let mut one = VaultServerData::default();
        one.set_items_to_eject(vec![stack("minecraft:emerald", 1)]);
        assert_eq!(one.ejection_progress(), 1.0);
        s.mark_ejection_finished();
        assert!(s.items_to_eject().len() == 1 && s.ejection_progress() == 1.0);
    }

    #[test]
    fn display_item_is_dirty_only_on_change() {
        let mut v = VaultSharedData::default();
        assert!(!v.has_display_item());
        v.set_display_item(stack("minecraft:emerald", 1));
        assert!(v.is_dirty && v.has_display_item());
        v.is_dirty = false;
        v.set_display_item(stack("minecraft:emerald", 1));
        assert!(!v.is_dirty);
        v.set_display_item(stack("minecraft:emerald", 2));
        assert!(v.is_dirty);
    }

    #[test]
    fn connected_players_drop_rewarded_and_dirty_only_on_change() {
        let mut shared = VaultSharedData::default();
        let mut server = VaultServerData::default();
        server.add_rewarded_player(uuid(9));
        shared.update_connected_players(&[uuid(1), uuid(9), uuid(2)], &server);
        assert_eq!(shared.connected_players().len(), 2);
        assert!(shared.connected_players().contains(&uuid(1)));
        assert!(!shared.connected_players().contains(&uuid(9)));
        shared.is_dirty = false;
        // same set in another order: no change, not dirty
        shared.update_connected_players(&[uuid(2), uuid(1)], &server);
        assert!(!shared.is_dirty);
        shared.update_connected_players(&[], &server);
        assert!(shared.is_dirty && !shared.has_connected_players());
    }

    #[test]
    fn block_entity_round_trips_and_update_tag_carries_only_shared() {
        let mut be = VaultBlockEntity::default();
        be.config.key_item = stack("minecraft:ominous_trial_key", 1);
        be.server.add_rewarded_player(uuid(42));
        be.shared.set_display_item(stack("minecraft:diamond", 1));
        let mut nbt = Compound::new();
        be.store_to_nbt(&mut nbt);
        let mut back = VaultBlockEntity::default();
        back.load_from_nbt(&nbt);
        assert_eq!(back.config, be.config);
        assert!(back.server.has_rewarded_player(&uuid(42)));
        assert_eq!(back.shared.display_item, be.shared.display_item);
        let upd = be.update_tag();
        assert!(upd.get("shared_data").is_some());
        assert!(upd.get("server_data").is_none() && upd.get("config").is_none());
    }
}
