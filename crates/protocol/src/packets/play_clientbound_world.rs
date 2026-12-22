//! Clientbound play packets: joining, world, entities.
//!
//! Ports `net.minecraft.network.protocol.game.Clientbound*Packet` (vanilla
//! 26.1.2, `vanilla-reference`). Every packet
//! is a struct with public fields implementing [`Encode`]; the packet id
//! (VarInt head) is NOT written by `encode` — see `packets::encode_packet`
//! (owned by p1-packets-1) — and each packet exposes `const ID: PacketId`
//! matching `mc_data::packets::play::clientbound::*` (protocol 776).
//!
//! Encoding conventions (shared `protocol` helpers, all pre-existing):
//! - `VarInt`/`VarLong`, big-endian ints/floats, `bool` as one byte.
//! - Strings: [`write_utf8`] with vanilla's char-count budgets.
//! - `Option<T>` (nullable): bool flag + value (vanilla `writeNullable`).
//! - Registry entries (`Block`, `EntityType`, menu types…): `VarInt`
//!   protocol id via `mc_data::registry` (vanilla `ByteBufCodecs.registry`).
//! - Registry holders: vanilla `ByteBufCodecs.holderRegistry` (dimension
//!   type, damage type, world clock, attribute, mob effect, enchantment…)
//!   writes the plain `VarInt` entry id. Only `ByteBufCodecs.holder`
//!   (registry-or-inline: sound events, chat types, trim patterns…) writes
//!   `entry_id + 1` with 0 = inline value ([`RegistryHolder`]).
//! - Text components: [`Text`] wire NBT form.
//! - Item stacks: [`Slot`] (optional stack; `VarInt 0` = empty), or
//!   [`ItemStack`] where the slot is mandatory.
//! - Entity metadata tails: [`encode_packed`] (`u8 index | VarInt
//!   serializer | value`, `0xFF` terminator).
//! - Particles: [`ParticleOptions`].
//!
//! [`write_utf8`]: crate::types::write_utf8
//! [`RegistryHolder`]: crate::item::RegistryHolder

use bytes::Bytes;
use mc_data::block::{Block, BlockState};
use mc_data::math::{BlockPos, ChunkPos, Vec3};
use uuid::Uuid;

use crate::item::{EquipmentSlot, GameProfile, MAX_PROFILE_PROPERTIES, ProfileProperty, Slot, SoundEvent};
use crate::metadata::{decode_packed, encode_packed, EntityDataItem, ParticleOptions};
use crate::text::Text;
use crate::types::{
    read_fixed_bitset, read_utf8, read_var_int_array, section_pos_as_long, section_pos_from_long, write_byte_array,
    write_fixed_bitset, write_int_id_list, write_utf8, Angle, BitSet, Identifier, LpVec3,
};
use crate::{Decode, DecodeError, Encode, PacketId};
use crate::types::{VarInt, VarLong};

// ---------------------------------------------------------------------------
// Small shared field codecs (vanilla `FriendlyByteBuf` / `ByteBufCodecs`)
// ---------------------------------------------------------------------------

/// `writeEnum` / `readEnum`: VarInt ordinal.
fn write_enum(out: &mut Vec<u8>, ordinal: i32) {
    VarInt(ordinal).encode(out);
}

/// `writeContainerId`: VarInt (`FriendlyByteBuf.writeContainerId`).
fn write_container_id(out: &mut Vec<u8>, id: i32) {
    VarInt(id).encode(out);
}

/// `ResourceKey` on the wire: just its location Identifier
/// (`FriendlyByteBuf.writeResourceKey`).
fn write_resource_key(out: &mut Vec<u8>, key: &Identifier) {
    key.encode(out);
}

/// `GlobalPos`: dimension resource key + `BlockPos`
/// (`GlobalPos.STREAM_CODEC`, `FriendlyByteBuf.readGlobalPos`).
#[derive(Debug, Clone, PartialEq)]
pub struct GlobalPos {
    pub dimension: Identifier,
    pub pos: BlockPos,
}

impl Encode for GlobalPos {
    fn encode(&self, out: &mut Vec<u8>) {
        write_resource_key(out, &self.dimension);
        self.pos.encode(out);
    }
}

/// `LevelData.RespawnData`: `GlobalPos` + yaw + pitch floats
/// (`LevelData`).
#[derive(Debug, Clone, PartialEq)]
pub struct RespawnData {
    pub global_pos: GlobalPos,
    pub yaw: f32,
    pub pitch: f32,
}

impl Encode for RespawnData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.global_pos.encode(out);
        self.yaw.encode(out);
        self.pitch.encode(out);
    }
}

/// Nullable text (`writeNullable(TRUSTED_STREAM_CODEC)`).
fn write_opt_text(out: &mut Vec<u8>, text: &Option<Text>) {
    match text {
        Some(t) => {
            true.encode(out);
            t.encode(out);
        }
        None => false.encode(out),
    }
}

/// Difficulty ids (`Difficulty`): 0 peaceful, 1 easy, 2 normal, 3 hard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Difficulty(pub u8);

impl Encode for Difficulty {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.0 as i32).encode(out);
    }
}

/// GameType ids (`GameType`): 0 survival, 1 creative, 2 adventure, 3 spectator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameType(pub i32);

impl Encode for GameType {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.0).encode(out);
    }
}

/// `PositionMoveRotation`: full Vec3 pos + full Vec3 delta + yRot + xRot floats
/// (`PositionMoveRotation.STREAM_CODEC` = 2x `Vec3.STREAM_CODEC` + 2 floats).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionMoveRotation {
    pub pos: Vec3,
    pub delta: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
}

impl Encode for PositionMoveRotation {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        self.delta.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
    }
}

/// `Relative` bitset as a FIXED-WIDTH big-endian `int`, NOT a VarInt
/// (`Relative.SET_STREAM_CODEC`, `Relative` = `ByteBufCodecs.INT.map`,
/// and `ByteBufCodecs.INT` is `readInt`/`writeInt`, `ByteBufCodecs`;
/// bits 0-8 = X,Y,Z, Y_ROT,X_ROT, DELTA_X,DELTA_Y,DELTA_Z,ROTATE_DELTA).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Relatives(pub i32);

impl Relatives {
    pub const X: i32 = 1 << 0;
    pub const Y: i32 = 1 << 1;
    pub const Z: i32 = 1 << 2;
    pub const Y_ROT: i32 = 1 << 3;
    pub const X_ROT: i32 = 1 << 4;
    pub const DELTA_X: i32 = 1 << 5;
    pub const DELTA_Y: i32 = 1 << 6;
    pub const DELTA_Z: i32 = 1 << 7;
    pub const ROTATE_DELTA: i32 = 1 << 8;
}

impl Encode for Relatives {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
}

// ---------------------------------------------------------------------------
// Join / configuration flow
// ---------------------------------------------------------------------------

/// `ClientboundLoginPacket` record + `CommonPlayerSpawnInfo.write`.
/// `dimension_type` is a `holderRegistry(DIMENSION_TYPE)` reference
/// (plain VarInt entry id); `dimension` a `minecraft:dimension` resource key;
/// `previous_game_type`: `GameType.OPTIONAL_STREAM_CODEC` =
/// `ByteBufCodecs.OPTIONAL_VAR_INT` mapped through `OptionalInt`, so absent is
/// `VarInt 0` and `gameType.getId() + 1` otherwise (26.3; 26.2 wrote a nullable
/// `i8` byte with -1 for absent);
/// `last_death_location`: nullable `GlobalPos`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommonPlayerSpawnInfo {
    /// Registry entry id into `minecraft:dimension_type`.
    pub dimension_type: i32,
    pub dimension: Identifier,
    pub game_type: GameType,
    /// `None` encodes as `VarInt 0`; `Some(g)` as `VarInt g.0 + 1`.
    pub previous_game_type: Option<GameType>,
    pub is_flat: bool,
    pub last_death_location: Option<GlobalPos>,
    pub portal_cooldown: i32,
    pub sea_level: i32,
}

impl Encode for CommonPlayerSpawnInfo {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.dimension_type).encode(out);
        write_resource_key(out, &self.dimension);
        // `GameType.STREAM_CODEC`: VarInt of `getId()`.
        VarInt(self.game_type.0).encode(out);
        // `GameType.OPTIONAL_STREAM_CODEC`: `0` = absent, `id + 1` = present.
        match self.previous_game_type {
            Some(g) => VarInt(g.0 + 1).encode(out),
            None => VarInt(0).encode(out),
        }
        self.is_flat.encode(out);
        match &self.last_death_location {
            Some(g) => {
                true.encode(out);
                g.encode(out);
            }
            None => false.encode(out),
        }
        VarInt(self.portal_cooldown).encode(out);
        VarInt(self.sea_level).encode(out);
    }
}

/// `ClientboundLoginPacket`: int + bool + collection(level resource keys) +
/// 3 VarInts + 3 bools + [`CommonPlayerSpawnInfo`] + `onlineMode` bool +
/// `enforcesSecureChat` bool (`ClientboundLoginPacket`, 26.2).
#[derive(Debug, Clone, PartialEq)]
pub struct Login {
    pub player_id: i32,
    pub hardcore: bool,
    pub levels: Vec<Identifier>,
    pub max_players: i32,
    pub chunk_radius: i32,
    pub simulation_distance: i32,
    pub reduced_debug_info: bool,
    pub show_death_screen: bool,
    pub do_limited_crafting: bool,
    pub common: CommonPlayerSpawnInfo,
    /// `Server.usesAuthentication()`. The backend always sends `false`: it sits behind the proxy.
    pub online_mode: bool,
    pub enforces_secure_chat: bool,
}

impl Encode for Login {
    fn encode(&self, out: &mut Vec<u8>) {
        self.player_id.encode(out);
        self.hardcore.encode(out);
        VarInt(self.levels.len() as i32).encode(out);
        for l in &self.levels {
            write_resource_key(out, l);
        }
        VarInt(self.max_players).encode(out);
        VarInt(self.chunk_radius).encode(out);
        VarInt(self.simulation_distance).encode(out);
        self.reduced_debug_info.encode(out);
        self.show_death_screen.encode(out);
        self.do_limited_crafting.encode(out);
        self.common.encode(out);
        self.online_mode.encode(out);
        self.enforces_secure_chat.encode(out);
    }
}

impl Login {
    pub const ID: PacketId = mc_data::packets::play::clientbound::LOGIN;
}

/// `ClientboundRespawnPacket`: [`CommonPlayerSpawnInfo`] + keep-data byte
/// (`KEEP_ATTRIBUTE_MODIFIERS = 1`, `KEEP_ENTITY_DATA = 2`).
#[derive(Debug, Clone, PartialEq)]
pub struct Respawn {
    pub common: CommonPlayerSpawnInfo,
    pub data_to_keep: u8,
}

impl Encode for Respawn {
    fn encode(&self, out: &mut Vec<u8>) {
        self.common.encode(out);
        self.data_to_keep.encode(out);
    }
}

impl Respawn {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RESPAWN;
    pub const KEEP_ATTRIBUTE_MODIFIERS: u8 = 1;
    pub const KEEP_ENTITY_DATA: u8 = 2;
    pub const KEEP_ALL_DATA: u8 = 3;
}

impl Decode<'_> for Respawn {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Respawn { common: CommonPlayerSpawnInfo::decode(r)?, data_to_keep: u8::decode(r)? })
    }
}

/// `ClientboundStartConfigurationPacket`: unit (empty body).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StartConfiguration;

impl Encode for StartConfiguration {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl StartConfiguration {
    pub const ID: PacketId = mc_data::packets::play::clientbound::START_CONFIGURATION;
}

/// `ClientboundDisconnectPacket` (common): trusted context-free component.
#[derive(Debug, Clone, PartialEq)]
pub struct Disconnect {
    pub reason: Text,
}

impl Encode for Disconnect {
    fn encode(&self, out: &mut Vec<u8>) {
        self.reason.encode(out);
    }
}

impl Disconnect {
    pub const ID: PacketId = mc_data::packets::play::clientbound::DISCONNECT;
}

/// `ClientboundKeepAlivePacket` (common): long id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepAlive {
    pub id: i64,
}

impl Encode for KeepAlive {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

impl KeepAlive {
    pub const ID: PacketId = mc_data::packets::play::clientbound::KEEP_ALIVE;
}

/// `ClientboundPingPacket` (common): int id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ping {
    pub id: i32,
}

impl Encode for Ping {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

impl Ping {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PING;
}

/// `ClientboundBundleDelimiterPacket`: unit (empty body).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BundleDelimiter;

impl Encode for BundleDelimiter {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl BundleDelimiter {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BUNDLE_DELIMITER;
}

// ---------------------------------------------------------------------------
// Chunks / light
// ---------------------------------------------------------------------------

/// `ClientboundLevelChunkWithLightPacket`.
///
/// `x`,`z` are encoded as plain big-endian i32s, then `data` is appended
/// verbatim. The pre-encoded `data` covers **everything after x,z**:
/// `ClientboundLevelChunkPacketData` (heightmaps map, section-bytes with
/// VarInt length, block-entity list) followed by
/// `ClientboundLightUpdatePacketData` (sky/block/empty-sky/empty-block
/// bitsets, then sky layers and block layers each as VarInt count of
/// VarInt-length-prefixed 2048-byte entries). Encode with
/// `mc_world::packet::encode_chunk_packet_body` (or a cached `Bytes` of it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LevelChunkWithLight {
    pub x: i32,
    pub z: i32,
    pub data: Bytes,
}

impl Encode for LevelChunkWithLight {
    fn encode(&self, out: &mut Vec<u8>) {
        self.x.encode(out);
        self.z.encode(out);
        out.extend_from_slice(&self.data);
    }
}

impl LevelChunkWithLight {
    pub const ID: PacketId = mc_data::packets::play::clientbound::LEVEL_CHUNK_WITH_LIGHT;
}

/// One chunk's biome payload (`ClientboundChunksBiomesPacket.ChunkBiomeData`):
/// the packed chunk position long, then a byte array holding every section's
/// encoded biome container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkBiomeData {
    pub x: i32,
    pub z: i32,
    pub buffer: Vec<u8>,
}

/// `ClientboundChunksBiomesPacket` (`ClientboundChunksBiomesPacket`):
/// a VarInt-counted list of `ChunkBiomeData`. Field order is the record's
/// write order — `writeCollection` of `{chunkPos long, byte[]}`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChunksBiomes {
    pub chunks: Vec<ChunkBiomeData>,
}

impl Encode for ChunksBiomes {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.chunks.len() as i32).encode(out);
        for c in &self.chunks {
            // `writeChunkPos` = `ChunkPos.pack()` long (x low, z high).
            let packed = (c.x as i64 & 0xFFFF_FFFF) | ((c.z as i64 & 0xFFFF_FFFF) << 32);
            packed.encode(out);
            write_byte_array(out, &c.buffer);
        }
    }
}

impl ChunksBiomes {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CHUNKS_BIOMES;
}

impl Decode<'_> for ChunksBiomes {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        if n < 0 {
            return Err(DecodeError::Other("negative chunk count".into()));
        }
        // `ClientboundChunksBiomesPacket`: the two-megabyte cap is
        // `readByteArray(2097152)`; the list itself is unbounded in practice.
        let mut chunks = Vec::with_capacity((n as usize).min(r.len()));
        for _ in 0..n {
            let packed = i64::decode(r)?;
            let x = (packed & 0xFFFF_FFFF) as i32;
            let z = ((packed >> 32) & 0xFFFF_FFFF) as i32;
            let buffer = crate::types::read_byte_array(r, 2 * 1024 * 1024)?.to_vec();
            chunks.push(ChunkBiomeData { x, z, buffer });
        }
        Ok(Self { chunks })
    }
}

/// `ClientboundForgetLevelChunkPacket`: packed long ChunkPos
/// (`writeChunkPos` = `ChunkPos.pack` long; note this differs from the
/// `ChunkPos` struct's own `Encode`, which writes x/z as two i32s).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForgetLevelChunk {
    pub pos: ChunkPos,
}

impl Encode for ForgetLevelChunk {
    fn encode(&self, out: &mut Vec<u8>) {
        let v = (self.pos.x as u64 & 0xffff_ffff) | ((self.pos.z as u64 & 0xffff_ffff) << 32);
        (v as i64).encode(out);
    }
}

impl ForgetLevelChunk {
    pub const ID: PacketId = mc_data::packets::play::clientbound::FORGET_LEVEL_CHUNK;
}

/// `ClientboundSetChunkCacheCenterPacket`: two VarInts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetChunkCacheCenter {
    pub x: i32,
    pub z: i32,
}

impl Encode for SetChunkCacheCenter {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.x).encode(out);
        VarInt(self.z).encode(out);
    }
}

impl SetChunkCacheCenter {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_CHUNK_CACHE_CENTER;
}

/// `ClientboundSetChunkCacheRadiusPacket`: one VarInt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetChunkCacheRadius {
    pub radius: i32,
}

impl Encode for SetChunkCacheRadius {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.radius).encode(out);
    }
}

impl SetChunkCacheRadius {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_CHUNK_CACHE_RADIUS;
}

/// `ClientboundSetSimulationDistancePacket`: one VarInt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetSimulationDistance {
    pub simulation_distance: i32,
}

impl Encode for SetSimulationDistance {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.simulation_distance).encode(out);
    }
}

impl SetSimulationDistance {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_SIMULATION_DISTANCE;
}

/// `ClientboundChunkBatchStartPacket`: unit (empty body).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChunkBatchStart;

impl Encode for ChunkBatchStart {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl ChunkBatchStart {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CHUNK_BATCH_START;
}

/// `ClientboundChunkBatchFinishedPacket`: one VarInt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkBatchFinished {
    pub batch_size: i32,
}

impl Encode for ChunkBatchFinished {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.batch_size).encode(out);
    }
}

impl ChunkBatchFinished {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CHUNK_BATCH_FINISHED;
}

/// One light-update payload: four bitsets (VarInt word-count + i64 words,
/// trailing zero words trimmed) + sky layers + block layers, each a VarInt
/// count of entries where each entry is a VarInt byte-length (always 2048)
/// plus the raw bytes (`ClientboundLightUpdatePacketData.write`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LightUpdateData {
    pub sky_y_mask: BitSet,
    pub block_y_mask: BitSet,
    pub empty_sky_y_mask: BitSet,
    pub empty_block_y_mask: BitSet,
    pub sky_updates: Vec<Vec<u8>>,
    pub block_updates: Vec<Vec<u8>>,
}

impl LightUpdateData {
    fn encode_body(&self, out: &mut Vec<u8>) {
        self.sky_y_mask.encode(out);
        self.block_y_mask.encode(out);
        self.empty_sky_y_mask.encode(out);
        self.empty_block_y_mask.encode(out);
        VarInt(self.sky_updates.len() as i32).encode(out);
        for layer in &self.sky_updates {
            write_byte_array(out, layer);
        }
        VarInt(self.block_updates.len() as i32).encode(out);
        for layer in &self.block_updates {
            write_byte_array(out, layer);
        }
    }
}

/// `ClientboundLightUpdatePacket`: VarInt x + VarInt z + [`LightUpdateData`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LightUpdate {
    pub x: i32,
    pub z: i32,
    pub data: LightUpdateData,
}

impl Encode for LightUpdate {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.x).encode(out);
        VarInt(self.z).encode(out);
        self.data.encode_body(out);
    }
}

impl LightUpdate {
    pub const ID: PacketId = mc_data::packets::play::clientbound::LIGHT_UPDATE;
}

// ---------------------------------------------------------------------------
// Player positioning
// ---------------------------------------------------------------------------

/// `ClientboundPlayerPositionPacket`: VarInt teleport id +
/// [`PositionMoveRotation`] + [`Relatives`] VarInt mask.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerPosition {
    pub teleport_id: i32,
    pub change: PositionMoveRotation,
    pub relatives: Relatives,
}

impl Encode for PlayerPosition {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.teleport_id).encode(out);
        self.change.encode(out);
        self.relatives.encode(out);
    }
}

impl PlayerPosition {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_POSITION;
}

/// `ClientboundPlayerRotationPacket`: yRot + relativeY + xRot + relativeX.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerRotation {
    pub y_rot: f32,
    pub relative_y: bool,
    pub x_rot: f32,
    pub relative_x: bool,
}

impl Encode for PlayerRotation {
    fn encode(&self, out: &mut Vec<u8>) {
        self.y_rot.encode(out);
        self.relative_y.encode(out);
        self.x_rot.encode(out);
        self.relative_x.encode(out);
    }
}

impl PlayerRotation {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_ROTATION;
}

// ---------------------------------------------------------------------------
// World state
// ---------------------------------------------------------------------------

/// `ClientboundGameEventPacket`: u8 event id + float param. Known ids:
/// 0 no-respawn-block, 1 start-raining, 2 stop-raining, 3 change-game-mode,
/// 4 win-game, 5 demo-event, 6 arrow-hit-sound, 7 rain-level, 8
/// thunder-level, 9 puffer-sting, 10 elder-guardian, 11 immediate-respawn,
/// 12 limited-crafting, 13 chunks-load-start.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameEvent {
    pub event: u8,
    pub param: f32,
}

impl Encode for GameEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        self.event.encode(out);
        self.param.encode(out);
    }
}

impl GameEvent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::GAME_EVENT;
}

/// `ClientboundSetDefaultSpawnPositionPacket`: 26.1 form is a single
/// `LevelData.RespawnData` (global pos + yaw + pitch).
#[derive(Debug, Clone, PartialEq)]
pub struct SetDefaultSpawnPosition {
    pub respawn: RespawnData,
}

impl Encode for SetDefaultSpawnPosition {
    fn encode(&self, out: &mut Vec<u8>) {
        self.respawn.encode(out);
    }
}

impl SetDefaultSpawnPosition {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_DEFAULT_SPAWN_POSITION;
}

/// `ClientboundChangeDifficultyPacket`: `Difficulty` idMapper VarInt + locked bool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeDifficulty {
    pub difficulty: Difficulty,
    pub locked: bool,
}

impl Encode for ChangeDifficulty {
    fn encode(&self, out: &mut Vec<u8>) {
        self.difficulty.encode(out);
        self.locked.encode(out);
    }
}

impl ChangeDifficulty {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CHANGE_DIFFICULTY;
}

/// One entry of the 26.1 world-clock map: `holderRegistry(WORLD_CLOCK)`
/// (plain VarInt entry id) + `ClockNetworkState` (VarLong total ticks, float
/// partial tick, float rate).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockUpdate {
    /// Registry entry id into `minecraft:world_clock`.
    pub clock: i32,
    pub total_ticks: i64,
    pub partial_tick: f32,
    pub rate: f32,
}

impl ClockUpdate {
    fn encode_entry(&self, out: &mut Vec<u8>) {
        VarInt(self.clock).encode(out);
        VarLong(self.total_ticks).encode(out);
        self.partial_tick.encode(out);
        self.rate.encode(out);
    }
}

/// `ClientboundSetTimePacket` (26.1 world-clock form): long game time +
/// map of clock holder -> network state (VarInt count, NOT a hash order —
/// encode in canonical order).
#[derive(Debug, Clone, PartialEq)]
pub struct SetTime {
    pub game_time: i64,
    pub clocks: Vec<ClockUpdate>,
}

impl Encode for SetTime {
    fn encode(&self, out: &mut Vec<u8>) {
        self.game_time.encode(out);
        VarInt(self.clocks.len() as i32).encode(out);
        for c in &self.clocks {
            c.encode_entry(out);
        }
    }
}

impl SetTime {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_TIME;
}

/// `ClientboundSetTimePacket.STREAM_CODEC` (`ClientboundSetTimePacket`):
/// long game time, then the clock map — `VarInt` count, and per entry
/// `WorldClock.STREAM_CODEC` (registry id) + `ClockNetworkState.STREAM_CODEC`
/// (`VarLong totalTicks`, `float partialTick`, `float rate`;
/// `ClockNetworkState`).
impl Decode<'_> for SetTime {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let game_time = i64::decode(r)?;
        let n = VarInt::decode(r)?.0;
        if n < 0 || n as usize > 64 {
            return Err(DecodeError::Other("SetTime: implausible clock count".into()));
        }
        let mut clocks = Vec::with_capacity((n as usize).min(r.len()));
        for _ in 0..n {
            clocks.push(ClockUpdate {
                clock: VarInt::decode(r)?.0,
                total_ticks: VarLong::decode(r)?.0,
                partial_tick: f32::decode(r)?,
                rate: f32::decode(r)?,
            });
        }
        Ok(SetTime { game_time, clocks })
    }
}

/// `ClientboundPlayerAbilitiesPacket`: bitfield byte (1 invulnerable,
/// 2 flying, 4 can-fly, 8 instabuild) + flying speed + walking speed floats.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerAbilities {
    pub invulnerable: bool,
    pub flying: bool,
    pub can_fly: bool,
    pub instabuild: bool,
    pub flying_speed: f32,
    pub walking_speed: f32,
}

impl Encode for PlayerAbilities {
    fn encode(&self, out: &mut Vec<u8>) {
        let mut flags = 0u8;
        if self.invulnerable {
            flags |= 1;
        }
        if self.flying {
            flags |= 2;
        }
        if self.can_fly {
            flags |= 4;
        }
        if self.instabuild {
            flags |= 8;
        }
        flags.encode(out);
        self.flying_speed.encode(out);
        self.walking_speed.encode(out);
    }
}

impl PlayerAbilities {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_ABILITIES;
}

// ---------------------------------------------------------------------------
// Player list
// ---------------------------------------------------------------------------

/// `ClientboundPlayerInfoUpdatePacket.Action` ordinals (wire order of the
/// per-entry payloads): 0 add-player, 1 initialize-chat, 2 update-game-mode,
/// 3 update-listed, 4 update-latency, 5 update-display-name, 6
/// update-list-order, 7 update-hat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerInfoAction {
    AddPlayer,
    InitializeChat,
    UpdateGameMode,
    UpdateListed,
    UpdateLatency,
    UpdateDisplayName,
    UpdateListOrder,
    UpdateHat,
}

impl PlayerInfoAction {
    fn ordinal(self) -> usize {
        match self {
            Self::AddPlayer => 0,
            Self::InitializeChat => 1,
            Self::UpdateGameMode => 2,
            Self::UpdateListed => 3,
            Self::UpdateLatency => 4,
            Self::UpdateDisplayName => 5,
            Self::UpdateListOrder => 6,
            Self::UpdateHat => 7,
        }
    }
}

/// One game-profile property (`ByteBufCodecs.GAME_PROFILE_PROPERTIES`):
/// name(16..64 chars) + value(32767) + optional signature(1024).
fn encode_profile_property(out: &mut Vec<u8>, p: &ProfileProperty) {
    let _ = write_utf8(out, &p.name, 64);
    let _ = write_utf8(out, &p.value, 32767);
    match &p.signature {
        Some(s) => {
            true.encode(out);
            let _ = write_utf8(out, s, 1024);
        }
        None => false.encode(out),
    }
}

/// Signed chat session (`RemoteChatSession.Data`): session UUID + expiry
/// instant (epoch millis i64) + raw public-key bytes (VarInt-length-prefixed,
/// max 512) + key signature bytes (max 4096). `None` encodes as bool false.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSession {
    pub session_id: Uuid,
    pub expires_at_millis: i64,
    pub public_key: Vec<u8>,
    pub key_signature: Vec<u8>,
}

impl ChatSession {
    fn encode_data(&self, out: &mut Vec<u8>) {
        self.session_id.encode(out);
        self.expires_at_millis.encode(out);
        write_byte_array(out, &self.public_key);
        write_byte_array(out, &self.key_signature);
    }
}

/// `ClientboundPlayerInfoUpdatePacket.Entry` payload: only the fields for
/// the set actions are present, in action-ordinal order. Actions bitset is
/// `writeEnumSet` = fixed bitset (`ceil(8/8)` = 1 raw byte, little-endian
/// bit numbering); entries are a VarInt-counted list keyed by profile UUID.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerInfoEntry {
    pub profile_id: Uuid,
    /// ADD_PLAYER: profile name (max 16 chars) + properties (max 16).
    pub profile: Option<GameProfile>,
    /// INITIALIZE_CHAT.
    pub chat_session: Option<ChatSession>,
    /// UPDATE_GAME_MODE.
    pub game_mode: Option<GameType>,
    /// UPDATE_LISTED.
    pub listed: Option<bool>,
    /// UPDATE_LATENCY.
    pub latency: Option<i32>,
    /// UPDATE_DISPLAY_NAME (nullable component).
    pub display_name: Option<Option<Text>>,
    /// UPDATE_LIST_ORDER.
    pub list_order: Option<i32>,
    /// UPDATE_HAT.
    pub show_hat: Option<bool>,
}

impl PlayerInfoEntry {
    fn encode_with(&self, actions: &[PlayerInfoAction], out: &mut Vec<u8>) {
        self.profile_id.encode(out);
        for a in actions {
            match a {
                PlayerInfoAction::AddPlayer => {
                    // Vanilla requires the profile when ADD_PLAYER is set; always write name +
                    // properties so the wire layout stays aligned with decoders even if omitted.
                    if let Some(profile) = &self.profile {
                        let _ = write_utf8(out, &profile.name, 16);
                        let count = profile.properties.len().min(MAX_PROFILE_PROPERTIES);
                        VarInt(count as i32).encode(out);
                        for p in profile.properties.iter().take(count) {
                            encode_profile_property(out, p);
                        }
                    } else {
                        let _ = write_utf8(out, "", 16);
                        VarInt(0).encode(out);
                    }
                }
                PlayerInfoAction::InitializeChat => match &self.chat_session {
                    Some(s) => {
                        true.encode(out);
                        s.encode_data(out);
                    }
                    None => false.encode(out),
                },
                PlayerInfoAction::UpdateGameMode => {
                    VarInt(self.game_mode.map(|g| g.0).unwrap_or(0)).encode(out);
                }
                PlayerInfoAction::UpdateListed => {
                    self.listed.unwrap_or(false).encode(out);
                }
                PlayerInfoAction::UpdateLatency => {
                    VarInt(self.latency.unwrap_or(0)).encode(out);
                }
                PlayerInfoAction::UpdateDisplayName => {
                    write_opt_text(out, &self.display_name.clone().flatten());
                }
                PlayerInfoAction::UpdateListOrder => {
                    VarInt(self.list_order.unwrap_or(0)).encode(out);
                }
                PlayerInfoAction::UpdateHat => {
                    self.show_hat.unwrap_or(false).encode(out);
                }
            }
        }
    }
}

/// `ClientboundPlayerInfoUpdatePacket`: EnumSet actions bitset + entries.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerInfoUpdate {
    pub actions: Vec<PlayerInfoAction>,
    pub entries: Vec<PlayerInfoEntry>,
}

impl Encode for PlayerInfoUpdate {
    fn encode(&self, out: &mut Vec<u8>) {
        let mut mask = BitSet::default();
        for a in &self.actions {
            mask.set(a.ordinal());
        }
        write_fixed_bitset(out, &mask, 8);
        VarInt(self.entries.len() as i32).encode(out);
        for e in &self.entries {
            e.encode_with(&self.actions, out);
        }
    }
}

impl PlayerInfoUpdate {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_INFO_UPDATE;
}

/// `ClientboundPlayerInfoRemovePacket`: VarInt-counted UUID list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerInfoRemove {
    pub profile_ids: Vec<Uuid>,
}

impl Encode for PlayerInfoRemove {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.profile_ids.len() as i32).encode(out);
        for id in &self.profile_ids {
            id.encode(out);
        }
    }
}

impl PlayerInfoRemove {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_INFO_REMOVE;
}

// ---------------------------------------------------------------------------
// Entities
// ---------------------------------------------------------------------------

/// `ClientboundAddEntityPacket`: VarInt id + UUID + entity-type registry
/// VarInt + 3 doubles + `LpVec3` movement + packed-rot bytes xRot/yRot/head
/// + VarInt data.
#[derive(Debug, Clone, PartialEq)]
pub struct AddEntity {
    pub id: i32,
    pub uuid: Uuid,
    /// Registry entry id into `minecraft:entity_type`.
    pub entity_type: i32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub movement: Vec3,
    pub x_rot: Angle,
    pub y_rot: Angle,
    pub y_head_rot: Angle,
    pub data: i32,
}

impl Encode for AddEntity {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.uuid.encode(out);
        VarInt(self.entity_type).encode(out);
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        LpVec3(self.movement).encode(out);
        self.x_rot.encode(out);
        self.y_rot.encode(out);
        self.y_head_rot.encode(out);
        VarInt(self.data).encode(out);
    }
}

impl AddEntity {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ADD_ENTITY;
}

/// `ClientboundTeleportEntityPacket`: VarInt id + [`PositionMoveRotation`]
/// + [`Relatives`] mask + on-ground bool.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TeleportEntity {
    pub id: i32,
    pub change: PositionMoveRotation,
    pub relatives: Relatives,
    pub on_ground: bool,
}

impl Encode for TeleportEntity {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.change.encode(out);
        self.relatives.encode(out);
        self.on_ground.encode(out);
    }
}

impl TeleportEntity {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TELEPORT_ENTITY;
}

/// One `PositionStep` (`PositionStep.STREAM_CODEC` = `Vec3.STREAM_CODEC` +
/// `VarInt tickOffset`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionStep {
    pub pos: Vec3,
    pub tick_offset: i32,
}

/// `PositionPath`: where an entity is going, either linearly (one end
/// position) or in timed steps.
///
/// `PositionPath.STREAM_CODEC` is a dispatch on `PositionPath.Type`
/// (`PositionPath`): `VarInt type id` (0 `LINEAR`, 1 `STEPPED`)
/// then the type's own codec — `Vec3` for linear, `list<PositionStep>` for
/// stepped (`PositionPath$Stepped.STREAM_CODEC`).
#[derive(Debug, Clone, PartialEq)]
pub enum PositionPath {
    Linear { end: Vec3 },
    Stepped { steps: Vec<PositionStep>, start_immediately: bool },
}

impl PositionPath {
    /// `PositionPath.endPosition`: the final position of the path.
    pub fn end_position(&self) -> Vec3 {
        match self {
            PositionPath::Linear { end } => *end,
            PositionPath::Stepped { steps, .. } => {
                steps.last().map_or(Vec3::ZERO, |s| s.pos)
            }
        }
    }
}

impl Encode for PositionPath {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            PositionPath::Linear { end } => {
                VarInt(0).encode(out);
                end.encode(out);
            }
            PositionPath::Stepped { steps, start_immediately } => {
                VarInt(1).encode(out);
                VarInt(steps.len() as i32).encode(out);
                for s in steps {
                    s.pos.encode(out);
                    VarInt(s.tick_offset).encode(out);
                }
                // Trailing `startImmediately` bool (the stepped path codec
                // writes it after the steps, unlike the move-packet VecDelta
                // codec which reads it before them).
                start_immediately.encode(out);
            }
        }
    }
}

impl<'a> Decode<'a> for PositionPath {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        match VarInt::decode(r)?.0 {
            1 => {
                let n = VarInt::decode(r)?.0;
                if n < 0 {
                    return Err(DecodeError::InvalidLength { len: n, max: i32::MAX });
                }
                // Each step is 24 bytes of Vec3 plus at least 1 byte of
                // tickOffset, so the count cannot exceed the bytes left.
                let max = r.len() / 25;
                if n as usize > max {
                    return Err(DecodeError::TooManyElements(n as usize, max));
                }
                let mut steps = Vec::with_capacity(n as usize);
                for _ in 0..n {
                    steps.push(PositionStep {
                        pos: Vec3::decode(r)?,
                        tick_offset: VarInt::decode(r)?.0,
                    });
                }
                let start_immediately = bool::decode(r)?;
                Ok(PositionPath::Stepped { steps, start_immediately })
            }
            // `ByIdMap.continuous(..., OutOfBoundsStrategy.ZERO)` on the type
            // maps an unknown id to `LINEAR`.
            _ => Ok(PositionPath::Linear { end: Vec3::decode(r)? }),
        }
    }
}

/// `ClientboundAddEntityMotionPacket` (26.4, play/clientbound id 2):
/// `VarInt id` + `Vec3.LP_STREAM_CODEC impulse`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AddEntityMotion {
    pub id: i32,
    pub impulse: Vec3,
}

impl AddEntityMotion {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ADD_ENTITY_MOTION;
}

impl Encode for AddEntityMotion {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        LpVec3(self.impulse).encode(out);
    }
}

impl Decode<'_> for AddEntityMotion {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(AddEntityMotion {
            id: VarInt::decode(r)?.0,
            impulse: LpVec3::decode(r)?.0,
        })
    }
}

/// `ClientboundEntityPositionSyncPacket` (26.4): VarInt id + [`PositionPath`] +
/// `float yRot` + `float xRot` + `float yHeadRot` + on-ground bool.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityPositionSync {
    pub id: i32,
    pub position: PositionPath,
    pub y_rot: f32,
    pub x_rot: f32,
    pub y_head_rot: f32,
    pub on_ground: bool,
}

impl Encode for EntityPositionSync {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.position.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
        self.y_head_rot.encode(out);
        self.on_ground.encode(out);
    }
}

impl EntityPositionSync {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ENTITY_POSITION_SYNC;
}

/// One `VecDelta.Stepped.DeltaStep`: a 1/4096-block per-axis delta applied
/// after `ticks` ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VecDeltaStep {
    pub ticks: i32,
    pub xa: i16,
    pub ya: i16,
    pub za: i16,
}

/// `VecDelta` (26.4): linear (three shorts) or stepped (`bool startImmediately` + `stepCount` steps).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VecDelta {
    Linear { xa: i16, ya: i16, za: i16 },
    Stepped { steps: Vec<VecDeltaStep>, start_immediately: bool },
}

impl VecDelta {
    /// `VecDelta.ZERO`: the linear all-zero delta.
    pub const ZERO: VecDelta = VecDelta::Linear { xa: 0, ya: 0, za: 0 };

    /// `VecDelta.stepCount`: 0 for the linear form, `steps.len()` otherwise.
    pub fn step_count(&self) -> i32 {
        match self {
            VecDelta::Linear { .. } => 0,
            VecDelta::Stepped { steps, .. } => steps.len() as i32,
        }
    }

    pub fn last_delta(&self) -> (i16, i16, i16) {
        match self {
            VecDelta::Linear { xa, ya, za } => (*xa, *ya, *za),
            VecDelta::Stepped { steps, .. } => {
                steps.last().map_or((0, 0, 0), |s| (s.xa, s.ya, s.za))
            }
        }
    }
}

impl Encode for VecDelta {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            VecDelta::Linear { xa, ya, za } => {
                xa.encode(out);
                ya.encode(out);
                za.encode(out);
            }
            VecDelta::Stepped { steps, start_immediately } => {
                start_immediately.encode(out);
                for s in steps {
                    VarInt(s.ticks).encode(out);
                    s.xa.encode(out);
                    s.ya.encode(out);
                    s.za.encode(out);
                }
            }
        }
    }
}

impl<'a> Decode<'a> for VecDelta {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        VecDelta::decode_with_steps(r, 0)
    }
}

impl VecDelta {
    /// `VecDelta.read(buf, stepCount)` (26.4: reads `bool startImmediately` before steps).
    pub fn decode_with_steps<'a>(r: &mut &'a [u8], step_count: i32) -> Result<Self, DecodeError> {
        if step_count <= 0 {
            return Ok(VecDelta::Linear { xa: i16::decode(r)?, ya: i16::decode(r)?, za: i16::decode(r)? });
        }
        let start_immediately = bool::decode(r)?;
        let max_steps = r.len() / 7;
        if step_count as usize > max_steps {
            return Err(DecodeError::TooManyElements(step_count as usize, max_steps));
        }
        let mut steps = Vec::with_capacity(step_count as usize);
        for _ in 0..step_count {
            steps.push(VecDeltaStep {
                ticks: VarInt::decode(r)?.0,
                xa: i16::decode(r)?,
                ya: i16::decode(r)?,
                za: i16::decode(r)?,
            });
        }
        Ok(VecDelta::Stepped { steps, start_immediately })
    }
}

/// `ClientboundMoveEntityPacket.Pos` (`ClientboundMoveEntityPacket$Pos`):
/// `VarInt entityId | VarInt properties | VecDelta`.
///
/// `properties = packProperties(onGround, delta.stepCount())` =
/// `(onGround ? 1 : 0) | stepCount << 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEntityPos {
    pub entity_id: i32,
    pub delta: VecDelta,
    pub on_ground: bool,
}

impl Encode for MoveEntityPos {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        VarInt(pack_properties(self.on_ground, self.delta.step_count())).encode(out);
        self.delta.encode(out);
    }
}

impl MoveEntityPos {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MOVE_ENTITY_POS;
}

/// `ClientboundMoveEntityPacket.PosRot` (`ClientboundMoveEntityPacket$PosRot`):
/// `VarInt entityId | VarInt properties | VecDelta | byte yRot | byte xRot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEntityPosRot {
    pub entity_id: i32,
    pub delta: VecDelta,
    pub y_rot: Angle,
    pub x_rot: Angle,
    pub on_ground: bool,
}

impl Encode for MoveEntityPosRot {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        VarInt(pack_properties(self.on_ground, self.delta.step_count())).encode(out);
        self.delta.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
    }
}

impl MoveEntityPosRot {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MOVE_ENTITY_POS_ROT;
}

/// `ClientboundMoveEntityPacket.Rot` (`ClientboundMoveEntityPacket$Rot`):
/// `VarInt entityId | bool onGround | byte yRot | byte xRot`.
///
/// 26.3 moved the on-ground flag from the tail to position 2 and dropped the
/// position shorts: the packet carries no `VecDelta` (`hasPos = false`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MoveEntityRot {
    pub entity_id: i32,
    pub y_rot: Angle,
    pub x_rot: Angle,
    pub on_ground: bool,
}

impl Encode for MoveEntityRot {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        self.on_ground.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
    }
}

impl MoveEntityRot {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MOVE_ENTITY_ROT;
}

/// `ClientboundMoveEntityPacket.packProperties` (`ON_GROUND_FLAG = 1`,
/// `STEP_COUNT_OFFSET = 1`): `(onGround ? 1 : 0) | stepCount << 1`.
#[inline]
pub fn pack_properties(on_ground: bool, step_count: i32) -> i32 {
    i32::from(on_ground) | (step_count << 1)
}

/// `ClientboundMoveEntityPacket.unpackOnGround`.
#[inline]
pub fn unpack_on_ground(properties: i32) -> bool {
    properties & 1 != 0
}

/// `ClientboundMoveEntityPacket.unpackStepCount`: `properties >>> 1`, a logical
/// shift, so the packed sign bit never reaches the step count.
#[inline]
pub fn unpack_step_count(properties: i32) -> i32 {
    ((properties as u32) >> 1) as i32
}

/// `ClientboundRotateHeadPacket`: VarInt id + packed-rot head-yaw byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RotateHead {
    pub entity_id: i32,
    pub y_head_rot: Angle,
}

impl Encode for RotateHead {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        self.y_head_rot.encode(out);
    }
}

impl RotateHead {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ROTATE_HEAD;
}

/// `ClientboundSetEntityMotionPacket`: VarInt id + `LpVec3` movement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetEntityMotion {
    pub id: i32,
    pub movement: Vec3,
}

impl Encode for SetEntityMotion {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        LpVec3(self.movement).encode(out);
    }
}

impl SetEntityMotion {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_ENTITY_MOTION;
}

/// `ClientboundSetEntityDataPacket`: VarInt id + packed metadata list
/// ([`encode_packed`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SetEntityData {
    pub id: i32,
    pub items: Vec<EntityDataItem>,
}

impl Encode for SetEntityData {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        encode_packed(&self.items, out);
    }
}

impl SetEntityData {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_ENTITY_DATA;
}

/// One equipment entry: `EquipmentSlot` ordinal (0 mainhand, 1 offhand,
/// 2 feet, 3 legs, 4 chest, 5 head, 6 body, 7 saddle — enum declaration
/// order, `EquipmentSlot`) + stack.
#[derive(Debug, Clone, PartialEq)]
pub struct EquipmentEntry {
    pub slot: EquipmentSlot,
    pub stack: Slot,
}

/// `ClientboundSetEquipmentPacket`: VarInt entity + entries, each slot byte
/// (the enum ordinal) OR'd with `0x80` continuation bit except the last
/// (`ClientboundSetEquipmentPacket`).
#[derive(Debug, Clone, PartialEq)]
pub struct SetEquipment {
    pub entity: i32,
    pub slots: Vec<EquipmentEntry>,
}

impl Encode for SetEquipment {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity).encode(out);
        for (i, e) in self.slots.iter().enumerate() {
            let mut id = e.slot.to_ordinal() as u8;
            if i + 1 != self.slots.len() {
                id |= 0x80;
            }
            id.encode(out);
            e.stack.encode(out);
        }
    }
}

impl Decode<'_> for SetEquipment {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let entity = VarInt::decode(r)?.0;
        let mut slots = Vec::new();
        loop {
            let byte = u8::decode(r)?;
            let slot = EquipmentSlot::from_ordinal((byte & 0x7F) as i32)
                .ok_or_else(|| DecodeError::Other(format!("bad equipment slot {}", byte & 0x7F)))?;
            let stack = Slot::decode(r)?;
            slots.push(EquipmentEntry { slot, stack });
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok(SetEquipment { entity, slots })
    }
}

impl SetEquipment {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_EQUIPMENT;
}

/// `ClientboundRemoveEntitiesPacket`: VarInt int-id list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveEntities {
    pub entity_ids: Vec<i32>,
}

impl Encode for RemoveEntities {
    fn encode(&self, out: &mut Vec<u8>) {
        write_int_id_list(out, &self.entity_ids);
    }
}

impl RemoveEntities {
    pub const ID: PacketId = mc_data::packets::play::clientbound::REMOVE_ENTITIES;
}

/// `ClientboundAnimatePacket`: VarInt id + u8 action (0 swing-main,
/// 2 wake-up, 3 swing-offhand, 4 crit, 5 magic-crit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Animate {
    pub id: i32,
    pub action: u8,
}

impl Encode for Animate {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.action.encode(out);
    }
}

impl Decode<'_> for Animate {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Animate { id: VarInt::decode(r)?.0, action: u8::decode(r)? })
    }
}

impl Animate {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ANIMATE;

    /// `ClientboundAnimatePacket.WAKE_UP` (26.3 renumbered the table:
    /// `ClientboundAnimatePacket`; 26.2 had SWING_MAIN_HAND 0,
    /// WAKE_UP 2, SWING_OFF_HAND 3, CRITICAL_HIT 4, MAGIC_CRITICAL_HIT 5).
    pub const WAKE_UP: u8 = 0;
    /// `ClientboundAnimatePacket.CRITICAL_HIT`.
    pub const CRITICAL_HIT: u8 = 1;
    /// `ClientboundAnimatePacket.MAGIC_CRITICAL_HIT`.
    pub const MAGIC_CRITICAL_HIT: u8 = 2;
}

/// `SwingAnimationType` ids (`SwingAnimationType`, read back through
/// `ByIdMap.continuous(..., ZERO)`, so an unknown id decodes as `NONE`).
pub const SWING_ANIMATION_NONE: i32 = 0;
pub const SWING_ANIMATION_WHACK: i32 = 1;
pub const SWING_ANIMATION_STAB: i32 = 2;
/// `SwingAnimation.DEFAULT` = `WHACK` for 6 ticks
/// (`SwingAnimation`, `DEFAULT` static initialiser).
pub const SWING_ANIMATION_DEFAULT_DURATION: i32 = 6;

/// `ClientboundSwingAnimationPacket` — new in 26.3.
///
/// `VarInt entityId | VarInt hand | VarInt animationType | VarInt duration`,
/// i.e. `ClientboundSwingAnimationPacket.STREAM_CODEC` = `BYTE`-less composite
/// of `VAR_INT`, `InteractionHand.STREAM_CODEC`,
/// `SwingAnimation.STREAM_CODEC` (itself `SwingAnimationType.STREAM_CODEC` +
/// `VAR_INT duration`) — `ClientboundSwingAnimationPacket`,
/// `SwingAnimation`.
///
/// It replaces the 26.2 `Animate` swing actions (0 main hand, 3 off hand),
/// which 26.3 removed; the item decides the animation through its
/// `minecraft:attack_animation` component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwingAnimation {
    pub entity_id: i32,
    /// `InteractionHand` ordinal: 0 main hand, 1 off-hand.
    pub hand: i32,
    pub animation: i32,
    pub duration: i32,
}

impl SwingAnimation {
    /// `ClientboundSwingAnimationPacket(entity, MAIN_HAND, animation)`
    /// (`LivingEntity`): the item's animation type with its
    /// unmodified duration (`SwingAnimation`).
    pub fn main_hand(entity_id: i32, animation: i32, duration: i32) -> Self {
        SwingAnimation { entity_id, hand: 0, animation, duration }
    }
}

impl Encode for SwingAnimation {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        VarInt(self.hand).encode(out);
        VarInt(self.animation).encode(out);
        VarInt(self.duration).encode(out);
    }
}

impl Decode<'_> for SwingAnimation {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SwingAnimation {
            entity_id: VarInt::decode(r)?.0,
            hand: VarInt::decode(r)?.0,
            animation: VarInt::decode(r)?.0,
            duration: VarInt::decode(r)?.0,
        })
    }
}

impl SwingAnimation {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SWING_ANIMATION;
}

/// `ClientboundHurtAnimationPacket`: VarInt id + float yaw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HurtAnimation {
    pub id: i32,
    pub yaw: f32,
}

impl Encode for HurtAnimation {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.yaw.encode(out);
    }
}

impl HurtAnimation {
    pub const ID: PacketId = mc_data::packets::play::clientbound::HURT_ANIMATION;
}

/// `ClientboundDamageEventPacket`: VarInt entity + `holderRegistry`
/// damage-type + cause/direct entity ids stored as `id + 1` (VarInt;
/// -1 absent encodes as 0) + optional raw Vec3 (bool + 3 doubles).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DamageEvent {
    pub entity_id: i32,
    /// Registry entry id into `minecraft:damage_type`.
    pub source_type: i32,
    /// -1 when there is no causing entity.
    pub source_cause_id: i32,
    /// -1 when there is no direct entity.
    pub source_direct_id: i32,
    pub source_position: Option<Vec3>,
}

impl Encode for DamageEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        VarInt(self.source_type).encode(out);
        VarInt(self.source_cause_id + 1).encode(out);
        VarInt(self.source_direct_id + 1).encode(out);
        match &self.source_position {
            Some(p) => {
                true.encode(out);
                p.x.encode(out);
                p.y.encode(out);
                p.z.encode(out);
            }
            None => false.encode(out),
        }
    }
}

impl DamageEvent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::DAMAGE_EVENT;
}

impl Decode<'_> for DamageEvent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let entity_id = VarInt::decode(r)?.0;
        let source_type = VarInt::decode(r)?.0;
        let source_cause_id = VarInt::decode(r)?.0 - 1;
        let source_direct_id = VarInt::decode(r)?.0 - 1;
        let source_position = if bool::decode(r)? { Some(Vec3::decode(r)?) } else { None };
        Ok(DamageEvent { entity_id, source_type, source_cause_id, source_direct_id, source_position })
    }
}

/// `ClientboundEntityEventPacket`: int id + event byte (note: id is a
/// fixed int here, unlike most entity packets' VarInt).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityEvent {
    pub entity_id: i32,
    pub event_id: u8,
}

impl Encode for EntityEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        self.entity_id.encode(out);
        self.event_id.encode(out);
    }
}

impl EntityEvent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ENTITY_EVENT;
}

/// `ClientboundTakeItemEntityPacket`: three VarInts (item, player, amount).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeItemEntity {
    pub item_id: i32,
    pub player_id: i32,
    pub amount: i32,
}

impl Encode for TakeItemEntity {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.item_id).encode(out);
        VarInt(self.player_id).encode(out);
        VarInt(self.amount).encode(out);
    }
}

impl TakeItemEntity {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TAKE_ITEM_ENTITY;
}

/// `ClientboundSetPassengersPacket`: VarInt vehicle + VarInt int array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetPassengers {
    pub vehicle: i32,
    pub passengers: Vec<i32>,
}

impl Encode for SetPassengers {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.vehicle).encode(out);
        VarInt(self.passengers.len() as i32).encode(out);
        for p in &self.passengers {
            VarInt(*p).encode(out);
        }
    }
}

impl SetPassengers {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_PASSENGERS;
}
impl Decode<'_> for SetPassengers {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let vehicle = VarInt::decode(r)?.0;
        let len = VarInt::decode(r)?.0;
        let mut passengers = Vec::with_capacity((len.max(0) as usize).min(r.len()));
        for _ in 0..len.max(0) {
            passengers.push(VarInt::decode(r)?.0);
        }
        Ok(SetPassengers { vehicle, passengers })
    }
}

/// `ClientboundSetEntityLinkPacket`: `int sourceId | int destId`
/// (`ClientboundSetEntityLinkPacket`) — a leash link; `dest 0`
/// unlinks (`Leashable.setLeashedTo(…, null)` broadcasts via `fromEntity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetEntityLink {
    pub source_id: i32,
    pub dest_id: i32,
}

impl Encode for SetEntityLink {
    fn encode(&self, out: &mut Vec<u8>) {
        self.source_id.encode(out);
        self.dest_id.encode(out);
    }
}

impl SetEntityLink {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_ENTITY_LINK;
}
impl Decode<'_> for SetEntityLink {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetEntityLink {
            source_id: i32::decode(r)?,
            dest_id: i32::decode(r)?,
        })
    }
}

/// `ClientboundMoveVehiclePacket`: `Vec3 position | f32 yRot | f32 xRot`
/// (`ClientboundMoveVehiclePacket`; `fromEntity` sends the
/// entity's feet position + rotations).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveVehicle {
    pub position: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
}

impl Encode for MoveVehicle {
    fn encode(&self, out: &mut Vec<u8>) {
        self.position.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
    }
}

impl MoveVehicle {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MOVE_VEHICLE;
}
impl Decode<'_> for MoveVehicle {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(MoveVehicle {
            position: Vec3::decode(r)?,
            y_rot: f32::decode(r)?,
            x_rot: f32::decode(r)?,
        })
    }
}

/// One attribute modifier: Identifier id + double amount + operation VarInt
/// (0 add-value, 1 add-multiplied-base, 2 add-multiplied-total).
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeModifier {
    pub id: Identifier,
    pub amount: f64,
    pub operation: i32,
}

impl AttributeModifier {
    fn encode_body(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        self.amount.encode(out);
        VarInt(self.operation).encode(out);
    }
}

/// One attribute snapshot: `holderRegistry(minecraft:attribute)` + double
/// base + VarInt-counted modifier list.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSnapshot {
    /// Registry entry id into `minecraft:attribute`.
    pub attribute: i32,
    pub base: f64,
    pub modifiers: Vec<AttributeModifier>,
}

impl AttributeSnapshot {
    fn encode_body(&self, out: &mut Vec<u8>) {
        VarInt(self.attribute).encode(out);
        self.base.encode(out);
        VarInt(self.modifiers.len() as i32).encode(out);
        for m in &self.modifiers {
            m.encode_body(out);
        }
    }
}

/// `ClientboundUpdateAttributesPacket`: VarInt entity + snapshot list.
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateAttributes {
    pub entity_id: i32,
    pub attributes: Vec<AttributeSnapshot>,
}

impl Encode for UpdateAttributes {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        // `ByteBufCodecs.list(128)` (ClientboundUpdateAttributesPacket STREAM_CODEC):
        // the snapshot list is capped at 128 entries on both sides.
        crate::types::write_count(out, self.attributes.len(), 128);
        for a in &self.attributes {
            a.encode_body(out);
        }
    }
}

impl Decode<'_> for AttributeModifier {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(AttributeModifier {
            id: Identifier::decode(r)?,
            amount: f64::decode(r)?,
            operation: VarInt::decode(r)?.0,
        })
    }
}

impl Decode<'_> for AttributeSnapshot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let attribute = VarInt::decode(r)?.0;
        let base = f64::decode(r)?;
        let modifiers = decode_counted(r, usize::MAX, |r| AttributeModifier::decode(r))?;
        Ok(AttributeSnapshot { attribute, base, modifiers })
    }
}

impl Decode<'_> for UpdateAttributes {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let entity_id = VarInt::decode(r)?.0;
        let attributes = decode_counted(r, 128, |r| AttributeSnapshot::decode(r))?;
        Ok(UpdateAttributes { entity_id, attributes })
    }
}

impl UpdateAttributes {
    pub const ID: PacketId = mc_data::packets::play::clientbound::UPDATE_ATTRIBUTES;
}

/// `ClientboundUpdateMobEffectPacket`: VarInt entity + `holderRegistry`
/// mob-effect + VarInt amplifier + VarInt duration + flags byte
/// (1 ambient, 2 visible, 4 show-icon, 8 blend).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateMobEffect {
    /// Registry entry id into `minecraft:mob_effect`.
    pub effect: i32,
    pub entity_id: i32,
    pub amplifier: i32,
    pub duration_ticks: i32,
    pub ambient: bool,
    pub visible: bool,
    pub show_icon: bool,
    pub blend: bool,
}

impl Encode for UpdateMobEffect {
    fn encode(&self, out: &mut Vec<u8>) {
        // `MobEffect.STREAM_CODEC` = `ByteBufCodecs.holderRegistry(MOB_EFFECT)`
        // = `registry(key, Registry::asHolderIdMap)`: the plain numeric
        // registry id on the wire (`Registry.getId`, NO +1 — the +1 lives in
        // the *separate* `ByteBufCodecs.holder` inline-or-reference codec;
        // `holderRegistry` has no inline arm). `effect` is the
        // `BuiltInRegistries.MOB_EFFECT` id (`registries.json` order: hunger
        // 16, regen 9, absorption 21 — matching the client's `effects.json`),
        // so it encodes verbatim as a VarInt.
        VarInt(self.entity_id).encode(out);
        VarInt(self.effect).encode(out);
        VarInt(self.amplifier).encode(out);
        VarInt(self.duration_ticks).encode(out);
        let mut flags = 0u8;
        if self.ambient {
            flags |= 1;
        }
        if self.visible {
            flags |= 2;
        }
        if self.show_icon {
            flags |= 4;
        }
        if self.blend {
            flags |= 8;
        }
        flags.encode(out);
    }
}

impl UpdateMobEffect {
    pub const ID: PacketId = mc_data::packets::play::clientbound::UPDATE_MOB_EFFECT;
}

/// `ClientboundRemoveMobEffectPacket`: VarInt entity + `holderRegistry`
/// mob-effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveMobEffect {
    pub entity_id: i32,
    /// Registry entry id into `minecraft:mob_effect`.
    pub effect: i32,
}

impl Encode for RemoveMobEffect {
    fn encode(&self, out: &mut Vec<u8>) {
        // Same `holderRegistry` plain-id encoding as `UpdateMobEffect` above.
        VarInt(self.entity_id).encode(out);
        VarInt(self.effect).encode(out);
    }
}

impl RemoveMobEffect {
    pub const ID: PacketId = mc_data::packets::play::clientbound::REMOVE_MOB_EFFECT;
}

/// `ClientboundSetHealthPacket`: float health + VarInt food + float saturation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetHealth {
    pub health: f32,
    pub food: i32,
    pub saturation: f32,
}

impl Encode for SetHealth {
    fn encode(&self, out: &mut Vec<u8>) {
        self.health.encode(out);
        VarInt(self.food).encode(out);
        self.saturation.encode(out);
    }
}

impl SetHealth {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_HEALTH;
}

/// `ClientboundSetExperiencePacket`: float progress + VarInt level +
/// VarInt total (note the level/total wire order).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetExperience {
    pub progress: f32,
    pub level: i32,
    pub total: i32,
}

impl Encode for SetExperience {
    fn encode(&self, out: &mut Vec<u8>) {
        self.progress.encode(out);
        VarInt(self.level).encode(out);
        VarInt(self.total).encode(out);
    }
}

impl SetExperience {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_EXPERIENCE;
}

/// `ClientboundPlayerCombatEnterPacket`: unit (empty body).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayerCombatEnter;

impl Encode for PlayerCombatEnter {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl PlayerCombatEnter {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_COMBAT_ENTER;
}

impl Decode<'_> for PlayerCombatEnter {
    fn decode(_r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PlayerCombatEnter)
    }
}

/// `ClientboundPlayerCombatEndPacket`: VarInt combat duration ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerCombatEnd {
    pub duration_ticks: i32,
}

impl Encode for PlayerCombatEnd {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.duration_ticks).encode(out);
    }
}

impl PlayerCombatEnd {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_COMBAT_END;
}

impl Decode<'_> for PlayerCombatEnd {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PlayerCombatEnd { duration_ticks: VarInt::decode(r)?.0 })
    }
}

/// `ClientboundPlayerCombatKillPacket`: VarInt player + trusted component.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerCombatKill {
    pub player_id: i32,
    pub message: Text,
}

impl Encode for PlayerCombatKill {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.player_id).encode(out);
        self.message.encode(out);
    }
}

impl PlayerCombatKill {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_COMBAT_KILL;
}

impl Decode<'_> for PlayerCombatKill {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PlayerCombatKill { player_id: VarInt::decode(r)?.0, message: Text::decode(r)? })
    }
}

/// `ClientboundProjectilePowerPacket`: VarInt id + double power.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectilePower {
    pub id: i32,
    pub power: f64,
}

impl Encode for ProjectilePower {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.power.encode(out);
    }
}

impl ProjectilePower {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PROJECTILE_POWER;
}

// ---------------------------------------------------------------------------
// Blocks
// ---------------------------------------------------------------------------

/// `ClientboundBlockUpdatePacket`: packed-long BlockPos + VarInt global
/// block-state id (`Block.BLOCK_STATE_REGISTRY` idMapper).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockUpdate {
    pub pos: BlockPos,
    pub state: BlockState,
}

impl Encode for BlockUpdate {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        VarInt(self.state.0 as i32).encode(out);
    }
}

impl BlockUpdate {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BLOCK_UPDATE;
}

/// `ClientboundAddTransientBlockPacket` (`ClientboundAddTransientBlockPacket`):
/// packed-long BlockPos + VarInt global block-state id, the same wire shape as
/// `BlockUpdate`. A falling block sends it to its trackers on landing
/// (`FallingBlockEntity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AddTransientBlock {
    pub pos: BlockPos,
    pub state: BlockState,
}

impl Encode for AddTransientBlock {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        VarInt(self.state.0 as i32).encode(out);
    }
}

impl AddTransientBlock {
    pub const ID: PacketId = mc_data::packets::play::clientbound::ADD_TRANSIENT_BLOCK;
}

/// One section-block change: 12-bit in-section position
/// (`SectionPos.sectionRelativePos`: x<<8 | z<<4 | y) + global state id.
/// Vanilla packs them into one VarLong: `state_id << 12 | pos`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionBlockChange {
    /// 0..=4095 packed in-section position.
    pub packed_pos: u16,
    pub state: BlockState,
}

impl SectionBlockChange {
    fn encode_entry(&self, out: &mut Vec<u8>) {
        VarLong((self.state.0 as i64) << 12 | (self.packed_pos as i64 & 0xfff)).encode(out);
    }
}

/// `ClientboundSectionBlocksUpdatePacket`: section pos as packed long
/// (`SectionPos.asLong`: 22 bits x | 20 bits y | 22 bits z) + VarInt count
/// + packed VarLong entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionBlocksUpdate {
    pub section_x: i32,
    pub section_y: i32,
    pub section_z: i32,
    pub changes: Vec<SectionBlockChange>,
}

impl Encode for SectionBlocksUpdate {
    fn encode(&self, out: &mut Vec<u8>) {
        section_pos_as_long(self.section_x, self.section_y, self.section_z).encode(out);
        VarInt(self.changes.len() as i32).encode(out);
        for c in &self.changes {
            c.encode_entry(out);
        }
    }
}

impl SectionBlocksUpdate {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SECTION_BLOCKS_UPDATE;
}

/// `ClientboundBlockChangedAckPacket`: VarInt sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockChangedAck {
    pub sequence: i32,
}

impl Encode for BlockChangedAck {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.sequence).encode(out);
    }
}

impl BlockChangedAck {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BLOCK_CHANGED_ACK;
}

/// `ClientboundBlockDestructionPacket`: VarInt breaker id + BlockPos + u8 stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockDestruction {
    pub id: i32,
    pub pos: BlockPos,
    pub progress: u8,
}

impl Encode for BlockDestruction {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.pos.encode(out);
        self.progress.encode(out);
    }
}

impl BlockDestruction {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BLOCK_DESTRUCTION;
}

/// `ClientboundBlockEventPacket`: BlockPos + u8 type + u8 data + block
/// registry VarInt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockEvent {
    pub pos: BlockPos,
    pub b0: u8,
    pub b1: u8,
    pub block: Block,
}

impl Encode for BlockEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        self.b0.encode(out);
        self.b1.encode(out);
        VarInt(self.block.0 as i32).encode(out);
    }
}

impl Decode<'_> for BlockEvent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(BlockEvent {
            pos: BlockPos::decode(r)?,
            b0: u8::decode(r)?,
            b1: u8::decode(r)?,
            block: Block(VarInt::decode(r)?.0 as u16),
        })
    }
}

impl BlockEvent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BLOCK_EVENT;
}

/// `ClientboundBlockEntityDataPacket`: BlockPos + block-entity-type
/// registry VarInt + trusted compound NBT.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockEntityData {
    pub pos: BlockPos,
    /// Registry entry id into `minecraft:block_entity_type`.
    pub entity_type: i32,
    pub tag: mc_nbt::Compound,
}

impl Encode for BlockEntityData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        VarInt(self.entity_type).encode(out);
        crate::nbt_helpers::write_compound(&self.tag, out);
    }
}

impl BlockEntityData {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BLOCK_ENTITY_DATA;
}

impl Decode<'_> for BlockEntityData {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(BlockEntityData {
            pos: BlockPos::decode(r)?,
            entity_type: VarInt::decode(r)?.0,
            tag: crate::nbt_helpers::read_compound(r)?,
        })
    }
}

/// `ClientboundLevelEventPacket`: int type + BlockPos + int data + bool global.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelEvent {
    pub event_type: i32,
    pub pos: BlockPos,
    pub data: i32,
    pub global_event: bool,
}

impl Encode for LevelEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        self.event_type.encode(out);
        self.pos.encode(out);
        self.data.encode(out);
        self.global_event.encode(out);
    }
}

impl LevelEvent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::LEVEL_EVENT;
}

// ---------------------------------------------------------------------------
// Explosions / sound / particles
// ---------------------------------------------------------------------------

/// One weighted block-particle entry (`WeightedList.streamCodec` =
/// VarInt-counted list of `Weighted(value, VarInt weight)`).
#[derive(Debug, Clone, PartialEq)]
pub struct WeightedExplosionParticle {
    pub particle: ParticleOptions,
    pub scaling: f32,
    pub speed: f32,
    pub weight: i32,
}

impl WeightedExplosionParticle {
    fn encode_entry(&self, out: &mut Vec<u8>) {
        self.particle.encode(out);
        self.scaling.encode(out);
        self.speed.encode(out);
        VarInt(self.weight).encode(out);
    }
}

/// `ClientboundExplodePacket` (26.4): full Vec3 center + float radius + int block
/// count + optional particle + optional `holder(SOUND_EVENT)` sound + weighted
/// block-particle list. (`playerKnockback` moved to [`AddEntityMotion`]; `playSound` removed.)
#[derive(Debug, Clone, PartialEq)]
pub struct Explode {
    pub center: Vec3,
    pub radius: f32,
    pub block_count: i32,
    pub particle: Option<ParticleOptions>,
    pub sound: Option<SoundEvent>,
    pub block_particles: Vec<WeightedExplosionParticle>,
}

impl Encode for Explode {
    fn encode(&self, out: &mut Vec<u8>) {
        self.center.encode(out);
        self.radius.encode(out);
        self.block_count.encode(out);
        match &self.particle {
            Some(p) => {
                true.encode(out);
                p.encode(out);
            }
            None => false.encode(out),
        }
        match &self.sound {
            Some(s) => {
                true.encode(out);
                s.encode(out);
            }
            None => false.encode(out),
        }
        VarInt(self.block_particles.len() as i32).encode(out);
        for p in &self.block_particles {
            p.encode_entry(out);
        }
    }
}

impl Explode {
    pub const ID: PacketId = mc_data::packets::play::clientbound::EXPLODE;
}

/// `ClientboundSoundPacket`: `holder(SOUND_EVENT)` + `SoundSource` ordinal
/// VarInt + fixed-point int coords (x*8) + volume/pitch floats + long seed.
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub sound: SoundEvent,
    /// `SoundSource` ordinal VarInt (0 master … 10 ui).
    pub source: i32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub volume: f32,
    pub pitch: f32,
    pub seed: i64,
}

impl Encode for Sound {
    fn encode(&self, out: &mut Vec<u8>) {
        self.sound.encode(out);
        write_enum(out, self.source);
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        self.volume.encode(out);
        self.pitch.encode(out);
        self.seed.encode(out);
    }
}

impl Sound {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SOUND;
}

impl Decode<'_> for Sound {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Sound {
            sound: SoundEvent::decode(r)?,
            source: VarInt::decode(r)?.0,
            x: i32::decode(r)?,
            y: i32::decode(r)?,
            z: i32::decode(r)?,
            volume: f32::decode(r)?,
            pitch: f32::decode(r)?,
            seed: i64::decode(r)?,
        })
    }
}

/// `ClientboundSoundEntityPacket`: sound + source ordinal + VarInt entity
/// + volume/pitch + seed.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundEntity {
    pub sound: SoundEvent,
    /// `SoundSource` ordinal VarInt.
    pub source: i32,
    pub entity_id: i32,
    pub volume: f32,
    pub pitch: f32,
    pub seed: i64,
}

impl Encode for SoundEntity {
    fn encode(&self, out: &mut Vec<u8>) {
        self.sound.encode(out);
        write_enum(out, self.source);
        VarInt(self.entity_id).encode(out);
        self.volume.encode(out);
        self.pitch.encode(out);
        self.seed.encode(out);
    }
}

impl SoundEntity {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SOUND_ENTITY;
}

impl Decode<'_> for SoundEntity {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SoundEntity {
            sound: SoundEvent::decode(r)?,
            source: VarInt::decode(r)?.0,
            entity_id: VarInt::decode(r)?.0,
            volume: f32::decode(r)?,
            pitch: f32::decode(r)?,
            seed: i64::decode(r)?,
        })
    }
}

/// `ClientboundStopSoundPacket`: flags byte (1 = source, 2 = sound name)
/// + optional `SoundSource` ordinal VarInt + optional sound Identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopSound {
    pub source: Option<i32>,
    pub name: Option<Identifier>,
}

impl Encode for StopSound {
    fn encode(&self, out: &mut Vec<u8>) {
        match (&self.source, &self.name) {
            (Some(s), Some(n)) => {
                3u8.encode(out);
                write_enum(out, *s);
                n.encode(out);
            }
            (Some(s), None) => {
                1u8.encode(out);
                write_enum(out, *s);
            }
            (None, Some(n)) => {
                2u8.encode(out);
                n.encode(out);
            }
            (None, None) => 0u8.encode(out),
        }
    }
}

impl StopSound {
    pub const ID: PacketId = mc_data::packets::play::clientbound::STOP_SOUND;
}

impl Decode<'_> for StopSound {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let flags = u8::decode(r)?;
        let source = if flags & 1 != 0 { Some(VarInt::decode(r)?.0) } else { None };
        let name = if flags & 2 != 0 { Some(Identifier::decode(r)?) } else { None };
        Ok(StopSound { source, name })
    }
}

/// `ClientboundLevelParticlesPacket.RandomizationType` ids
/// (`ClientboundLevelParticlesPacket$RandomizationType`, registered
/// in that order and read back through `ByIdMap.continuous(..., ZERO)`, so an
/// unknown id decodes as `DEFAULT`).
pub const PARTICLE_RANDOMIZATION_DEFAULT: i32 = 0;
pub const PARTICLE_RANDOMIZATION_ALTERNATIVE: i32 = 1;
pub const PARTICLE_RANDOMIZATION_ALTERNATIVE_WITH_SPEED: i32 = 2;

/// `ClientboundLevelParticlesPacket`: particle, override-limiter + always-show
/// bools, doubles xyz, per-axis spreads, per-axis max speeds, VarInt count and
/// the randomization type.
///
/// 26.3 moved the particle to the front, split the single `maxSpeed` float
/// into `xMaxSpeed`/`yMaxSpeed`/`zMaxSpeed`, changed `count` from `int` to a
/// VarInt and appended `RandomizationType`
/// (`ClientboundLevelParticlesPacket`).
#[derive(Debug, Clone, PartialEq)]
pub struct LevelParticles {
    pub override_limiter: bool,
    pub always_show: bool,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub x_dist: f32,
    pub y_dist: f32,
    pub z_dist: f32,
    pub x_max_speed: f32,
    pub y_max_speed: f32,
    pub z_max_speed: f32,
    pub count: i32,
    pub randomization: i32,
    pub particle: ParticleOptions,
}

impl LevelParticles {
    /// The 26.2-shaped send: one speed for every axis and the `DEFAULT`
    /// randomization type, which is exactly what vanilla's 11-argument
    /// constructor builds (`ClientboundLevelParticlesPacket`).
    pub fn uniform(
        particle: ParticleOptions,
        x: f64,
        y: f64,
        z: f64,
        dist: (f32, f32, f32),
        max_speed: f32,
        count: i32,
    ) -> Self {
        LevelParticles {
            override_limiter: false,
            always_show: false,
            x,
            y,
            z,
            x_dist: dist.0,
            y_dist: dist.1,
            z_dist: dist.2,
            x_max_speed: max_speed,
            y_max_speed: max_speed,
            z_max_speed: max_speed,
            count,
            randomization: PARTICLE_RANDOMIZATION_DEFAULT,
            particle,
        }
    }
}

impl Encode for LevelParticles {
    fn encode(&self, out: &mut Vec<u8>) {
        self.particle.encode(out);
        self.override_limiter.encode(out);
        self.always_show.encode(out);
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        self.x_dist.encode(out);
        self.y_dist.encode(out);
        self.z_dist.encode(out);
        self.x_max_speed.encode(out);
        self.y_max_speed.encode(out);
        self.z_max_speed.encode(out);
        VarInt(self.count).encode(out);
        VarInt(self.randomization).encode(out);
    }
}

impl LevelParticles {
    pub const ID: PacketId = mc_data::packets::play::clientbound::LEVEL_PARTICLES;
}

impl Decode<'_> for LevelParticles {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LevelParticles {
            particle: ParticleOptions::decode(r)?,
            override_limiter: bool::decode(r)?,
            always_show: bool::decode(r)?,
            x: f64::decode(r)?,
            y: f64::decode(r)?,
            z: f64::decode(r)?,
            x_dist: f32::decode(r)?,
            y_dist: f32::decode(r)?,
            z_dist: f32::decode(r)?,
            x_max_speed: f32::decode(r)?,
            y_max_speed: f32::decode(r)?,
            z_max_speed: f32::decode(r)?,
            count: VarInt::decode(r)?.0,
            randomization: VarInt::decode(r)?.0,
        })
    }
}

/// `ClientboundSetCameraPacket`: VarInt camera entity id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetCamera {
    pub camera_id: i32,
}

impl Encode for SetCamera {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.camera_id).encode(out);
    }
}

impl Decode<'_> for SetCamera {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetCamera { camera_id: VarInt::decode(r)?.0 })
    }
}

impl SetCamera {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_CAMERA;
}

// ---------------------------------------------------------------------------
// Containers
// ---------------------------------------------------------------------------

/// `ClientboundCooldownPacket`: cooldown-group Identifier + VarInt ticks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cooldown {
    pub group: Identifier,
    pub duration_ticks: i32,
}

impl Encode for Cooldown {
    fn encode(&self, out: &mut Vec<u8>) {
        self.group.encode(out);
        VarInt(self.duration_ticks).encode(out);
    }
}

impl Decode<'_> for Cooldown {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Cooldown { group: Identifier::decode(r)?, duration_ticks: VarInt::decode(r)?.0 })
    }
}

impl Cooldown {
    pub const ID: PacketId = mc_data::packets::play::clientbound::COOLDOWN;
}

/// `ClientboundOpenScreenPacket`: container id VarInt + menu-type registry
/// VarInt + trusted title component.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenScreen {
    pub container_id: i32,
    /// Registry entry id into `minecraft:menu`.
    pub menu_type: i32,
    pub title: Text,
}

impl Encode for OpenScreen {
    fn encode(&self, out: &mut Vec<u8>) {
        write_container_id(out, self.container_id);
        VarInt(self.menu_type).encode(out);
        self.title.encode(out);
    }
}

impl OpenScreen {
    pub const ID: PacketId = mc_data::packets::play::clientbound::OPEN_SCREEN;
}

/// `ClientboundMountScreenOpenPacket` (`ClientboundMountScreenOpenPacket`): the
/// container id, the mount's inventory column count (VarInt) and the mount's entity id (Int).
/// Opens the horse, llama and nautilus inventory screens (`ServerPlayer.openHorseInventory`,
/// `ServerPlayer.openNautilusInventory`); it carries no title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountScreenOpen {
    pub container_id: i32,
    pub inventory_columns: i32,
    pub entity_id: i32,
}

impl Encode for MountScreenOpen {
    fn encode(&self, out: &mut Vec<u8>) {
        write_container_id(out, self.container_id);
        VarInt(self.inventory_columns).encode(out);
        self.entity_id.encode(out);
    }
}

impl MountScreenOpen {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MOUNT_SCREEN_OPEN;
}

/// `ClientboundOpenBookPacket`: the `InteractionHand` VarInt enum
/// (`ClientboundOpenBookPacket`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenBook {
    /// `InteractionHand` ordinal: 0 main hand, 1 off hand.
    pub hand: i32,
}

impl Encode for OpenBook {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.hand).encode(out);
    }
}

impl Decode<'_> for OpenBook {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(OpenBook { hand: VarInt::decode(r)?.0 })
    }
}

impl OpenBook {
    pub const ID: PacketId = mc_data::packets::play::clientbound::OPEN_BOOK;
}

/// `SignTextSlot` ids (`SignTextSlot`):
/// `BACK(0)`, `FRONT(1)` — read back through `ByIdMap.continuous(..., ZERO)`,
/// so an unknown id decodes as `BACK`.
pub const SIGN_TEXT_SLOT_BACK: i32 = 0;
pub const SIGN_TEXT_SLOT_FRONT: i32 = 1;

/// `ClientboundOpenSignEditorPacket`: BlockPos + `SignTextSlot` VarInt
/// (`ClientboundOpenSignEditorPacket.STREAM_CODEC` = `BlockPos.STREAM_CODEC` +
/// `SignTextSlot.STREAM_CODEC`).
///
/// 26.3 replaced the `isFrontText` bool with the `SignTextSlot` enum on the
/// wire (`SignTextSlot`: `BACK(0)`, `FRONT(1)`), so the byte values
/// are unchanged — `FRONT` is still 1, as `true` was — but the field is now a
/// VarInt-mapped id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSignEditor {
    pub pos: BlockPos,
    pub slot: i32,
}

impl Encode for OpenSignEditor {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        VarInt(self.slot).encode(out);
    }
}

impl OpenSignEditor {
    pub const ID: PacketId = mc_data::packets::play::clientbound::OPEN_SIGN_EDITOR;
}

/// `ClientboundContainerSetContentPacket`: container id + state id VarInts +
/// VarInt-counted optional-stack list + carried optional stack.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSetContent {
    pub container_id: i32,
    pub state_id: i32,
    pub items: Vec<Slot>,
    pub carried: Slot,
}

impl Encode for ContainerSetContent {
    fn encode(&self, out: &mut Vec<u8>) {
        write_container_id(out, self.container_id);
        VarInt(self.state_id).encode(out);
        VarInt(self.items.len() as i32).encode(out);
        for item in &self.items {
            item.encode(out);
        }
        self.carried.encode(out);
    }
}

impl ContainerSetContent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CONTAINER_SET_CONTENT;
}

/// `ClientboundContainerSetSlotPacket`: container id + state id VarInts +
/// short slot + optional stack.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerSetSlot {
    pub container_id: i32,
    pub state_id: i32,
    pub slot: i16,
    pub stack: Slot,
}

impl Encode for ContainerSetSlot {
    fn encode(&self, out: &mut Vec<u8>) {
        write_container_id(out, self.container_id);
        VarInt(self.state_id).encode(out);
        self.slot.encode(out);
        self.stack.encode(out);
    }
}

impl ContainerSetSlot {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CONTAINER_SET_SLOT;
}

/// `ClientboundContainerSetDataPacket`: container id VarInt + short id +
/// short value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerSetData {
    pub container_id: i32,
    pub id: i16,
    pub value: i16,
}

impl Encode for ContainerSetData {
    fn encode(&self, out: &mut Vec<u8>) {
        write_container_id(out, self.container_id);
        self.id.encode(out);
        self.value.encode(out);
    }
}

impl ContainerSetData {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CONTAINER_SET_DATA;
}

/// `ClientboundContainerClosePacket`: container id VarInt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerClose {
    pub container_id: i32,
}

impl Encode for ContainerClose {
    fn encode(&self, out: &mut Vec<u8>) {
        write_container_id(out, self.container_id);
    }
}

impl ContainerClose {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CONTAINER_CLOSE;
}

/// `ClientboundSetCursorItemPacket`: single optional stack.
#[derive(Debug, Clone, PartialEq)]
pub struct SetCursorItem {
    pub contents: Slot,
}

impl Encode for SetCursorItem {
    fn encode(&self, out: &mut Vec<u8>) {
        self.contents.encode(out);
    }
}

impl SetCursorItem {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_CURSOR_ITEM;
}

/// `ClientboundSetPlayerInventoryPacket`: VarInt slot + optional stack.
#[derive(Debug, Clone, PartialEq)]
pub struct SetPlayerInventory {
    pub slot: i32,
    pub contents: Slot,
}

impl Encode for SetPlayerInventory {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.slot).encode(out);
        self.contents.encode(out);
    }
}

impl SetPlayerInventory {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_PLAYER_INVENTORY;
}

/// `ClientboundSetHeldSlotPacket`: VarInt selected hotbar slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetHeldSlot {
    pub slot: i32,
}

impl Encode for SetHeldSlot {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.slot).encode(out);
    }
}

impl SetHeldSlot {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_HELD_SLOT;
}

// ---------------------------------------------------------------------------
// Decode helpers shared with future serverbound work (kept crate-private)
// ---------------------------------------------------------------------------

/// Read a VarInt-counted list with vanilla's `readCount` limit semantics.
#[allow(dead_code)]
pub(crate) fn decode_counted<T>(
    r: &mut &[u8],
    max: usize,
    mut f: impl FnMut(&mut &[u8]) -> Result<T, DecodeError>,
) -> Result<Vec<T>, DecodeError> {
    let n = VarInt::decode(r)?.0;
    if n < 0 {
        return Err(DecodeError::Other("negative element count".into()));
    }
    if n as usize > max {
        return Err(DecodeError::TooManyElements(n as usize, max));
    }
    let mut out = Vec::with_capacity((n as usize).min(r.len()));
    for _ in 0..n {
        out.push(f(r)?);
    }
    Ok(out)
}

/// Read a length-prefixed UTF-8 string with a char-count budget.
#[allow(dead_code)]
pub(crate) fn decode_string(r: &mut &[u8], max_chars: usize) -> Result<String, DecodeError> {
    read_utf8(r, max_chars)
}

// ---------------------------------------------------------------------------
// Client-side decoders (fake clients / test harnesses)
// ---------------------------------------------------------------------------
// The server only ever *encodes* clientbound packets; these `Decode` impls
// are exact mirrors of the `Encode` bodies above so in-process test clients
// (`beichen-testkit`) read the real wire format.

impl Decode<'_> for GlobalPos {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(GlobalPos { dimension: Identifier::decode(r)?, pos: BlockPos::decode(r)? })
    }
}

impl Decode<'_> for RespawnData {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(RespawnData { global_pos: GlobalPos::decode(r)?, yaw: f32::decode(r)?, pitch: f32::decode(r)? })
    }
}

impl Decode<'_> for CommonPlayerSpawnInfo {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let dimension_type = VarInt::decode(r)?.0;
        let dimension = Identifier::decode(r)?;
        let game_type = GameType(VarInt::decode(r)?.0);
        let prev = VarInt::decode(r)?.0;
        let is_flat = bool::decode(r)?;
        let last_death_location = Option::<GlobalPos>::decode(r)?;
        let portal_cooldown = VarInt::decode(r)?.0;
        let sea_level = VarInt::decode(r)?.0;
        Ok(CommonPlayerSpawnInfo {
            dimension_type,
            dimension,
            game_type,
            previous_game_type: (prev > 0).then_some(GameType(prev - 1)),
            is_flat,
            last_death_location,
            portal_cooldown,
            sea_level,
        })
    }
}

impl Decode<'_> for Login {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let player_id = i32::decode(r)?;
        let hardcore = bool::decode(r)?;
        let levels = decode_counted(r, usize::MAX, |r| Identifier::decode(r))?;
        let max_players = VarInt::decode(r)?.0;
        let chunk_radius = VarInt::decode(r)?.0;
        let simulation_distance = VarInt::decode(r)?.0;
        let reduced_debug_info = bool::decode(r)?;
        let show_death_screen = bool::decode(r)?;
        let do_limited_crafting = bool::decode(r)?;
        let common = CommonPlayerSpawnInfo::decode(r)?;
        let online_mode = bool::decode(r)?;
        let enforces_secure_chat = bool::decode(r)?;
        Ok(Login {
            player_id,
            hardcore,
            levels,
            max_players,
            chunk_radius,
            simulation_distance,
            reduced_debug_info,
            show_death_screen,
            do_limited_crafting,
            common,
            online_mode,
            enforces_secure_chat,
        })
    }
}

impl Decode<'_> for Disconnect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Disconnect { reason: Text::decode(r)? })
    }
}

impl Decode<'_> for KeepAlive {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(KeepAlive { id: i64::decode(r)? })
    }
}

impl Decode<'_> for Ping {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Ping { id: i32::decode(r)? })
    }
}

impl Decode<'_> for ChunkBatchFinished {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ChunkBatchFinished { batch_size: VarInt::decode(r)?.0 })
    }
}

impl Decode<'_> for PositionMoveRotation {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PositionMoveRotation {
            pos: Vec3::decode(r)?,
            delta: Vec3::decode(r)?,
            y_rot: f32::decode(r)?,
            x_rot: f32::decode(r)?,
        })
    }
}

impl Decode<'_> for Relatives {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        // `ByteBufCodecs.INT`: a plain 4-byte int (`ByteBufCodecs`).
        // Reading it as a VarInt consumed one zero byte of the 0b1_1000 payload
        // and left the rest in the buffer, so every teleport decoded as mask 0.
        Ok(Relatives(i32::decode(r)?))
    }
}

impl Decode<'_> for TeleportEntity {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(TeleportEntity {
            id: VarInt::decode(r)?.0,
            change: PositionMoveRotation::decode(r)?,
            relatives: Relatives::decode(r)?,
            on_ground: bool::decode(r)?,
        })
    }
}

impl Decode<'_> for PlayerPosition {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PlayerPosition {
            teleport_id: VarInt::decode(r)?.0,
            change: PositionMoveRotation::decode(r)?,
            relatives: Relatives::decode(r)?,
        })
    }
}

impl Decode<'_> for GameEvent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(GameEvent { event: u8::decode(r)?, param: f32::decode(r)? })
    }
}

impl Decode<'_> for SetDefaultSpawnPosition {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetDefaultSpawnPosition { respawn: RespawnData::decode(r)? })
    }
}

/// `readProfileProperty` — one `PlayerInfoUpdate`/login property triple.
fn decode_profile_property(r: &mut &[u8]) -> Result<ProfileProperty, DecodeError> {
    Ok(ProfileProperty {
        name: read_utf8(r, 64)?,
        value: read_utf8(r, 32767)?,
        signature: if bool::decode(r)? { Some(read_utf8(r, 1024)?) } else { None },
    })
}

/// `RemoteChatSession.Data` decoder used by [`PlayerInfoEntry`].
fn decode_chat_session(r: &mut &[u8]) -> Result<ChatSession, DecodeError> {
    let session_id = Uuid::decode(r)?;
    let expires_at_millis = i64::decode(r)?;
    let public_key = crate::types::read_byte_array(r, 512)?.to_vec();
    let key_signature = crate::types::read_byte_array(r, 4096)?.to_vec();
    Ok(ChatSession { session_id, expires_at_millis, public_key, key_signature })
}

impl PlayerInfoEntry {
    /// Per-entry fields present only for the flagged actions, in
    /// action-ordinal order (mirror of `encode_with`).
    fn decode_with(
        r: &mut &[u8],
        actions: &[PlayerInfoAction],
    ) -> Result<Self, DecodeError> {
        let mut e = PlayerInfoEntry {
            profile_id: Uuid::decode(r)?,
            profile: None,
            chat_session: None,
            game_mode: None,
            listed: None,
            latency: None,
            display_name: None,
            list_order: None,
            show_hat: None,
        };
        for a in actions {
            match a {
                PlayerInfoAction::AddPlayer => {
                    let name = read_utf8(r, 16)?;
                    let count = VarInt::decode(r)?.0.clamp(0, MAX_PROFILE_PROPERTIES as i32);
                    let mut properties = Vec::with_capacity(count as usize);
                    for _ in 0..count {
                        properties.push(decode_profile_property(r)?);
                    }
                    e.profile = Some(GameProfile { uuid: e.profile_id, name, properties });
                }
                PlayerInfoAction::InitializeChat => {
                    e.chat_session = if bool::decode(r)? { Some(decode_chat_session(r)?) } else { None };
                }
                PlayerInfoAction::UpdateGameMode => {
                    e.game_mode = Some(GameType(VarInt::decode(r)?.0));
                }
                PlayerInfoAction::UpdateListed => {
                    e.listed = Some(bool::decode(r)?);
                }
                PlayerInfoAction::UpdateLatency => {
                    e.latency = Some(VarInt::decode(r)?.0);
                }
                PlayerInfoAction::UpdateDisplayName => {
                    e.display_name = Some(Option::<Text>::decode(r)?);
                }
                PlayerInfoAction::UpdateListOrder => {
                    e.list_order = Some(VarInt::decode(r)?.0);
                }
                PlayerInfoAction::UpdateHat => {
                    e.show_hat = Some(bool::decode(r)?);
                }
            }
        }
        Ok(e)
    }
}

impl Decode<'_> for PlayerInfoUpdate {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let mask = read_fixed_bitset(r, 8)?;
        let mut actions = Vec::new();
        for ord in 0..8 {
            if mask.get(ord) {
                actions.push(match ord {
                    0 => PlayerInfoAction::AddPlayer,
                    1 => PlayerInfoAction::InitializeChat,
                    2 => PlayerInfoAction::UpdateGameMode,
                    3 => PlayerInfoAction::UpdateListed,
                    4 => PlayerInfoAction::UpdateLatency,
                    5 => PlayerInfoAction::UpdateDisplayName,
                    6 => PlayerInfoAction::UpdateListOrder,
                    _ => PlayerInfoAction::UpdateHat,
                });
            }
        }
        let entries = decode_counted(r, usize::MAX, |r| PlayerInfoEntry::decode_with(r, &actions))?;
        Ok(PlayerInfoUpdate { actions, entries })
    }
}

impl Decode<'_> for PlayerInfoRemove {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(PlayerInfoRemove {
            profile_ids: decode_counted(r, usize::MAX, |r| Uuid::decode(r))?,
        })
    }
}

impl Decode<'_> for AddEntity {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(AddEntity {
            id: VarInt::decode(r)?.0,
            uuid: Uuid::decode(r)?,
            entity_type: VarInt::decode(r)?.0,
            x: f64::decode(r)?,
            y: f64::decode(r)?,
            z: f64::decode(r)?,
            movement: LpVec3::decode(r)?.0,
            x_rot: Angle::decode(r)?,
            y_rot: Angle::decode(r)?,
            y_head_rot: Angle::decode(r)?,
            data: VarInt::decode(r)?.0,
        })
    }
}

impl Decode<'_> for EntityPositionSync {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(EntityPositionSync {
            id: VarInt::decode(r)?.0,
            position: PositionPath::decode(r)?,
            y_rot: f32::decode(r)?,
            x_rot: f32::decode(r)?,
            y_head_rot: f32::decode(r)?,
            on_ground: bool::decode(r)?,
        })
    }
}

impl Decode<'_> for MoveEntityPos {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let entity_id = VarInt::decode(r)?.0;
        let properties = VarInt::decode(r)?.0;
        Ok(MoveEntityPos {
            entity_id,
            delta: VecDelta::decode_with_steps(r, unpack_step_count(properties))?,
            on_ground: unpack_on_ground(properties),
        })
    }
}

impl Decode<'_> for MoveEntityPosRot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let entity_id = VarInt::decode(r)?.0;
        let properties = VarInt::decode(r)?.0;
        let delta = VecDelta::decode_with_steps(r, unpack_step_count(properties))?;
        Ok(MoveEntityPosRot {
            entity_id,
            delta,
            y_rot: Angle::decode(r)?,
            x_rot: Angle::decode(r)?,
            on_ground: unpack_on_ground(properties),
        })
    }
}

impl Decode<'_> for MoveEntityRot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(MoveEntityRot {
            entity_id: VarInt::decode(r)?.0,
            on_ground: bool::decode(r)?,
            y_rot: Angle::decode(r)?,
            x_rot: Angle::decode(r)?,
        })
    }
}

impl Decode<'_> for RotateHead {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(RotateHead { entity_id: VarInt::decode(r)?.0, y_head_rot: Angle::decode(r)? })
    }
}

impl Decode<'_> for SetEntityMotion {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetEntityMotion { id: VarInt::decode(r)?.0, movement: LpVec3::decode(r)?.0 })
    }
}

impl Decode<'_> for SetEntityData {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetEntityData { id: VarInt::decode(r)?.0, items: decode_packed(r)? })
    }
}

impl Decode<'_> for RemoveEntities {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(RemoveEntities { entity_ids: read_var_int_array(r, usize::MAX)? })
    }
}

impl Decode<'_> for EntityEvent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(EntityEvent { entity_id: i32::decode(r)?, event_id: u8::decode(r)? })
    }
}

impl Decode<'_> for TakeItemEntity {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(TakeItemEntity {
            item_id: VarInt::decode(r)?.0,
            player_id: VarInt::decode(r)?.0,
            amount: VarInt::decode(r)?.0,
        })
    }
}

impl Decode<'_> for UpdateMobEffect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let entity_id = VarInt::decode(r)?.0;
        let effect = VarInt::decode(r)?.0;
        let amplifier = VarInt::decode(r)?.0;
        let duration_ticks = VarInt::decode(r)?.0;
        let flags = u8::decode(r)?;
        Ok(UpdateMobEffect {
            entity_id,
            effect,
            amplifier,
            duration_ticks,
            ambient: flags & 1 != 0,
            visible: flags & 2 != 0,
            show_icon: flags & 4 != 0,
            blend: flags & 8 != 0,
        })
    }
}

impl Decode<'_> for RemoveMobEffect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(RemoveMobEffect { entity_id: VarInt::decode(r)?.0, effect: VarInt::decode(r)?.0 })
    }
}

impl Decode<'_> for SetHealth {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetHealth { health: f32::decode(r)?, food: VarInt::decode(r)?.0, saturation: f32::decode(r)? })
    }
}

impl Decode<'_> for BlockUpdate {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(BlockUpdate { pos: BlockPos::decode(r)?, state: BlockState(VarInt::decode(r)?.0.max(0) as u16) })
    }
}

impl Decode<'_> for AddTransientBlock {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(AddTransientBlock { pos: BlockPos::decode(r)?, state: BlockState(VarInt::decode(r)?.0.max(0) as u16) })
    }
}

impl Decode<'_> for SectionBlocksUpdate {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let packed = i64::decode(r)? as u64;
        let (section_x, section_y, section_z) = section_pos_from_long(packed);
        let n = VarInt::decode(r)?.0.max(0) as usize;
        let mut changes = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            let v = VarLong::decode(r)?.0;
            changes.push(SectionBlockChange {
                packed_pos: (v & 0xfff) as u16,
                state: BlockState((v >> 12).max(0) as u16),
            });
        }
        Ok(SectionBlocksUpdate { section_x, section_y, section_z, changes })
    }
}

impl Decode<'_> for BlockChangedAck {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(BlockChangedAck { sequence: VarInt::decode(r)?.0 })
    }
}

/// `FriendlyByteBuf.readContainerId` — VarInt (26.1).
fn read_container_id(r: &mut &[u8]) -> Result<i32, DecodeError> {
    Ok(VarInt::decode(r)?.0)
}

impl Decode<'_> for ContainerSetContent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let container_id = read_container_id(r)?;
        let state_id = VarInt::decode(r)?.0;
        let items = decode_counted(r, usize::MAX, |r| Slot::decode(r))?;
        let carried = Slot::decode(r)?;
        Ok(ContainerSetContent { container_id, state_id, items, carried })
    }
}

impl Decode<'_> for ContainerSetSlot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ContainerSetSlot {
            container_id: read_container_id(r)?,
            state_id: VarInt::decode(r)?.0,
            slot: i16::decode(r)?,
            stack: Slot::decode(r)?,
        })
    }
}

impl Decode<'_> for SetCursorItem {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetCursorItem { contents: Slot::decode(r)? })
    }
}

impl Decode<'_> for SetPlayerInventory {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetPlayerInventory { slot: VarInt::decode(r)?.0, contents: Slot::decode(r)? })
    }
}

impl Decode<'_> for SetHeldSlot {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetHeldSlot { slot: VarInt::decode(r)?.0 })
    }
}

impl Decode<'_> for OpenScreen {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(OpenScreen {
            container_id: read_container_id(r)?,
            menu_type: VarInt::decode(r)?.0,
            title: Text::decode_wire(r)?,
        })
    }
}

impl Decode<'_> for MountScreenOpen {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(MountScreenOpen {
            container_id: read_container_id(r)?,
            inventory_columns: VarInt::decode(r)?.0,
            entity_id: i32::decode(r)?,
        })
    }
}

impl Decode<'_> for OpenSignEditor {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(OpenSignEditor {
            pos: BlockPos::decode(r)?,
            slot: VarInt::decode(r)?.0,
        })
    }
}

impl Decode<'_> for ContainerSetData {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ContainerSetData {
            container_id: read_container_id(r)?,
            id: i16::decode(r)?,
            value: i16::decode(r)?,
        })
    }
}

impl Decode<'_> for ContainerClose {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ContainerClose { container_id: read_container_id(r)? })
    }
}

impl Decode<'_> for SetExperience {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetExperience {
            progress: f32::decode(r)?,
            level: VarInt::decode(r)?.0,
            total: VarInt::decode(r)?.0,
        })
    }
}

impl Decode<'_> for LevelEvent {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LevelEvent {
            event_type: i32::decode(r)?,
            pos: BlockPos::decode(r)?,
            data: i32::decode(r)?,
            global_event: bool::decode(r)?,
        })
    }
}

// ---------------------------------------------------------------------------
// ClientboundMerchantOffers
// ---------------------------------------------------------------------------

/// `ClientboundMerchantOffersPacket` (`ClientboundMerchantOffersPacket`):
/// container id, the trader's offer list, profession level/XP and the
/// progress-bar / restock flags.
#[derive(Debug, Clone, PartialEq)]
pub struct MerchantOffers {
    pub container_id: i32,
    pub offers: crate::item::MerchantOffers,
    pub villager_level: i32,
    pub villager_xp: i32,
    pub show_progress: bool,
    pub can_restock: bool,
}

impl MerchantOffers {
    pub const ID: PacketId = mc_data::packets::play::clientbound::MERCHANT_OFFERS;
}

impl Encode for MerchantOffers {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.container_id).encode(out);
        self.offers.encode(out);
        VarInt(self.villager_level).encode(out);
        VarInt(self.villager_xp).encode(out);
        out.push(self.show_progress as u8);
        out.push(self.can_restock as u8);
    }
}

impl Decode<'_> for MerchantOffers {
    /// Inverse of the `Encode` above (`ClientboundMerchantOffersPacket.write`).
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(MerchantOffers {
            container_id: VarInt::decode(r)?.0,
            offers: crate::item::MerchantOffers::decode(r)?,
            villager_level: VarInt::decode(r)?.0,
            villager_xp: VarInt::decode(r)?.0,
            show_progress: u8::decode(r)? != 0,
            can_restock: u8::decode(r)? != 0,
        })
    }
}


#[cfg(test)]
mod merchant_wire_tests {
    use super::*;
    use crate::item::{self, DataComponentExactPredicate, DataComponentPatch, ItemCost, ItemStack};
    use crate::types::VarInt;
    use mc_data::item::Item;

    /// Build the one-offer packet the villager smoke summons.
    fn paper_emerald_packet() -> MerchantOffers {
        MerchantOffers {
            container_id: 1,
            offers: item::MerchantOffers(vec![item::MerchantOffer {
                base_cost_a: ItemCost {
                    item: Item(32),
                    count: 24,
                    components: DataComponentExactPredicate::default(),
                },
                cost_b: None,
                result: ItemStack {
                    item: Item(359),
                    count: 1,
                    patch: DataComponentPatch::default(),
                },
                uses: 0,
                max_uses: 12,
                reward_exp: true,
                special_price_diff: 0,
                demand: 0,
                price_multiplier: 0.05,
                xp: 7,
            }]),
            villager_level: 1,
            villager_xp: 0,
            show_progress: true,
            can_restock: true,
        }
    }

    /// The exact bytes for the smoke's librarian (packet-id varint
    /// 0x42 included), derived field by field from the vanilla codecs
    /// and cross-checked against the minecraft-data protodef layout the
    /// live smoke's decoder uses. Layout per
    /// `ClientboundMerchantOffersPacket.write`:
    /// 42 | VarInt containerId | VarInt offerCount | MerchantOffer |
    /// VarInt level | VarInt xp | bool showProgress | bool canRestock.
    ///
    /// MerchantOffer.writeToStream: ItemCost(paper,24) =
    /// VarInt 32 | VarInt 24 | VarInt 0 (empty predicate);
    /// ItemStack(emerald) = VarInt 1 | VarInt 359 | patch
    /// (VarInt 0 | VarInt 0); optional costB = 0x00; exhausted
    /// bool = 0x00; VarInt uses 0; VarInt maxUses 12; VarInt xp 7;
    /// VarInt specialPriceDiff 0; f32 0.05; VarInt demand 0.
    #[test]
    fn merchant_offers_matches_oracle_bytes() {
        let packet = paper_emerald_packet();
        let mut frame = Vec::new();
        VarInt(0x42).encode(&mut frame);
        packet.encode(&mut frame);
        let hex = frame.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // Expected bytes, derived field by field above:
        // 42 01            packet id, containerId 1
        // 01               offer count 1
        // 20 18 00         ItemCost: paper(32), count 24, 0 components
        // 01 096f 01 00 00 00 00 ... see below for the emerald stack:
        //   count 1, item 359 (0x167), then DataComponentPatch:
        //   VarInt 0 added, VarInt 0 removed
        // Hand-derived from the codecs:
        //   42 01 01              packet id, containerId 1, 1 offer
        //   20 18 00              ItemCost: paper(32), count 24, 0 components
        //   01 e7 02              ItemStack: count 1, emerald(359)
        //   00 00                 patch: 0 added, 0 removed
        //   00                    costB: absent
        //   00 00 0c 07 00        exhausted=0, uses=0, maxUses=12, xp=7, specialPriceDiff=0
        //   3d 4c cc cd           f32 0.05 (big-endian)
        //   00                    demand 0
        //   01 00 01 01           level 1, xp 0, showProgress, canRestock
        // Hand-derived from the vanilla codecs (ints are `writeInt`,
        // big-endian 4 bytes — `MerchantOffer.writeToStream`,
        // MerchantOffer):
        //   42 01 01              packet id, containerId 1, 1 offer
        //   20 18 00              ItemCost: paper(32), count 24, 0 components
        //   01 e7 02              ItemStack: count 1, emerald(359)
        //   00 00                 patch: 0 added, 0 removed
        //   00                    costB: absent
        //   00                    exhausted=false
        //   00 00 00 00           uses i32
        //   00 00 00 0c           maxUses i32
        //   00 00 00 07           xp i32
        //   00 00 00 00           specialPriceDiff i32
        //   3d 4c cc cd           f32 0.05 big-endian
        //   00 00 00 00           demand i32
        //   01 00 01 01           level 1, xp 0, showProgress, canRestock
        let expected = vec![
            0x42, 0x01, 0x01, 0x20, 0x18, 0x00, 0x01, 0xe7, 0x02, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x07, 0x00,
            0x00, 0x00, 0x00, 0x3d, 0x4c, 0xcc, 0xcd, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00,
            0x01, 0x01,
        ];
        assert_eq!(frame, expected, "merchant offers wire bytes (got {hex})");
    }

    /// Round-trip: the offer list decodes back into the same
    /// offers (`item::MerchantOffers` carries the `Decode` impl).
    #[test]
    fn merchant_offers_round_trips() {
        let packet = paper_emerald_packet();
        let mut body = Vec::new();
        packet.offers.encode(&mut body);
        let mut rest: &[u8] = &body;
        let decoded = item::MerchantOffers::decode(&mut rest).expect("self decode");
        assert_eq!(decoded, packet.offers);
        assert!(rest.is_empty(), "no trailing bytes");
    }
}

#[cfg(test)]
mod tests {
    use super::{unpack_on_ground, unpack_step_count};

    /// `ClientboundMoveEntityPacket.unpackStepCount` is `properties >>> 1`: the
    /// packed sign bit is not copied into the step count.
    #[test]
    fn unpack_step_count_is_a_logical_shift() {
        let packed = 0x8000_0002u32 as i32;
        assert_eq!(unpack_step_count(packed), 0x4000_0001);
        assert!(!unpack_on_ground(packed));
    }

    #[test]
    fn the_on_ground_bit_does_not_change_the_step_count() {
        let packed = 0x8000_0003u32 as i32;
        assert!(unpack_on_ground(packed));
        assert_eq!(unpack_step_count(packed), 0x4000_0001);
    }
}
