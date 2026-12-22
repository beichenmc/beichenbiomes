//! Play-state serverbound packets (protocol 776).
//!
//! Ports `net.minecraft.network.protocol.game.Serverbound*Packet` plus the
//! `common`/`cookie`/`ping` serverbound packets that reach `ServerGamePacket
//! Listener` (vanilla 26.1.2, `vanilla-reference`).
//! Every listed packet decodes; packets not in `packets.json`'s serverbound
//! play table fall through to [`ServerboundPlay::Other`] with the vanilla
//! resource name so callers can still log/ignore them.

use uuid::Uuid;

use mc_data::math::{BlockPos, Vec3};
use crate::item::{HashedStack, Slot};
use crate::types::{
    read_byte_array, read_count, read_enum, read_fixed_bitset, read_utf8, write_fixed_bitset, write_utf8,
    BitSet, BlockHitResult, EnumOutOfBounds, Identifier, Instant, LpVec3, VarInt, VarLong,
};
use crate::{take, Decode, DecodeError, Encode, PacketId, MAX_INITIAL_LIST_CAPACITY};

// ---------------------------------------------------------------------------
// Packet structs
// ---------------------------------------------------------------------------

/// `ServerboundAcceptTeleportationPacket` — `VarInt id | double x, y, z |
/// float yRot | float xRot`.
///
/// 26.3 has the client echo the position and rotation it ended up at, so the
/// server can compare them against the teleport it sent
/// (`ServerboundAcceptTeleportationPacket`;
/// `ServerGamePacketListenerImpl.handleAcceptTeleportPacket` uses them for the
/// rubber-band check).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AcceptTeleportation {
    pub id: i32,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub y_rot: f32,
    pub x_rot: f32,
}
impl AcceptTeleportation {
    pub const ID: PacketId = mc_data::packets::play::serverbound::ACCEPT_TELEPORTATION;
}
impl<'a> Decode<'a> for AcceptTeleportation {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(AcceptTeleportation {
            id: VarInt::decode(r)?.0,
            x: f64::decode(r)?,
            y: f64::decode(r)?,
            z: f64::decode(r)?,
            y_rot: f32::decode(r)?,
            x_rot: f32::decode(r)?,
        })
    }
}

/// `ServerboundResourcePackPacket` (common state codec) — `uuid id |
/// VarInt action` (`common/ServerboundResourcePackPacket`); the
/// play-state registration is `minecraft:resource_pack`. `action` ordinals
/// are `configuration::resource_pack_action`
/// (`ServerboundResourcePackPacket`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResourcePack {
    pub id: Uuid,
    /// `Action` ordinal (0 SUCCESSFULLY_LOADED, 1 DECLINED, 2 FAILED_DOWNLOAD,
    /// 3 ACCEPTED, 4 DOWNLOADED, 5 INVALID_URL, 6 FAILED_RELOAD, 7 DISCARDED).
    pub action: i32,
}
impl ResourcePack {
    pub const ID: PacketId = mc_data::packets::play::serverbound::RESOURCE_PACK;
}
impl<'a> Decode<'a> for ResourcePack {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ResourcePack { id: Uuid::decode(r)?, action: read_enum(r, "ResourcePack.Action", 8, EnumOutOfBounds::Throw)? })
    }
}
impl Encode for ResourcePack {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        VarInt(self.action).encode(out);
    }
}


/// `ServerboundAttackPacket` — `VarInt entityId` (26.1 split; previously part
/// of `interact`). (game/ServerboundAttackPacket)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attack {
    pub entity_id: i32,
}
impl Attack {
    pub const ID: PacketId = mc_data::packets::play::serverbound::ATTACK;
}
impl<'a> Decode<'a> for Attack {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Attack { entity_id: VarInt::decode(r)?.0 })
    }
}

/// `ServerboundBlockEntityTagQueryPacket` — `VarInt transactionId | BlockPos`.
/// (game/ServerboundBlockEntityTagQueryPacket)
#[derive(Debug, Clone, PartialEq)]
pub struct BlockEntityTagQuery {
    pub transaction_id: i32,
    pub pos: BlockPos,
}
impl BlockEntityTagQuery {
    pub const ID: PacketId = mc_data::packets::play::serverbound::BLOCK_ENTITY_TAG_QUERY;
}
impl<'a> Decode<'a> for BlockEntityTagQuery {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(BlockEntityTagQuery { transaction_id: VarInt::decode(r)?.0, pos: BlockPos::decode(r)? })
    }
}

/// `ServerboundSelectBundleItemPacket` — `VarInt slotId | VarInt
/// selectedItemIndex` (`GamePacketTypes.SERVERBOUND_BUNDLE_ITEM_SELECTED`).
/// `selectedItemIndex == -1` = deselect. (game/ServerboundSelectBundleItem
/// Packet)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleItemSelected {
    pub slot_id: i32,
    /// `-1` = no selection (vanilla accepts only `>= -1`; `< -1` throws).
    pub selected_item_index: i32,
}
impl BundleItemSelected {
    pub const ID: PacketId = mc_data::packets::play::serverbound::BUNDLE_ITEM_SELECTED;
}
impl<'a> Decode<'a> for BundleItemSelected {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let slot_id = VarInt::decode(r)?.0;
        let selected_item_index = VarInt::decode(r)?.0;
        if selected_item_index < -1 {
            return Err(DecodeError::Other(format!("invalid selectedItemIndex {selected_item_index}")));
        }
        Ok(BundleItemSelected { slot_id, selected_item_index })
    }
}

/// `ServerboundChangeDifficultyPacket` — `VarInt difficulty`
/// (world.Difficulty: 0 PEACEFUL,1 EASY,2 NORMAL,3 HARD).
/// (game/ServerboundChangeDifficultyPacket)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeDifficulty {
    pub difficulty: i32,
}
impl ChangeDifficulty {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHANGE_DIFFICULTY;
}
impl<'a> Decode<'a> for ChangeDifficulty {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ChangeDifficulty { difficulty: read_enum(r, "Difficulty", 4, EnumOutOfBounds::Wrap)? })
    }
}

/// `ServerboundChangeGameModePacket` — `VarInt gameType`
/// (world.level.GameType: 0 SURVIVAL,1 CREATIVE,2 ADVENTURE,3 SPECTATOR).
/// (game/ServerboundChangeGameModePacket)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeGameMode {
    /// `GameType` ordinal (idMapper): 0 survival, 1 creative, 2 adventure,
    /// 3 spectator.
    pub game_type: i32,
}
impl ChangeGameMode {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHANGE_GAME_MODE;
}
impl<'a> Decode<'a> for ChangeGameMode {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ChangeGameMode { game_type: read_enum(r, "GameType", 4, EnumOutOfBounds::Zero)? })
    }
}

/// `ServerboundChatPacket` — `utf8(256) message | Instant | i64 salt |
/// nullable(MessageSignature 256B) | LastSeenMessages.Update`.
/// (game/ServerboundChatPacket + chat/MessageSignature +
/// chat/LastSeenMessages:Update = VarInt offset | fixedBitSet(20) | i8
/// checksum.)
#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    pub message: String,
    pub time_stamp: Instant,
    pub salt: i64,
    /// `MessageSignature` = 256-byte raw signature, `None` = unsigned.
    pub signature: Option<Vec<u8>>,
    /// `LastSeenMessages.Update`.
    pub last_seen_offset: i32,
    /// 20-bit `BitSet` of acknowledged message ids.
    pub last_seen_acknowledged: BitSet,
    /// `0` = checksum ignored.
    pub last_seen_checksum: i8,
}
impl Chat {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHAT;
}
impl<'a> Decode<'a> for Chat {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Chat {
            message: read_utf8(r, 256)?,
            time_stamp: Instant::decode(r)?,
            salt: i64::decode(r)?,
            signature: if bool::decode(r)? { Some(take(r, 256)?.to_vec()) } else { None },
            last_seen_offset: VarInt::decode(r)?.0,
            last_seen_acknowledged: read_fixed_bitset(r, 20)?,
            last_seen_checksum: i8::decode(r)?,
        })
    }
}

/// `ServerboundChatCommandPacket` — `utf8 command` (unsigned command; the
/// signed variant is `ChatCommandSigned`).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatCommand {
    pub command: String,
}
impl ChatCommand {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHAT_COMMAND;
}
impl<'a> Decode<'a> for ChatCommand {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ChatCommand { command: read_utf8(r, 32767)? })
    }
}

/// `ArgumentSignatures.Entry` — `utf8(16) name | MessageSignature(256B)`.
/// (commands/arguments/ArgumentSignatures)
#[derive(Debug, Clone, PartialEq)]
pub struct ArgumentSignature {
    pub name: String,
    /// `MessageSignature` = 256 raw bytes.
    pub signature: Vec<u8>,
}
impl<'a> Decode<'a> for ArgumentSignature {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ArgumentSignature {
            name: read_utf8(r, 16)?,
            signature: take(r, 256)?.to_vec(),
        })
    }
}

/// `ServerboundChatCommandSignedPacket` — `utf8 command | Instant | i64 salt
/// | ArgumentSignatures(list<=8) | LastSeenMessages.Update`.
/// (game/ServerboundChatCommandSignedPacket)
#[derive(Debug, Clone, PartialEq)]
pub struct ChatCommandSigned {
    pub command: String,
    pub time_stamp: Instant,
    pub salt: i64,
    /// Signed `argument.name -> signature` pairs.
    pub argument_signatures: Vec<ArgumentSignature>,
    /// `LastSeenMessages.Update` tail.
    pub last_seen_offset: i32,
    pub last_seen_acknowledged: BitSet,
    pub last_seen_checksum: i8,
}
impl ChatCommandSigned {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHAT_COMMAND_SIGNED;
}
impl<'a> Decode<'a> for ChatCommandSigned {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let command = read_utf8(r, 32767)?;
        let time_stamp = Instant::decode(r)?;
        let salt = i64::decode(r)?;
        // ByteBufCodecs.list(8) on ArgumentSignatures.
        let n = read_count(r, 8)?;
        let mut argument_signatures = Vec::with_capacity(n.min(r.len() / 257));
        for _ in 0..n {
            argument_signatures.push(ArgumentSignature::decode(r)?);
        }
        let last_seen_offset = VarInt::decode(r)?.0;
        let last_seen_acknowledged = read_fixed_bitset(r, 20)?;
        let last_seen_checksum = i8::decode(r)?;
        Ok(ChatCommandSigned {
            command,
            time_stamp,
            salt,
            argument_signatures,
            last_seen_offset,
            last_seen_acknowledged,
            last_seen_checksum,
        })
    }
}

/// `ServerboundChatAckPacket` — `VarInt offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChatAck {
    pub offset: i32,
}
impl ChatAck {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHAT_ACK;
}
impl<'a> Decode<'a> for ChatAck {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ChatAck { offset: VarInt::decode(r)?.0 })
    }
}

/// `ServerboundChatSessionUpdatePacket` — `RemoteChatSession.Data` =
/// `uuid sessionId | ProfilePublicKey.Data`.
/// `ProfilePublicKey.Data` = `Instant expiresAt | byte[] publicKey |
/// byte[] keySignature(<=4096)` (entity/player/ProfilePublicKey:Data).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatSessionUpdate {
    pub session_id: Uuid,
    pub expires_at: Instant,
    /// DER-encoded public key (vanilla `Crypt.byteToPublicKey` output).
    pub public_key: Vec<u8>,
    pub key_signature: Vec<u8>,
}
impl ChatSessionUpdate {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHAT_SESSION_UPDATE;
    /// Maximum encoded RSA public key size.
    pub const MAX_PUBLIC_KEY: usize = 512;
    /// `ProfilePublicKey.Data` signature bound.
    pub const MAX_KEY_SIGNATURE: usize = 4096;
}
impl<'a> Decode<'a> for ChatSessionUpdate {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ChatSessionUpdate {
            session_id: Uuid::decode(r)?,
            expires_at: Instant::decode(r)?,
            public_key: read_byte_array(r, Self::MAX_PUBLIC_KEY)?.to_vec(),
            key_signature: read_byte_array(r, Self::MAX_KEY_SIGNATURE)?.to_vec(),
        })
    }
}

/// `ServerboundChunkBatchReceivedPacket` — `f32 desiredChunksPerTick`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChunkBatchReceived {
    pub desired_chunks_per_tick: f32,
}
impl ChunkBatchReceived {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CHUNK_BATCH_RECEIVED;
}
impl<'a> Decode<'a> for ChunkBatchReceived {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ChunkBatchReceived { desired_chunks_per_tick: f32::decode(r)? })
    }
}

/// `ServerboundClientCommandPacket` — `VarInt action`
/// (`Action` enum: 0 PERFORM_RESPAWN, 1 REQUEST_STATS, 2 REQUEST_GAMERULE_VALUES).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientCommand {
    pub action: i32,
}
impl ClientCommand {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CLIENT_COMMAND;
    pub const PERFORM_RESPAWN: i32 = 0;
    pub const REQUEST_STATS: i32 = 1;
    pub const REQUEST_GAMERULE_VALUES: i32 = 2;
}
impl<'a> Decode<'a> for ClientCommand {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ClientCommand { action: read_enum(r, "ClientCommand.Action", 3, EnumOutOfBounds::Throw)? })
    }
}

/// `ServerboundClientInformationPacket` (play state) — same wire shape as
/// `configuration::ClientInformation`.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientInformation {
    pub information: crate::packets::configuration::ClientInformation,
}
impl ClientInformation {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CLIENT_INFORMATION;
}
impl<'a> Decode<'a> for ClientInformation {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ClientInformation {
            information: crate::packets::configuration::ClientInformation::decode(r)?,
        })
    }
}

/// `ServerboundClientTickEndPacket` — unit packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClientTickEnd;
impl ClientTickEnd {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CLIENT_TICK_END;
}
impl<'a> Decode<'a> for ClientTickEnd {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ClientTickEnd)
    }
}

/// `ServerboundCommandSuggestionPacket` — `VarInt id | utf8(32500) command`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSuggestion {
    pub id: i32,
    pub command: String,
}
impl CommandSuggestion {
    pub const ID: PacketId = mc_data::packets::play::serverbound::COMMAND_SUGGESTION;
}
impl<'a> Decode<'a> for CommandSuggestion {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(CommandSuggestion { id: VarInt::decode(r)?.0, command: read_utf8(r, 32500)? })
    }
}

/// `ServerboundConfigurationAcknowledgedPacket` — unit packet
/// (terminal: flips client back into configuration state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigurationAcknowledged;
impl ConfigurationAcknowledged {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CONFIGURATION_ACKNOWLEDGED;
}
impl<'a> Decode<'a> for ConfigurationAcknowledged {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ConfigurationAcknowledged)
    }
}

/// `ServerboundContainerButtonClickPacket` — `VarInt containerId | VarInt
/// buttonId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerButtonClick {
    pub container_id: i32,
    pub button_id: i32,
}
impl ContainerButtonClick {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CONTAINER_BUTTON_CLICK;
}
impl<'a> Decode<'a> for ContainerButtonClick {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ContainerButtonClick {
            container_id: VarInt::decode(r)?.0,
            button_id: VarInt::decode(r)?.0,
        })
    }
}

/// `ServerboundContainerClickPacket` — `VarInt containerId | VarInt stateId |
/// i16 slotNum | i8 buttonNum | ContainerInput | slots Map | carriedItem`.
/// (game/ServerboundContainerClickPacket)
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerClick {
    pub container_id: i32,
    /// `stateId` = window state counter (`containerId.stateId` on server).
    pub state_id: i32,
    pub slot_num: i16,
    pub button_num: i8,
    /// `ContainerInput` ordinal: 0 PICKUP, 1 QUICK_MOVE, 2 SWAP, 3 CLONE,
    /// 4 THROW, 5 QUICK_CRAFT, 6 PICKUP_ALL.
    pub container_input: i32,
    /// `(slot, HashedStack)` pairs (`Int2ObjectMap<HashedStack>`, cap 128).
    pub changed_slots: Vec<(i32, HashedStack)>,
    /// Cursor stack (`HashedStack`, unhashed by the server).
    pub carried_item: HashedStack,
}
impl ContainerClick {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CONTAINER_CLICK;
    /// `MAX_SLOT_COUNT` for the changed-slots map.
    pub const MAX_SLOTS: usize = 128;
}
impl<'a> Decode<'a> for ContainerClick {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let container_id = VarInt::decode(r)?.0;
        let state_id = VarInt::decode(r)?.0;
        let slot_num = i16::decode(r)?;
        let button_num = i8::decode(r)?;
        let container_input = read_enum(r, "ContainerInput", 7, EnumOutOfBounds::Zero)?;
        // Int2ObjectMap<HashedStack> capped at 128 entries.
        let n = read_count(r, Self::MAX_SLOTS)?;
        let mut changed_slots = Vec::with_capacity(n.min(r.len() / 3));
        for _ in 0..n {
            changed_slots.push((i16::decode(r)? as i32, HashedStack::decode(r)?));
        }
        let carried_item = HashedStack::decode(r)?;
        Ok(ContainerClick {
            container_id,
            state_id,
            slot_num,
            button_num,
            container_input,
            changed_slots,
            carried_item,
        })
    }
}

/// `ServerboundContainerClosePacket` — `containerId` (`readContainerId` =
/// VarInt in 26.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerClose {
    pub container_id: i32,
}
impl ContainerClose {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CONTAINER_CLOSE;
}
impl<'a> Decode<'a> for ContainerClose {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ContainerClose { container_id: VarInt::decode(r)?.0 })
    }
}

/// `ServerboundContainerSlotStateChangedPacket` — `VarInt slotId |
/// containerId | bool newState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContainerSlotStateChanged {
    pub slot_id: i32,
    pub container_id: i32,
    pub new_state: bool,
}
impl ContainerSlotStateChanged {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CONTAINER_SLOT_STATE_CHANGED;
}
impl<'a> Decode<'a> for ContainerSlotStateChanged {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ContainerSlotStateChanged {
            slot_id: VarInt::decode(r)?.0,
            container_id: VarInt::decode(r)?.0,
            new_state: bool::decode(r)?,
        })
    }
}

/// `ServerboundCookieResponsePacket` (play state id) — same wire shape as
/// `configuration::CookieResponse`.
#[derive(Debug, Clone, PartialEq)]
pub struct CookieResponse {
    pub key: Identifier,
    pub payload: Option<Vec<u8>>,
}
impl CookieResponse {
    pub const ID: PacketId = mc_data::packets::play::serverbound::COOKIE_RESPONSE;
}
impl<'a> Decode<'a> for CookieResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let c = crate::packets::configuration::CookieResponse::decode(r)?;
        Ok(CookieResponse { key: c.key, payload: c.payload })
    }
}

/// `ServerboundCustomClickActionPacket` (play state id).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomClickAction {
    pub id: Identifier,
    pub payload: Option<Vec<u8>>,
}
impl CustomClickAction {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CUSTOM_CLICK_ACTION;
}
impl<'a> Decode<'a> for CustomClickAction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let c = crate::packets::configuration::CustomClickAction::decode(r)?;
        Ok(CustomClickAction { id: c.id, payload: c.payload })
    }
}

impl Encode for CustomClickAction {
    /// `Identifier id` + `ByteBufCodecs.lengthPrefixed(65536,
    /// optionalTagCodec)`: a VarInt length, then `FriendlyByteBuf.writeNbt`,
    /// i.e. the network NBT tag, or a lone End byte for no payload. Mirrors
    /// the decode in `configuration.rs`.
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        let mut inner: Vec<u8> = Vec::new();
        match &self.payload {
            None => inner.push(0),
            Some(bytes) => inner.extend_from_slice(bytes),
        }
        VarInt(inner.len() as i32).encode(out);
        out.extend_from_slice(&inner);
    }
}

/// `ServerboundCustomPayloadPacket` — `Identifier channel | bytes to EOF`
/// (32767-byte cap).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomPayload {
    pub channel: Identifier,
    pub data: Vec<u8>,
}
impl CustomPayload {
    pub const ID: PacketId = mc_data::packets::play::serverbound::CUSTOM_PAYLOAD;
    pub const MAX_PAYLOAD: usize = 32767;
}
impl Encode for CustomPayload {
    /// The payload runs to the end of the packet: the channel string, then the raw data.
    fn encode(&self, out: &mut Vec<u8>) {
        self.channel.encode(out);
        out.extend_from_slice(&self.data);
    }
}

impl<'a> Decode<'a> for CustomPayload {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let channel = Identifier::decode(r)?;
        if r.len() > Self::MAX_PAYLOAD {
            return Err(DecodeError::InvalidLength { len: r.len() as i32, max: Self::MAX_PAYLOAD as i32 });
        }
        let data = r.to_vec();
        *r = &r[r.len()..];
        Ok(CustomPayload { channel, data })
    }
}

/// `ServerboundDebugSubscriptionRequestPacket` — `Set<DebugSubscription<?>>`
/// = `VarInt count (<= 32) + VarInt registryId*` over `minecraft:debug_subscription`.
/// (game/ServerboundDebugSubscriptionRequestPacket)
#[derive(Debug, Clone, PartialEq)]
pub struct DebugSubscriptionRequest {
    /// `DebugSubscription` entry ids (holder-registry `id + 1` is *not* applied
    /// here — vanilla uses `ByteBufCodecs.registry`, raw VarInt id).
    pub subscriptions: Vec<i32>,
}
impl DebugSubscriptionRequest {
    pub const ID: PacketId = mc_data::packets::play::serverbound::DEBUG_SUBSCRIPTION_REQUEST;
}
impl<'a> Decode<'a> for DebugSubscriptionRequest {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        // `ByteBufCodecs.collection(ReferenceOpenHashSet::new, 32)` (26.2): at most 32 entries.
        let n = read_count(r, 32)?;
        let mut subscriptions = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            subscriptions.push(VarInt::decode(r)?.0);
        }
        Ok(DebugSubscriptionRequest { subscriptions })
    }
}

impl Encode for DebugSubscriptionRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        crate::types::write_count(out, self.subscriptions.len(), 32);
        for id in &self.subscriptions {
            VarInt(*id).encode(out);
        }
    }
}

/// `ServerboundEditBookPacket` — `VarInt slot | list(string 1024)(<=100)
/// pages | optional(utf8(32)) title`.
#[derive(Debug, Clone, PartialEq)]
pub struct EditBook {
    pub slot: i32,
    pub pages: Vec<String>,
    pub title: Option<String>,
}
impl EditBook {
    pub const ID: PacketId = mc_data::packets::play::serverbound::EDIT_BOOK;
}
impl<'a> Decode<'a> for EditBook {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let slot = VarInt::decode(r)?.0;
        let n = read_count(r, 100)?;
        let mut pages = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            pages.push(read_utf8(r, 1024)?);
        }
        let title = if bool::decode(r)? { Some(read_utf8(r, 32)?) } else { None };
        Ok(EditBook { slot, pages, title })
    }
}

/// `ServerboundEntityTagQueryPacket` — `VarInt transactionId | VarInt entityId`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityTagQuery {
    pub transaction_id: i32,
    pub entity_id: i32,
}
impl EntityTagQuery {
    pub const ID: PacketId = mc_data::packets::play::serverbound::ENTITY_TAG_QUERY;
}
impl<'a> Decode<'a> for EntityTagQuery {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(EntityTagQuery {
            transaction_id: VarInt::decode(r)?.0,
            entity_id: VarInt::decode(r)?.0,
        })
    }
}

/// `ServerboundInteractPacket` — `VarInt entityId | VarInt hand | LpVec3
/// location | bool usingSecondaryAction`.
/// (game/ServerboundInteractPacket; `InteractionHand` = VarInt 0/1.)
#[derive(Debug, Clone, PartialEq)]
pub struct Interact {
    pub entity_id: i32,
    /// `InteractionHand` ordinal: 0 main hand, 1 off-hand.
    pub hand: i32,
    /// `Vec3.LP_STREAM_CODEC` low-precision position.
    pub location: Vec3,
    /// Sneaking flag (`isShiftKeyDown` on client).
    pub using_secondary_action: bool,
}
impl Interact {
    pub const ID: PacketId = mc_data::packets::play::serverbound::INTERACT;
}
impl<'a> Decode<'a> for Interact {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Interact {
            entity_id: VarInt::decode(r)?.0,
            hand: read_enum(r, "InteractionHand", 2, EnumOutOfBounds::Zero)?,
            location: LpVec3::decode(r)?.0,
            using_secondary_action: bool::decode(r)?,
        })
    }
}
impl Encode for Interact {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
        VarInt(self.hand).encode(out);
        LpVec3(self.location).encode(out);
        self.using_secondary_action.encode(out);
    }
}

/// `ServerboundJigsawGeneratePacket` — `BlockPos | VarInt levels | bool
/// keepJigsaws`.
#[derive(Debug, Clone, PartialEq)]
pub struct JigsawGenerate {
    pub pos: BlockPos,
    pub levels: i32,
    pub keep_jigsaws: bool,
}
impl JigsawGenerate {
    pub const ID: PacketId = mc_data::packets::play::serverbound::JIGSAW_GENERATE;
}
impl<'a> Decode<'a> for JigsawGenerate {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(JigsawGenerate {
            pos: BlockPos::decode(r)?,
            levels: VarInt::decode(r)?.0,
            keep_jigsaws: bool::decode(r)?,
        })
    }
}

/// `ServerboundKeepAlivePacket` — `i64 id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepAlive {
    pub id: i64,
}
impl KeepAlive {
    pub const ID: PacketId = mc_data::packets::play::serverbound::KEEP_ALIVE;
}
impl<'a> Decode<'a> for KeepAlive {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(KeepAlive { id: i64::decode(r)? })
    }
}

/// `ServerboundLockDifficultyPacket` — `bool locked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockDifficulty {
    pub locked: bool,
}
impl LockDifficulty {
    pub const ID: PacketId = mc_data::packets::play::serverbound::LOCK_DIFFICULTY;
}
impl<'a> Decode<'a> for LockDifficulty {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(LockDifficulty { locked: bool::decode(r)? })
    }
}

/// `ServerboundMovePlayerPacket` base — `x y z | yRot xRot | flags` where the
/// variants differ on which fields are present.
/// `flags` = `bit0 onGround | bit1 horizontalCollision`
/// (game/ServerboundMovePlayerPacket:unpackOnGround/unpackHorizontalCollision).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerPos {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub on_ground: bool,
    pub horizontal_collision: bool,
}
impl MovePlayerPos {
    pub const ID: PacketId = mc_data::packets::play::serverbound::MOVE_PLAYER_POS;
}
impl<'a> Decode<'a> for MovePlayerPos {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let x = f64::decode(r)?;
        let y = f64::decode(r)?;
        let z = f64::decode(r)?;
        let flags = u8::decode(r)?;
        Ok(MovePlayerPos {
            x,
            y,
            z,
            on_ground: flags & 1 != 0,
            horizontal_collision: flags & 2 != 0,
        })
    }
}

/// `MovePlayerPosRot` — `x y z | yRot xRot | flags`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerPosRot {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub horizontal_collision: bool,
}
impl MovePlayerPosRot {
    pub const ID: PacketId = mc_data::packets::play::serverbound::MOVE_PLAYER_POS_ROT;
}
impl<'a> Decode<'a> for MovePlayerPosRot {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let x = f64::decode(r)?;
        let y = f64::decode(r)?;
        let z = f64::decode(r)?;
        let y_rot = f32::decode(r)?;
        let x_rot = f32::decode(r)?;
        let flags = u8::decode(r)?;
        Ok(MovePlayerPosRot {
            x,
            y,
            z,
            y_rot,
            x_rot,
            on_ground: flags & 1 != 0,
            horizontal_collision: flags & 2 != 0,
        })
    }
}

/// `MovePlayerRot` — `yRot xRot | flags`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerRot {
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
    pub horizontal_collision: bool,
}
impl MovePlayerRot {
    pub const ID: PacketId = mc_data::packets::play::serverbound::MOVE_PLAYER_ROT;
}
impl<'a> Decode<'a> for MovePlayerRot {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let y_rot = f32::decode(r)?;
        let x_rot = f32::decode(r)?;
        let flags = u8::decode(r)?;
        Ok(MovePlayerRot {
            y_rot,
            x_rot,
            on_ground: flags & 1 != 0,
            horizontal_collision: flags & 2 != 0,
        })
    }
}

/// `MovePlayerStatusOnly` — `flags` only (no position/rotation).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovePlayerStatusOnly {
    pub on_ground: bool,
    pub horizontal_collision: bool,
}
impl MovePlayerStatusOnly {
    pub const ID: PacketId = mc_data::packets::play::serverbound::MOVE_PLAYER_STATUS_ONLY;
}
impl<'a> Decode<'a> for MovePlayerStatusOnly {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let flags = u8::decode(r)?;
        Ok(MovePlayerStatusOnly {
            on_ground: flags & 1 != 0,
            horizontal_collision: flags & 2 != 0,
        })
    }
}

/// `ServerboundMoveVehiclePacket` — `Vec3 | f32 yRot | f32 xRot | bool`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveVehicle {
    pub position: Vec3,
    pub y_rot: f32,
    pub x_rot: f32,
    pub on_ground: bool,
}
impl MoveVehicle {
    pub const ID: PacketId = mc_data::packets::play::serverbound::MOVE_VEHICLE;
}
impl<'a> Decode<'a> for MoveVehicle {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(MoveVehicle {
            position: Vec3::decode(r)?,
            y_rot: f32::decode(r)?,
            x_rot: f32::decode(r)?,
            on_ground: bool::decode(r)?,
        })
    }
}
impl Encode for MoveVehicle {
    fn encode(&self, out: &mut Vec<u8>) {
        self.position.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
        self.on_ground.encode(out);
    }
}

/// `ServerboundPaddleBoatPacket` — `bool left | bool right`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaddleBoat {
    pub left: bool,
    pub right: bool,
}
impl PaddleBoat {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PADDLE_BOAT;
}
impl<'a> Decode<'a> for PaddleBoat {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PaddleBoat { left: bool::decode(r)?, right: bool::decode(r)? })
    }
}
impl Encode for PaddleBoat {
    fn encode(&self, out: &mut Vec<u8>) {
        self.left.encode(out);
        self.right.encode(out);
    }
}

/// `ServerboundPickItemFromBlockPacket` — `BlockPos | bool includeData`.
#[derive(Debug, Clone, PartialEq)]
pub struct PickItemFromBlock {
    pub pos: BlockPos,
    pub include_data: bool,
}
impl PickItemFromBlock {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PICK_ITEM_FROM_BLOCK;
}
/// `ServerboundPickItemFromBlockPacket` STREAM_CODEC
/// (`ServerboundPickItemFromBlockPacket`):
/// `BlockPos` | `includeData` bool.
impl Encode for PickItemFromBlock {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        self.include_data.encode(out);
    }
}
impl<'a> Decode<'a> for PickItemFromBlock {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PickItemFromBlock { pos: BlockPos::decode(r)?, include_data: bool::decode(r)? })
    }
}

/// `ServerboundPickItemFromEntityPacket` — `VarInt id | bool includeData`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PickItemFromEntity {
    pub id: i32,
    pub include_data: bool,
}
impl PickItemFromEntity {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PICK_ITEM_FROM_ENTITY;
}
/// `ServerboundPickItemFromEntityPacket` STREAM_CODEC
/// (`ServerboundPickItemFromEntityPacket`):
/// entity id `VarInt` | `includeData` bool.
impl Encode for PickItemFromEntity {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.include_data.encode(out);
    }
}
impl<'a> Decode<'a> for PickItemFromEntity {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PickItemFromEntity { id: VarInt::decode(r)?.0, include_data: bool::decode(r)? })
    }
}

/// `ServerboundPingRequestPacket` (play state id) — `i64 time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingRequest {
    pub time: i64,
}
impl PingRequest {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PING_REQUEST;
}
impl<'a> Decode<'a> for PingRequest {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PingRequest { time: i64::decode(r)? })
    }
}

/// `ServerboundPlaceRecipePacket` — `containerId | RecipeDisplayId(VarInt) |
/// bool useMaxItems`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceRecipe {
    pub container_id: i32,
    /// `RecipeDisplayId.index`.
    pub recipe: i32,
    pub use_max_items: bool,
}
impl PlaceRecipe {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PLACE_RECIPE;
}
impl<'a> Decode<'a> for PlaceRecipe {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PlaceRecipe {
            container_id: VarInt::decode(r)?.0,
            recipe: VarInt::decode(r)?.0,
            use_max_items: bool::decode(r)?,
        })
    }
}

impl Encode for PlaceRecipe {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.container_id).encode(out);
        VarInt(self.recipe).encode(out);
        self.use_max_items.encode(out);
    }
}

impl Encode for RecipeBookChangeSettings {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.book_type).encode(out);
        self.is_open.encode(out);
        self.is_filtering.encode(out);
    }
}

impl Encode for RecipeBookSeenRecipe {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.recipe).encode(out);
    }
}

/// `ServerboundPlayerAbilitiesPacket` — `i8 bitfield` (only `bit1 flying`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerAbilities {
    /// `abilities.flying` — creative-flight flag the client asserts.
    pub is_flying: bool,
}
impl PlayerAbilities {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PLAYER_ABILITIES;
}
impl<'a> Decode<'a> for PlayerAbilities {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PlayerAbilities { is_flying: i8::decode(r)? & 2 != 0 })
    }
}

/// `ServerboundPlayerActionPacket` — `VarInt action | BlockPos | u8
/// direction | VarInt sequence`. (`Action` enum ordinal + `Direction`
/// `from3DDataValue`.)
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerAction {
    /// `Action` ordinal (26.4):
    /// 0 START_DESTROY_BLOCK, 1 CHANGE_DESTROY_DIRECTION, 2 ABORT_DESTROY_BLOCK,
    /// 3 STOP_DESTROY_BLOCK, 4 DROP_ALL_ITEMS, 5 DROP_ITEM,
    /// 6 RELEASE_USE_ITEM, 7 CANCEL_USE_ITEM, 8 SWAP_ITEM_WITH_OFFHAND, 9 STAB.
    ///
    /// 26.4 inserted `CANCEL_USE_ITEM` at ordinal 7, shifting `SWAP_ITEM_WITH_OFFHAND`
    /// and `STAB` by +1.
    pub action: i32,
    pub pos: BlockPos,
    /// `Direction.get3DDataValue()`: 0 down, 1 up, 2 north, 3 south, 4 west,
    /// 5 east.
    pub direction: u8,
    pub sequence: i32,
}
impl PlayerAction {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PLAYER_ACTION;
}
impl<'a> Decode<'a> for PlayerAction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PlayerAction {
            action: read_enum(r, "PlayerAction.Action", 10, EnumOutOfBounds::Throw)?,
            pos: BlockPos::decode(r)?,
            // `Direction.from3DDataValue` uses abs(id % 6)
            // (`Direction`); the wire byte is unsigned.
            direction: u8::decode(r)? % 6,
            sequence: VarInt::decode(r)?.0,
        })
    }
}

/// `ServerboundPlayerCommandPacket` — `VarInt entityId | VarInt action |
/// VarInt data`. (`Action` ordinal.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerCommand {
    pub id: i32,
    /// `Action` ordinal: 0 STOP_SLEEPING, 1 START_SPRINTING, 2 STOP_SPRINTING,
    /// 3 START_RIDING_JUMP, 4 STOP_RIDING_JUMP, 5 OPEN_INVENTORY,
    /// 6 START_FALL_FLYING.
    pub action: i32,
    /// Action-specific payload (jump height for START_RIDING_JUMP).
    pub data: i32,
}
impl PlayerCommand {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PLAYER_COMMAND;
}
impl<'a> Decode<'a> for PlayerCommand {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PlayerCommand {
            id: VarInt::decode(r)?.0,
            action: read_enum(r, "PlayerCommand.Action", 7, EnumOutOfBounds::Throw)?,
            data: VarInt::decode(r)?.0,
        })
    }
}

/// `ServerboundPlayerInputPacket` — `Input` flags byte:
/// bit0 forward, bit1 backward, bit2 left, bit3 right, bit4 jump, bit5 shift,
/// bit6 sprint (world/entity/player/Input).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerInput {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub jump: bool,
    pub shift: bool,
    pub sprint: bool,
}
impl PlayerInput {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PLAYER_INPUT;
}
impl<'a> Decode<'a> for PlayerInput {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let f = u8::decode(r)?;
        Ok(PlayerInput {
            forward: f & 1 != 0,
            backward: f & 2 != 0,
            left: f & 4 != 0,
            right: f & 8 != 0,
            jump: f & 16 != 0,
            shift: f & 32 != 0,
            sprint: f & 64 != 0,
        })
    }
}

/// `ServerboundPlayerLoadedPacket` — unit packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayerLoaded;
impl PlayerLoaded {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PLAYER_LOADED;
}
impl<'a> Decode<'a> for PlayerLoaded {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PlayerLoaded)
    }
}

/// `ServerboundPongPacket` (play state id) — `i32 id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pong {
    pub id: i32,
}
impl Pong {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PONG;
}
impl<'a> Decode<'a> for Pong {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Pong { id: i32::decode(r)? })
    }
}

/// `ServerboundRecipeBookChangeSettingsPacket` — `VarInt bookType | bool
/// isOpen | bool isFiltering`. (`RecipeBookType` ordinal: 0 CRAFTING,
/// 1 FURNACE, 2 BLAST_FURNACE, 3 SMOKER.)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecipeBookChangeSettings {
    pub book_type: i32,
    pub is_open: bool,
    pub is_filtering: bool,
}
impl RecipeBookChangeSettings {
    pub const ID: PacketId = mc_data::packets::play::serverbound::RECIPE_BOOK_CHANGE_SETTINGS;
}
impl<'a> Decode<'a> for RecipeBookChangeSettings {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(RecipeBookChangeSettings {
            book_type: read_enum(r, "RecipeBookType", 4, EnumOutOfBounds::Throw)?,
            is_open: bool::decode(r)?,
            is_filtering: bool::decode(r)?,
        })
    }
}

/// `ServerboundRecipeBookSeenRecipePacket` — `RecipeDisplayId` VarInt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecipeBookSeenRecipe {
    pub recipe: i32,
}
impl RecipeBookSeenRecipe {
    pub const ID: PacketId = mc_data::packets::play::serverbound::RECIPE_BOOK_SEEN_RECIPE;
}
impl<'a> Decode<'a> for RecipeBookSeenRecipe {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(RecipeBookSeenRecipe { recipe: VarInt::decode(r)?.0 })
    }
}

/// `ServerboundRenameItemPacket` — `utf8 name` (anvil rename).
#[derive(Debug, Clone, PartialEq)]
pub struct RenameItem {
    pub name: String,
}
impl RenameItem {
    pub const ID: PacketId = mc_data::packets::play::serverbound::RENAME_ITEM;
}
impl<'a> Decode<'a> for RenameItem {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(RenameItem { name: read_utf8(r, 32767)? })
    }
}

/// `ServerboundSeenAdvancementsPacket` — `VarInt action | (Identifier tab
/// when OPENED_TAB)`. (`Action` ordinal: 0 OPENED_TAB, 1 CLOSED_SCREEN.)
#[derive(Debug, Clone, PartialEq)]
pub struct SeenAdvancements {
    /// `0` = OPENED_TAB (requires `tab`), `1` = CLOSED_SCREEN (`tab=None`).
    pub action: i32,
    /// Tab `Identifier` when `action == 0`, else `None`.
    pub tab: Option<Identifier>,
}
impl SeenAdvancements {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SEEN_ADVANCEMENTS;
    pub const OPENED_TAB: i32 = 0;
    pub const CLOSED_SCREEN: i32 = 1;
}
impl<'a> Decode<'a> for SeenAdvancements {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let action = read_enum(r, "SeenAdvancements.Action", 2, EnumOutOfBounds::Throw)?;
        let tab = if action == Self::OPENED_TAB { Some(Identifier::decode(r)?) } else { None };
        Ok(SeenAdvancements { action, tab })
    }
}

/// `ServerboundSelectTradePacket` — `VarInt item` (merchant trade index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectTrade {
    pub item: i32,
}
impl SelectTrade {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SELECT_TRADE;
}
impl<'a> Decode<'a> for SelectTrade {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SelectTrade { item: VarInt::decode(r)?.0 })
    }
}

impl Encode for SelectTrade {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.item).encode(out);
    }
}

/// `ServerboundSetBeaconPacket` — `optional(Holder<MobEffect>) | same`.
/// Vanilla uses `MobEffect.STREAM_CODEC` = `holderRegistry(MOB_EFFECT)` =
/// the plain VarInt `mob_effect` entry id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetBeacon {
    /// `mob_effect` entry id, `None` = absent.
    pub primary: Option<i32>,
    /// `mob_effect` entry id, `None` = absent.
    pub secondary: Option<i32>,
}
impl SetBeacon {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_BEACON;
}
impl<'a> Decode<'a> for SetBeacon {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let primary = if bool::decode(r)? { Some(VarInt::decode(r)?.0) } else { None };
        let secondary = if bool::decode(r)? { Some(VarInt::decode(r)?.0) } else { None };
        Ok(SetBeacon { primary, secondary })
    }
}
impl Encode for SetBeacon {
    fn encode(&self, out: &mut Vec<u8>) {
        self.primary.is_some().encode(out);
        if let Some(id) = self.primary {
            VarInt(id).encode(out);
        }
        self.secondary.is_some().encode(out);
        if let Some(id) = self.secondary {
            VarInt(id).encode(out);
        }
    }
}

/// `ServerboundSetCarriedItemPacket` — `i16 slot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetCarriedItem {
    pub slot: i16,
}
impl SetCarriedItem {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_CARRIED_ITEM;
}
impl<'a> Decode<'a> for SetCarriedItem {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SetCarriedItem { slot: i16::decode(r)? })
    }
}

/// `ServerboundSetCreativeModeSlotPacket` — `i16 slotNum | untrusted stack`
/// (`ServerboundSetCreativeModeSlotPacket`).
#[derive(Debug, Clone, PartialEq)]
pub struct SetCreativeModeSlot {
    pub slot_num: i16,
    pub item_stack: Slot,
}
impl SetCreativeModeSlot {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_CREATIVE_MODE_SLOT;
}
impl<'a> Decode<'a> for SetCreativeModeSlot {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SetCreativeModeSlot { slot_num: i16::decode(r)?, item_stack: Slot::decode_untrusted(r)? })
    }
}

/// `ServerboundSignUpdatePacket` — `BlockPos | utf8(384) x4 |
/// SignTextSlot`.
///
/// `ServerboundSignUpdatePacket.STREAM_CODEC` (`ServerboundSignUpdatePacket`)
/// is `BlockPos.STREAM_CODEC`, a `fixedSizeList(4, stringUtf8(384))` and the
/// `SignTextSlot` enum (`SignTextSlot`: `BACK(0)`, `FRONT(1)`).
/// 26.3 moved the side from a bool after the position to a trailing enum id —
/// the same byte values (`FRONT` is still 1), a different place in the body.
#[derive(Debug, Clone, PartialEq)]
pub struct SignUpdate {
    pub pos: BlockPos,
    /// Always exactly 4 lines.
    pub lines: [String; 4],
    /// `SignTextSlot` id: 0 `BACK`, 1 `FRONT`.
    pub slot: i32,
}
impl SignUpdate {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SIGN_UPDATE;
}
/// `ServerboundSignUpdatePacket` STREAM_CODEC (`ServerboundSignUpdatePacket`):
/// `BlockPos` | four `MAX_LINE_LENGTH` (384-char) UTF-8 strings | `SignTextSlot` VarInt.
impl Encode for SignUpdate {
    fn encode(&self, out: &mut Vec<u8>) {
        self.pos.encode(out);
        for line in &self.lines {
            write_utf8(out, line, 384);
        }
        VarInt(self.slot).encode(out);
    }
}
impl<'a> Decode<'a> for SignUpdate {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let pos = BlockPos::decode(r)?;
        let lines = [
            read_utf8(r, 384)?,
            read_utf8(r, 384)?,
            read_utf8(r, 384)?,
            read_utf8(r, 384)?,
        ];
        let slot = read_enum(r, "SignTextSlot", 2, EnumOutOfBounds::Zero)?;
        Ok(SignUpdate { pos, lines, slot })
    }
}

/// `ServerboundPunchPacket` — an empty body.
///
/// 26.3 replaced `ServerboundSwingPacket` (which carried `VarInt hand`) with
/// this unit packet (`ServerboundPunchPacket`: `StreamCodec.unit`)
/// at protocol id 46, and `ServerboundSwingPacket` no longer exists. The
/// server's handler always swings the main hand with the held item's attack
/// animation (`ServerGamePacketListenerImpl.handlePunch`), so the hand field
/// has no wire or behavioural equivalent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Punch;
impl Punch {
    pub const ID: PacketId = mc_data::packets::play::serverbound::PUNCH;
}
impl<'a> Decode<'a> for Punch {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Punch)
    }
}

/// `ServerboundTeleportToEntityPacket` — `uuid target` (spectator teleport).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeleportToEntity {
    pub uuid: Uuid,
}
impl TeleportToEntity {
    pub const ID: PacketId = mc_data::packets::play::serverbound::TELEPORT_TO_ENTITY;
}
impl Encode for TeleportToEntity {
    fn encode(&self, out: &mut Vec<u8>) {
        self.uuid.encode(out);
    }
}
impl<'a> Decode<'a> for TeleportToEntity {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(TeleportToEntity { uuid: Uuid::decode(r)? })
    }
}

/// `ServerboundUseItemOnPacket` — `VarInt hand | BlockHitResult | VarInt
/// sequence` (26.1's `BlockHitResult` gains a `worldBorderHit` bool after
/// `inside` — see `FriendlyByteBuf.readBlockHitResult`).
#[derive(Debug, Clone, PartialEq)]
pub struct UseItemOn {
    /// `InteractionHand` ordinal.
    pub hand: i32,
    /// `cursor` is the hit location *minus* the block pos (per
    /// `FriendlyByteBuf.writeBlockHitResult`); `world_border_hit` present in
    /// 26.1.
    pub block_hit: BlockHitResult,
    /// Sequence ack (`BlockChangedAckTracker`).
    pub sequence: i32,
}
impl UseItemOn {
    pub const ID: PacketId = mc_data::packets::play::serverbound::USE_ITEM_ON;
}
impl<'a> Decode<'a> for UseItemOn {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(UseItemOn {
            hand: read_enum(r, "InteractionHand", 2, EnumOutOfBounds::Zero)?,
            block_hit: BlockHitResult::decode(r)?,
            sequence: VarInt::decode(r)?.0,
        })
    }
}

/// `ServerboundUseItemPacket` — `VarInt hand | VarInt sequence | f32 yRot |
/// f32 xRot`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UseItem {
    /// `InteractionHand` ordinal.
    pub hand: i32,
    pub sequence: i32,
    pub y_rot: f32,
    pub x_rot: f32,
}
impl UseItem {
    pub const ID: PacketId = mc_data::packets::play::serverbound::USE_ITEM;
}
impl<'a> Decode<'a> for UseItem {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(UseItem {
            hand: read_enum(r, "InteractionHand", 2, EnumOutOfBounds::Zero)?,
            sequence: VarInt::decode(r)?.0,
            y_rot: f32::decode(r)?,
            x_rot: f32::decode(r)?,
        })
    }
}

// ---------------------------------------------------------------------------
// Serverbound enum + decode dispatch
// ---------------------------------------------------------------------------

/// All 69 serverbound play packets in `packets.json` (protocol 776), decoded.
/// Names match `GamePacketTypes` minus `SERVERBOUND_` prefix.
#[derive(Debug)]
pub enum ServerboundPlay {
    AcceptTeleportation(AcceptTeleportation),
    Attack(Attack),
    BlockEntityTagQuery(BlockEntityTagQuery),
    BundleItemSelected(BundleItemSelected),
    ChangeDifficulty(ChangeDifficulty),
    ChangeGameMode(ChangeGameMode),
    Chat(Chat),
    ChatAck(ChatAck),
    ChatCommand(ChatCommand),
    ChatCommandSigned(ChatCommandSigned),
    ChatSessionUpdate(ChatSessionUpdate),
    ChunkBatchReceived(ChunkBatchReceived),
    ClientCommand(ClientCommand),
    ClientInformation(ClientInformation),
    ClientTickEnd(ClientTickEnd),
    CommandSuggestion(CommandSuggestion),
    ConfigurationAcknowledged(ConfigurationAcknowledged),
    ContainerButtonClick(ContainerButtonClick),
    ContainerClick(ContainerClick),
    ContainerClose(ContainerClose),
    ContainerSlotStateChanged(ContainerSlotStateChanged),
    CookieResponse(CookieResponse),
    CustomClickAction(CustomClickAction),
    CustomPayload(CustomPayload),
    DebugSubscriptionRequest(DebugSubscriptionRequest),
    EditBook(EditBook),
    EntityTagQuery(EntityTagQuery),
    Interact(Interact),
    JigsawGenerate(JigsawGenerate),
    KeepAlive(KeepAlive),
    LockDifficulty(LockDifficulty),
    MovePlayerPos(MovePlayerPos),
    MovePlayerPosRot(MovePlayerPosRot),
    MovePlayerRot(MovePlayerRot),
    MovePlayerStatusOnly(MovePlayerStatusOnly),
    MoveVehicle(MoveVehicle),
    PaddleBoat(PaddleBoat),
    PickItemFromBlock(PickItemFromBlock),
    PickItemFromEntity(PickItemFromEntity),
    PingRequest(PingRequest),
    PlaceRecipe(PlaceRecipe),
    PlayerAbilities(PlayerAbilities),
    PlayerAction(PlayerAction),
    PlayerCommand(PlayerCommand),
    PlayerInput(PlayerInput),
    PlayerLoaded(PlayerLoaded),
    Pong(Pong),
    RecipeBookChangeSettings(RecipeBookChangeSettings),
    ResourcePack(ResourcePack),
    RecipeBookSeenRecipe(RecipeBookSeenRecipe),
    RenameItem(RenameItem),
    SeenAdvancements(SeenAdvancements),
    SelectTrade(SelectTrade),
    SetBeacon(SetBeacon),
    SetCarriedItem(SetCarriedItem),
    SetCommandBlock(SetCommandBlock),
    SetCommandMinecart(SetCommandMinecart),
    SetCreativeModeSlot(SetCreativeModeSlot),
    SetGameRule(SetGameRule),
    SetJigsawBlock(SetJigsawBlock),
    SetStructureBlock(SetStructureBlock),
    SetTestBlock(SetTestBlock),
    SignUpdate(SignUpdate),
    SpectatorAction(SpectatorAction),
    Punch(Punch),
    TeleportToEntity(TeleportToEntity),
    TestInstanceBlockAction(TestInstanceBlockAction),
    UseItem(UseItem),
    UseItemOn(UseItemOn),
    /// Packet id registered in `packets.json` but intentionally not modelled
    /// (op/admin-only packets not needed by a survival server). `name` is the
    /// vanilla `minecraft:` path.
    Other { id: i32, name: &'static str },
    /// Packet id not in the vanilla play serverbound table.
    Unknown { id: i32 },
}

/// `ServerboundSetCommandBlockPacket` — `BlockPos | utf8 command | VarInt
/// mode | i8 flags(bit0 track, bit1 conditional, bit2 automatic)`.
/// `CommandBlockEntity.Mode` ordinal: 0 SEQUENCE, 1 AUTO, 2 REDSTONE.
#[derive(Debug, Clone, PartialEq)]
pub struct SetCommandBlock {
    pub pos: BlockPos,
    pub command: String,
    /// `Mode` ordinal (0/1/2).
    pub mode: i32,
    pub track_output: bool,
    pub conditional: bool,
    pub automatic: bool,
}
impl SetCommandBlock {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_COMMAND_BLOCK;
}
impl<'a> Decode<'a> for SetCommandBlock {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let pos = BlockPos::decode(r)?;
        let command = read_utf8(r, 32767)?;
        let mode = read_enum(r, "CommandBlockEntity.Mode", 3, EnumOutOfBounds::Throw)?;
        let flags = i8::decode(r)?;
        Ok(SetCommandBlock {
            pos,
            command,
            mode,
            track_output: flags & 1 != 0,
            conditional: flags & 2 != 0,
            automatic: flags & 4 != 0,
        })
    }
}

/// `ServerboundSetCommandMinecartPacket` — `VarInt entity | utf8 command |
/// bool trackOutput`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetCommandMinecart {
    pub entity: i32,
    pub command: String,
    pub track_output: bool,
}
impl SetCommandMinecart {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_COMMAND_MINECART;
}
impl<'a> Decode<'a> for SetCommandMinecart {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SetCommandMinecart {
            entity: VarInt::decode(r)?.0,
            command: read_utf8(r, 32767)?,
            track_output: bool::decode(r)?,
        })
    }
}

/// `ServerboundSetGameRulePacket` — `List<Entry>` where each entry is
/// `VarInt game_rule_id | utf8 value` (Minecraft 26.4.1, protocol 779).
#[derive(Debug, Clone, PartialEq)]
pub struct SetGameRule {
    pub entries: Vec<SetGameRuleEntry>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct SetGameRuleEntry {
    /// Protocol ID in `minecraft:game_rule`.
    pub game_rule_id: i32,
    pub value: String,
}
impl SetGameRule {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_GAME_RULE;
}
impl<'a> Decode<'a> for SetGameRule {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        // The vanilla list has no smaller codec limit than i32::MAX.
        // Each entry needs at least one VarInt byte and one string length prefix.
        let n = read_count(r, i32::MAX as usize)?;
        let max = r.len() / 2;
        if n > max {
            return Err(DecodeError::TooManyElements(n, max));
        }
        let mut entries = Vec::with_capacity(n.min(MAX_INITIAL_LIST_CAPACITY));
        for _ in 0..n {
            entries.push(SetGameRuleEntry {
                game_rule_id: VarInt::decode(r)?.0,
                value: read_utf8(r, 32767)?,
            });
        }
        Ok(SetGameRule { entries })
    }
}

/// `ServerboundSetJigsawBlockPacket` — `BlockPos | Identifier name |
/// Identifier target | Identifier pool | utf8 finalState | utf8 joint |
/// VarInt selectionPriority | VarInt placementPriority`.
/// `joint` = `JigsawBlockEntity.JointType` serialized name (`"aligned"` /
/// `"rollable"`).
#[derive(Debug, Clone, PartialEq)]
pub struct SetJigsawBlock {
    pub pos: BlockPos,
    pub name: Identifier,
    pub target: Identifier,
    pub pool: Identifier,
    pub final_state: String,
    /// `"aligned"` or `"rollable"` (vanilla `JointType` name).
    pub joint: String,
    pub selection_priority: i32,
    pub placement_priority: i32,
}
impl SetJigsawBlock {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_JIGSAW_BLOCK;
}
impl<'a> Decode<'a> for SetJigsawBlock {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SetJigsawBlock {
            pos: BlockPos::decode(r)?,
            name: Identifier::decode(r)?,
            target: Identifier::decode(r)?,
            pool: Identifier::decode(r)?,
            final_state: read_utf8(r, 32767)?,
            joint: read_utf8(r, 32767)?,
            selection_priority: VarInt::decode(r)?.0,
            placement_priority: VarInt::decode(r)?.0,
        })
    }
}

/// `ServerboundSetStructureBlockPacket` — `BlockPos | VarInt updateType |
/// VarInt mode | utf8 name | i8 offset.xyz | i8 size.xyz | VarInt mirror |
/// VarInt rotation | utf8(128) data | f32 integrity | VarLong seed | i8
/// flags`.
/// `UpdateType`/`Mode`/`Mirror`/`Rotation` ordinals; `flags` = bit0
/// ignoreEntities, bit1 showAir, bit2 showBoundingBox, bit3 strict.
/// (game/ServerboundSetStructureBlockPacket)
#[derive(Debug, Clone, PartialEq)]
pub struct SetStructureBlock {
    pub pos: BlockPos,
    /// `StructureBlockEntity.UpdateType` ordinal: 0 UPDATE_DATA, 1 SAVE_AREA,
    /// 2 LOAD_AREA, 3 SCAN_AREA, 4 DETECT_SIZE, 5 DETECT_CORNER, 6
    /// LOAD_STRUCTURE, 7 SAVE_STRUCTURE.
    pub update_type: i32,
    /// `StructureMode` ordinal: 0 SAVE, 1 LOAD, 2 CORNER, 3 DATA.
    pub mode: i32,
    pub name: String,
    /// Offset block pos (clamped to ±48 each axis on decode).
    pub offset: BlockPos,
    /// Size `Vec3i` (clamped to 0..48 each axis on decode).
    pub size: BlockPos,
    /// `Mirror` ordinal: 0 NONE, 1 LEFT_RIGHT, 2 FRONT_BACK.
    pub mirror: i32,
    /// `Rotation` ordinal: 0 NONE, 1 CLOCKWISE_90, 2 CLOCKWISE_180, 3
    /// COUNTERCLOCKWISE_90.
    pub rotation: i32,
    pub data: String,
    pub integrity: f32,
    pub seed: i64,
    pub ignore_entities: bool,
    pub strict: bool,
    pub show_air: bool,
    pub show_bounding_box: bool,
}
impl SetStructureBlock {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_STRUCTURE_BLOCK;
}
impl<'a> Decode<'a> for SetStructureBlock {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let pos = BlockPos::decode(r)?;
        let update_type = read_enum(r, "StructureBlockEntity.UpdateType", 4, EnumOutOfBounds::Throw)?;
        let mode = read_enum(r, "StructureMode", 4, EnumOutOfBounds::Throw)?;
        let name = read_utf8(r, 32767)?;
        let offset = BlockPos {
            x: i8::decode(r)?.clamp(-48, 48) as i32,
            y: i8::decode(r)?.clamp(-48, 48) as i32,
            z: i8::decode(r)?.clamp(-48, 48) as i32,
        };
        let size = BlockPos {
            x: i8::decode(r)?.clamp(0, 48) as i32,
            y: i8::decode(r)?.clamp(0, 48) as i32,
            z: i8::decode(r)?.clamp(0, 48) as i32,
        };
        let mirror = read_enum(r, "Mirror", 3, EnumOutOfBounds::Throw)?;
        let rotation = read_enum(r, "Rotation", 4, EnumOutOfBounds::Wrap)?;
        let data = read_utf8(r, 128)?;
        let integrity = f32::decode(r)?.clamp(0.0, 1.0);
        let seed = VarLong::decode(r)?.0;
        let flags = i8::decode(r)?;
        Ok(SetStructureBlock {
            pos,
            update_type,
            mode,
            name,
            offset,
            size,
            mirror,
            rotation,
            data,
            integrity,
            seed,
            ignore_entities: flags & 1 != 0,
            show_air: flags & 2 != 0,
            show_bounding_box: flags & 4 != 0,
            strict: flags & 8 != 0,
        })
    }
}

/// `ServerboundSetTestBlockPacket` — `BlockPos | VarInt mode | utf8 message`.
/// `TestBlockMode` ordinal: 0 START, 1 LOG, 2 FAIL, 3 ACCEPT.
#[derive(Debug, Clone, PartialEq)]
pub struct SetTestBlock {
    pub pos: BlockPos,
    /// `TestBlockMode` ordinal (idMapper).
    pub mode: i32,
    pub message: String,
}
impl SetTestBlock {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SET_TEST_BLOCK;
}
impl<'a> Decode<'a> for SetTestBlock {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SetTestBlock {
            pos: BlockPos::decode(r)?,
            mode: read_enum(r, "TestBlockMode", 4, EnumOutOfBounds::Zero)?,
            message: read_utf8(r, 32767)?,
        })
    }
}

/// `ServerboundSpectatorActionPacket` (26.2, id 62; replaces the 26.1
/// `spectate_entity` packet, `ServerboundSpectatorActionPacket`).
/// Body = `ByteBufCodecs.OPTIONAL_VAR_INT`: one VarInt where `0` is empty and
/// `n + 1` is entity id `n` (`ByteBufCodecs`, not a presence bool).
/// `None` stops spectating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpectatorAction {
    pub spectate_entity_id: Option<i32>,
}
impl SpectatorAction {
    pub const ID: PacketId = mc_data::packets::play::serverbound::SPECTATOR_ACTION;
}
impl Encode for SpectatorAction {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.spectate_entity_id.map_or(0, |id| id.wrapping_add(1))).encode(out);
    }
}
impl<'a> Decode<'a> for SpectatorAction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let v = VarInt::decode(r)?.0;
        Ok(SpectatorAction { spectate_entity_id: if v == 0 { None } else { Some(v.wrapping_sub(1)) } })
    }
}

/// `ServerboundTestInstanceBlockActionPacket` — `BlockPos | VarInt action |
/// TestInstanceBlockEntity.Data` (`test-instance-block-action` id 65).
/// `Action` ordinal: 0 INIT, 1 QUERY, 2 SET, 3 RESET, 4 SAVE, 5 EXPORT, 6 RUN.
/// `Data` = `Optional<ResourceKey<GameTestInstance>> | Vec3i size |
/// VarInt rotation | bool ignoreEntities | VarInt status | Optional<error msg>`
/// — decoded opaque here (server only needs `pos` + `action`).
#[derive(Debug, Clone, PartialEq)]
pub struct TestInstanceBlockAction {
    pub pos: BlockPos,
    /// `Action` ordinal (idMapper).
    pub action: i32,
    /// Remaining `TestInstanceBlockEntity.Data` bytes (kept opaque — the
    /// fields need registry-aware codecs we don't model; server reads only
    /// pos+action).
    pub data_bytes: Vec<u8>,
}
impl TestInstanceBlockAction {
    pub const ID: PacketId = mc_data::packets::play::serverbound::TEST_INSTANCE_BLOCK_ACTION;
}
impl<'a> Decode<'a> for TestInstanceBlockAction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let pos = BlockPos::decode(r)?;
        let action = read_enum(r, "TestInstanceBlockAction.Action", 7, EnumOutOfBounds::Zero)?;
        let data_bytes = r.to_vec();
        *r = &r[r.len()..];
        Ok(TestInstanceBlockAction { pos, action, data_bytes })
    }
}

impl ServerboundPlay {
    /// `GameProtocols.decode` — packet id + body -> enum.
    pub fn decode(id: i32, body: &[u8]) -> Result<Self, DecodeError> {
        let mut r = body;
        Ok(match id {
            i if i == AcceptTeleportation::ID => ServerboundPlay::AcceptTeleportation(AcceptTeleportation::decode(&mut r)?),
            i if i == Attack::ID => ServerboundPlay::Attack(Attack::decode(&mut r)?),
            i if i == BlockEntityTagQuery::ID => ServerboundPlay::BlockEntityTagQuery(BlockEntityTagQuery::decode(&mut r)?),
            i if i == BundleItemSelected::ID => ServerboundPlay::BundleItemSelected(BundleItemSelected::decode(&mut r)?),
            i if i == ChangeDifficulty::ID => ServerboundPlay::ChangeDifficulty(ChangeDifficulty::decode(&mut r)?),
            i if i == ChangeGameMode::ID => ServerboundPlay::ChangeGameMode(ChangeGameMode::decode(&mut r)?),
            i if i == Chat::ID => ServerboundPlay::Chat(Chat::decode(&mut r)?),
            i if i == ChatAck::ID => ServerboundPlay::ChatAck(ChatAck::decode(&mut r)?),
            i if i == ChatCommand::ID => ServerboundPlay::ChatCommand(ChatCommand::decode(&mut r)?),
            i if i == ChatCommandSigned::ID => ServerboundPlay::ChatCommandSigned(ChatCommandSigned::decode(&mut r)?),
            i if i == ChatSessionUpdate::ID => ServerboundPlay::ChatSessionUpdate(ChatSessionUpdate::decode(&mut r)?),
            i if i == ChunkBatchReceived::ID => ServerboundPlay::ChunkBatchReceived(ChunkBatchReceived::decode(&mut r)?),
            i if i == ClientCommand::ID => ServerboundPlay::ClientCommand(ClientCommand::decode(&mut r)?),
            i if i == ClientInformation::ID => ServerboundPlay::ClientInformation(ClientInformation::decode(&mut r)?),
            i if i == ClientTickEnd::ID => ServerboundPlay::ClientTickEnd(ClientTickEnd::decode(&mut r)?),
            i if i == CommandSuggestion::ID => ServerboundPlay::CommandSuggestion(CommandSuggestion::decode(&mut r)?),
            i if i == ConfigurationAcknowledged::ID => ServerboundPlay::ConfigurationAcknowledged(ConfigurationAcknowledged::decode(&mut r)?),
            i if i == ContainerButtonClick::ID => ServerboundPlay::ContainerButtonClick(ContainerButtonClick::decode(&mut r)?),
            i if i == ContainerClick::ID => ServerboundPlay::ContainerClick(ContainerClick::decode(&mut r)?),
            i if i == ContainerClose::ID => ServerboundPlay::ContainerClose(ContainerClose::decode(&mut r)?),
            i if i == ContainerSlotStateChanged::ID => ServerboundPlay::ContainerSlotStateChanged(ContainerSlotStateChanged::decode(&mut r)?),
            i if i == CookieResponse::ID => ServerboundPlay::CookieResponse(CookieResponse::decode(&mut r)?),
            i if i == CustomClickAction::ID => ServerboundPlay::CustomClickAction(CustomClickAction::decode(&mut r)?),
            i if i == CustomPayload::ID => ServerboundPlay::CustomPayload(CustomPayload::decode(&mut r)?),
            i if i == DebugSubscriptionRequest::ID => ServerboundPlay::DebugSubscriptionRequest(DebugSubscriptionRequest::decode(&mut r)?),
            i if i == EditBook::ID => ServerboundPlay::EditBook(EditBook::decode(&mut r)?),
            i if i == EntityTagQuery::ID => ServerboundPlay::EntityTagQuery(EntityTagQuery::decode(&mut r)?),
            i if i == Interact::ID => ServerboundPlay::Interact(Interact::decode(&mut r)?),
            i if i == JigsawGenerate::ID => ServerboundPlay::JigsawGenerate(JigsawGenerate::decode(&mut r)?),
            i if i == KeepAlive::ID => ServerboundPlay::KeepAlive(KeepAlive::decode(&mut r)?),
            i if i == LockDifficulty::ID => ServerboundPlay::LockDifficulty(LockDifficulty::decode(&mut r)?),
            i if i == MovePlayerPos::ID => ServerboundPlay::MovePlayerPos(MovePlayerPos::decode(&mut r)?),
            i if i == MovePlayerPosRot::ID => ServerboundPlay::MovePlayerPosRot(MovePlayerPosRot::decode(&mut r)?),
            i if i == MovePlayerRot::ID => ServerboundPlay::MovePlayerRot(MovePlayerRot::decode(&mut r)?),
            i if i == MovePlayerStatusOnly::ID => ServerboundPlay::MovePlayerStatusOnly(MovePlayerStatusOnly::decode(&mut r)?),
            i if i == MoveVehicle::ID => ServerboundPlay::MoveVehicle(MoveVehicle::decode(&mut r)?),
            i if i == PaddleBoat::ID => ServerboundPlay::PaddleBoat(PaddleBoat::decode(&mut r)?),
            i if i == PickItemFromBlock::ID => ServerboundPlay::PickItemFromBlock(PickItemFromBlock::decode(&mut r)?),
            i if i == PickItemFromEntity::ID => ServerboundPlay::PickItemFromEntity(PickItemFromEntity::decode(&mut r)?),
            i if i == PingRequest::ID => ServerboundPlay::PingRequest(PingRequest::decode(&mut r)?),
            i if i == PlaceRecipe::ID => ServerboundPlay::PlaceRecipe(PlaceRecipe::decode(&mut r)?),
            i if i == PlayerAbilities::ID => ServerboundPlay::PlayerAbilities(PlayerAbilities::decode(&mut r)?),
            i if i == PlayerAction::ID => ServerboundPlay::PlayerAction(PlayerAction::decode(&mut r)?),
            i if i == PlayerCommand::ID => ServerboundPlay::PlayerCommand(PlayerCommand::decode(&mut r)?),
            i if i == PlayerInput::ID => ServerboundPlay::PlayerInput(PlayerInput::decode(&mut r)?),
            i if i == PlayerLoaded::ID => ServerboundPlay::PlayerLoaded(PlayerLoaded::decode(&mut r)?),
            i if i == Pong::ID => ServerboundPlay::Pong(Pong::decode(&mut r)?),
            i if i == RecipeBookChangeSettings::ID => ServerboundPlay::RecipeBookChangeSettings(RecipeBookChangeSettings::decode(&mut r)?),
            i if i == ResourcePack::ID => ServerboundPlay::ResourcePack(ResourcePack::decode(&mut r)?),
            i if i == RecipeBookSeenRecipe::ID => ServerboundPlay::RecipeBookSeenRecipe(RecipeBookSeenRecipe::decode(&mut r)?),
            i if i == RenameItem::ID => ServerboundPlay::RenameItem(RenameItem::decode(&mut r)?),
            i if i == SeenAdvancements::ID => ServerboundPlay::SeenAdvancements(SeenAdvancements::decode(&mut r)?),
            i if i == SelectTrade::ID => ServerboundPlay::SelectTrade(SelectTrade::decode(&mut r)?),
            i if i == SetBeacon::ID => ServerboundPlay::SetBeacon(SetBeacon::decode(&mut r)?),
            i if i == SetCarriedItem::ID => ServerboundPlay::SetCarriedItem(SetCarriedItem::decode(&mut r)?),
            i if i == SetCommandBlock::ID => ServerboundPlay::SetCommandBlock(SetCommandBlock::decode(&mut r)?),
            i if i == SetCommandMinecart::ID => ServerboundPlay::SetCommandMinecart(SetCommandMinecart::decode(&mut r)?),
            i if i == SetCreativeModeSlot::ID => ServerboundPlay::SetCreativeModeSlot(SetCreativeModeSlot::decode(&mut r)?),
            i if i == SetGameRule::ID => ServerboundPlay::SetGameRule(SetGameRule::decode(&mut r)?),
            i if i == SetJigsawBlock::ID => ServerboundPlay::SetJigsawBlock(SetJigsawBlock::decode(&mut r)?),
            i if i == SetStructureBlock::ID => ServerboundPlay::SetStructureBlock(SetStructureBlock::decode(&mut r)?),
            i if i == SetTestBlock::ID => ServerboundPlay::SetTestBlock(SetTestBlock::decode(&mut r)?),
            i if i == SignUpdate::ID => ServerboundPlay::SignUpdate(SignUpdate::decode(&mut r)?),
            i if i == SpectatorAction::ID => ServerboundPlay::SpectatorAction(SpectatorAction::decode(&mut r)?),
            i if i == Punch::ID => ServerboundPlay::Punch(Punch::decode(&mut r)?),
            i if i == TeleportToEntity::ID => ServerboundPlay::TeleportToEntity(TeleportToEntity::decode(&mut r)?),
            i if i == TestInstanceBlockAction::ID => ServerboundPlay::TestInstanceBlockAction(TestInstanceBlockAction::decode(&mut r)?),
            i if i == UseItem::ID => ServerboundPlay::UseItem(UseItem::decode(&mut r)?),
            i if i == UseItemOn::ID => ServerboundPlay::UseItemOn(UseItemOn::decode(&mut r)?),
            _ => ServerboundPlay::Unknown { id },
        })
    }
}

// ---------------------------------------------------------------------------
// Client-side encoders (fake clients / test harnesses)
// ---------------------------------------------------------------------------
// The server never encodes serverbound packets; these `Encode` impls are the
// exact mirror of the `Decode` impls above so in-process test clients
// (`beichen-testkit`) can drive the real protocol path.

impl Encode for AcceptTeleportation {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
    }
}

impl Encode for Attack {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entity_id).encode(out);
    }
}

impl Encode for Chat {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.message, 256);
        self.time_stamp.encode(out);
        self.salt.encode(out);
        match &self.signature {
            Some(s) => {
                true.encode(out);
                out.extend_from_slice(s);
            }
            None => false.encode(out),
        }
        VarInt(self.last_seen_offset).encode(out);
        write_fixed_bitset(out, &self.last_seen_acknowledged, 20);
        self.last_seen_checksum.encode(out);
    }
}

impl Encode for ChatCommand {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.command, 32767);
    }
}

impl Encode for ChunkBatchReceived {
    fn encode(&self, out: &mut Vec<u8>) {
        self.desired_chunks_per_tick.encode(out);
    }
}

impl Encode for ClientCommand {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.action).encode(out);
    }
}

impl Encode for ClientInformation {
    fn encode(&self, out: &mut Vec<u8>) {
        self.information.encode(out);
    }
}

impl Encode for ClientTickEnd {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Encode for ContainerClick {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.container_id).encode(out);
        VarInt(self.state_id).encode(out);
        self.slot_num.encode(out);
        self.button_num.encode(out);
        VarInt(self.container_input).encode(out);
        VarInt(self.changed_slots.len() as i32).encode(out);
        for (slot, stack) in &self.changed_slots {
            (*slot as i16).encode(out);
            stack.encode(out);
        }
        self.carried_item.encode(out);
    }
}

impl Encode for ContainerClose {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.container_id).encode(out);
    }
}

impl Encode for KeepAlive {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

/// Shared encoder for the four `MovePlayer*` variants: the trailing flags
/// byte packs `on_ground | horizontalCollision<<1`.
fn move_flags(on_ground: bool, horizontal_collision: bool) -> u8 {
    (on_ground as u8) | ((horizontal_collision as u8) << 1)
}

impl Encode for MovePlayerPos {
    fn encode(&self, out: &mut Vec<u8>) {
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        move_flags(self.on_ground, self.horizontal_collision).encode(out);
    }
}

impl Encode for MovePlayerPosRot {
    fn encode(&self, out: &mut Vec<u8>) {
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
        move_flags(self.on_ground, self.horizontal_collision).encode(out);
    }
}

impl Encode for MovePlayerRot {
    fn encode(&self, out: &mut Vec<u8>) {
        self.y_rot.encode(out);
        self.x_rot.encode(out);
        move_flags(self.on_ground, self.horizontal_collision).encode(out);
    }
}

impl Encode for MovePlayerStatusOnly {
    fn encode(&self, out: &mut Vec<u8>) {
        move_flags(self.on_ground, self.horizontal_collision).encode(out);
    }
}

impl Encode for PlayerAbilities {
    fn encode(&self, out: &mut Vec<u8>) {
        // `isFlying` is bit 1 of the flags byte (`writeByte(flags & 2)`).
        ((self.is_flying as i8) << 1).encode(out);
    }
}

impl Encode for PlayerAction {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.action).encode(out);
        self.pos.encode(out);
        self.direction.encode(out);
        VarInt(self.sequence).encode(out);
    }
}

impl Encode for PlayerCommand {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        VarInt(self.action).encode(out);
        VarInt(self.data).encode(out);
    }
}

impl Encode for PlayerInput {
    fn encode(&self, out: &mut Vec<u8>) {
        let f = (self.forward as u8)
            | ((self.backward as u8) << 1)
            | ((self.left as u8) << 2)
            | ((self.right as u8) << 3)
            | ((self.jump as u8) << 4)
            | ((self.shift as u8) << 5)
            | ((self.sprint as u8) << 6);
        f.encode(out);
    }
}

impl Encode for PlayerLoaded {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Encode for Pong {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

impl Encode for SetCarriedItem {
    fn encode(&self, out: &mut Vec<u8>) {
        self.slot.encode(out);
    }
}

impl Encode for SetCreativeModeSlot {
    fn encode(&self, out: &mut Vec<u8>) {
        self.slot_num.encode(out);
        self.item_stack.encode_untrusted(out);
    }
}

impl Encode for Punch {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Encode for UseItem {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.hand).encode(out);
        VarInt(self.sequence).encode(out);
        self.y_rot.encode(out);
        self.x_rot.encode(out);
    }
}

impl Encode for UseItemOn {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.hand).encode(out);
        self.block_hit.encode(out);
        VarInt(self.sequence).encode(out);
    }
}

impl Encode for RenameItem {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.name, 32767);
    }
}

impl Encode for ContainerButtonClick {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.container_id).encode(out);
        VarInt(self.button_id).encode(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_rules_reject_counts_the_bytes_cannot_hold() {
        // VarInt(i32::MAX) with no entries: fails before reserving anything.
        assert!(matches!(
            SetGameRule::decode(&mut &[0xff, 0xff, 0xff, 0xff, 0x07][..]),
            Err(DecodeError::TooManyElements(_, _)),
        ));
        let mut wire = vec![1];
        VarInt(18).encode(&mut wire);
        write_utf8(&mut wire, "true", 32767);
        let mut r = wire.as_slice();
        let rules = SetGameRule::decode(&mut r).unwrap();
        assert_eq!(rules.entries.len(), 1);
        assert_eq!(rules.entries[0].game_rule_id, 18);
        assert_eq!(rules.entries[0].value, "true");
        assert!(r.is_empty());
    }

    #[test]
    fn chat_session_update_caps_public_key_length() {
        // Valid public key at the 512-byte cap decodes cleanly.
        let mut ok_wire = Vec::new();
        uuid::Uuid::nil().encode(&mut ok_wire);
        0i64.encode(&mut ok_wire); // expires_at
        VarInt(512).encode(&mut ok_wire);
        ok_wire.extend_from_slice(&vec![0xAA; 512]);
        VarInt(0).encode(&mut ok_wire); // signature
        let mut r = ok_wire.as_slice();
        let pkt = ChatSessionUpdate::decode(&mut r).expect("512-byte key must decode");
        assert_eq!(pkt.public_key.len(), 512);
        assert!(r.is_empty());

        // Oversized public key (513 bytes) is rejected before allocation.
        let mut bad_wire = Vec::new();
        uuid::Uuid::nil().encode(&mut bad_wire);
        0i64.encode(&mut bad_wire);
        VarInt(513).encode(&mut bad_wire);
        bad_wire.extend_from_slice(&vec![0xBB; 513]);
        VarInt(0).encode(&mut bad_wire);
        assert!(
            matches!(
                ChatSessionUpdate::decode(&mut bad_wire.as_slice()),
                Err(DecodeError::TooManyElements(513, 512))
            ),
            "oversized chat session public key must fail closed"
        );
    }
}
