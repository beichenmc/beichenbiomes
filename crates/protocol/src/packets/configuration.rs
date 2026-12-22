//! Configuration state (protocol 776) — registries, tags, packs before play.
//!
//! Ports `net.minecraft.network.protocol.configuration` plus the shared
//! common/cookie packets (`net.minecraft.network.protocol.common` /
//! `cookie`) that run during configuration (vanilla 26.1.2,
//! `vanilla-reference,common,cookie}/`).

use uuid::Uuid;

use mc_nbt::Tag;

use crate::nbt_helpers::{read_tag, write_tag};
use crate::types::{
    read_count, read_enum, read_utf8, write_count, write_utf8, EnumOutOfBounds, Identifier, VarInt,
};
use crate::{Decode, DecodeError, Encode, PacketId};

// ---------------------------------------------------------------------------
// Shared serverbound value codecs (re-used by play_serverbound)
// ---------------------------------------------------------------------------

/// `ClientInformation` body shared by configuration and play states —
/// `ServerboundClientInformationPacket` (common/ServerboundClientInformation
/// Packet + server/level/ClientInformation:ClientInformation(buf)).
#[derive(Debug, Clone, PartialEq)]
pub struct ClientInformation {
    /// `utf8(16)` e.g. `"en_us"`.
    pub language: String,
    /// `i8` — signed byte, *not* VarInt (`input.readByte()`).
    pub view_distance: i8,
    /// `ChatVisiblity` enum ordinal: 0 FULL, 1 SYSTEM, 2 HIDDEN.
    pub chat_visibility: i32,
    /// bool chatColors.
    pub chat_colors: bool,
    /// `u8` model-customisation bitfield.
    pub model_customisation: u8,
    /// `HumanoidArm` enum ordinal: 0 LEFT, 1 RIGHT.
    pub main_hand: i32,
    /// bool textFilteringEnabled.
    pub text_filtering_enabled: bool,
    /// bool allowsListing (server-list ping player list).
    pub allows_listing: bool,
    /// `ParticleStatus` enum ordinal: 0 ALL, 1 DECREASED, 2 MINIMAL.
    pub particle_status: i32,
}

impl ClientInformation {
    pub fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.language, 16);
        self.view_distance.encode(out);
        VarInt(self.chat_visibility).encode(out);
        self.chat_colors.encode(out);
        self.model_customisation.encode(out);
        VarInt(self.main_hand).encode(out);
        self.text_filtering_enabled.encode(out);
        self.allows_listing.encode(out);
        VarInt(self.particle_status).encode(out);
    }
    pub fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ClientInformation {
            language: read_utf8(r, 16)?,
            view_distance: i8::decode(r)?,
            chat_visibility: read_enum(r, "ChatVisibility", 3, EnumOutOfBounds::Wrap)?,
            chat_colors: bool::decode(r)?,
            model_customisation: u8::decode(r)?,
            main_hand: read_enum(r, "HumanoidArm", 2, EnumOutOfBounds::Zero)?,
            text_filtering_enabled: bool::decode(r)?,
            allows_listing: bool::decode(r)?,
            particle_status: read_enum(r, "ParticleStatus", 3, EnumOutOfBounds::Wrap)?,
        })
    }
}

/// `CustomPacketPayload` wire shape shared by configuration and play:
/// `Identifier channel | payload bytes to EOF`
/// (common/{Clientbound,Serverbound}CustomPayloadPacket; serverbound cap
/// 32767 bytes, clientbound cap 1_048_576 bytes). `BrandPayload` is the only
/// registered type — its body is just `utf8 brand`; keep raw bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomPayload {
    pub channel: Identifier,
    /// Everything after the channel identifier to end-of-packet.
    pub data: Vec<u8>,
}

impl CustomPayload {
    pub fn encode(&self, out: &mut Vec<u8>) {
        self.channel.encode(out);
        out.extend_from_slice(&self.data);
    }
    pub fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let channel = Identifier::decode(r)?;
        let data = r.to_vec();
        *r = &r[r.len()..];
        Ok(CustomPayload { channel, data })
    }
}

/// `KeepAlive` id echo — `common/{Clientbound,Serverbound}KeepAlivePacket`
/// (`i64` on the wire).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepAlive {
    pub id: i64,
}

impl Encode for KeepAlive {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}
impl<'a> Decode<'a> for KeepAlive {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(KeepAlive { id: i64::decode(r)? })
    }
}

/// `Ping`/`Pong` — `i32` id (common/{ClientboundPing,ServerboundPong}Packet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ping {
    pub id: i32,
}
impl Encode for Ping {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pong {
    pub id: i32,
}
impl<'a> Decode<'a> for Pong {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Pong { id: i32::decode(r)? })
    }
}

/// `KnownPack` — three `utf8` strings (namespace, id, version)
/// (server/packs/repository/KnownPack:STREAM_CODEC).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KnownPack {
    pub namespace: String,
    pub id: String,
    pub version: String,
}

impl Encode for KnownPack {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.namespace, 32767);
        write_utf8(out, &self.id, 32767);
        write_utf8(out, &self.version, 32767);
    }
}
impl<'a> Decode<'a> for KnownPack {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(KnownPack {
            namespace: read_utf8(r, 32767)?,
            id: read_utf8(r, 32767)?,
            version: read_utf8(r, 32767)?,
        })
    }
}

/// `ResourcePack` serverbound action ordinal
/// (common/ServerboundResourcePackPacket:Action enum order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourcePack {
    pub id: Uuid,
    /// 0 SUCCESSFULLY_LOADED, 1 DECLINED, 2 FAILED_DOWNLOAD, 3 ACCEPTED,
    /// 4 DOWNLOADED, 5 INVALID_URL, 6 FAILED_RELOAD, 7 DISCARDED.
    pub action: i32,
}

impl<'a> Decode<'a> for ResourcePack {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ResourcePack { id: Uuid::decode(r)?, action: VarInt::decode(r)?.0 })
    }
}

/// `ServerboundCookieResponsePacket` — `Identifier key | nullable(byte[]
/// payload<=5120)` (cookie/ServerboundCookieResponsePacket +
/// common/ClientboundStoreCookiePacket:PAYLOAD_STREAM_CODEC).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieResponse {
    pub key: Identifier,
    pub payload: Option<Vec<u8>>,
}

impl CookieResponse {
    pub const MAX_PAYLOAD: usize = 5120;
}

impl<'a> Decode<'a> for CookieResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let key = Identifier::decode(r)?;
        let payload = if bool::decode(r)? {
            let n = VarInt::decode(r)?.0;
            if n < 0 || n as usize > Self::MAX_PAYLOAD {
                return Err(DecodeError::InvalidLength { len: n, max: Self::MAX_PAYLOAD as i32 });
            }
            let n = n as usize;
            if r.len() < n {
                return Err(DecodeError::UnexpectedEof { needed: n, remaining: r.len() });
            }
            let b = r[..n].to_vec();
            *r = &r[n..];
            Some(b)
        } else {
            None
        };
        Ok(CookieResponse { key, payload })
    }
}

/// `ServerboundCustomClickActionPacket` — `Identifier id | lengthPrefixed
/// (65536) optionalTag` (common/ServerboundCustomClickActionPacket).
/// `optionalTagCodec` = `FriendlyByteBuf.readNbt`: one network NBT tag whose
/// type byte `0` (End) means "no payload" (`ByteBufCodecs`).
/// There is no separate presence flag: a client sending `{}` writes
/// `0x0A 0x00`, which a flag reading took for "present" + an End root.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomClickAction {
    pub id: Identifier,
    /// Raw NBT bytes of the tag payload (already length-stripped).
    pub payload: Option<Vec<u8>>,
}

impl<'a> Decode<'a> for CustomClickAction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = Identifier::decode(r)?;
        // ByteBufCodecs.lengthPrefixed(65536) reads VarInt len + that many bytes.
        let len = VarInt::decode(r)?.0;
        if len < 0 || len as usize > 65536 {
            return Err(DecodeError::InvalidLength { len, max: 65536 });
        }
        let len = len as usize;
        if r.len() < len {
            return Err(DecodeError::UnexpectedEof { needed: len, remaining: r.len() });
        }
        let bytes = &r[..len];
        let payload = if bytes.is_empty() {
            None
        } else {
            let mut inner = bytes;
            if inner[0] == 0 {
                None
            } else {
                let tag = read_tag(&mut inner)?;
                let mut out = Vec::new();
                write_tag(&tag, &mut out);
                Some(out)
            }
        };
        *r = &r[len..];
        Ok(CustomClickAction { id, payload })
    }
}

// ---------------------------------------------------------------------------
// Clientbound
// ---------------------------------------------------------------------------

/// `ClientboundCookieRequestPacket` — `Identifier key`
/// (cookie/ClientboundCookieRequestPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieRequest {
    pub key: Identifier,
}
impl CookieRequest {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::COOKIE_REQUEST;
}
impl Encode for CookieRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key.encode(out);
    }
}

/// `ClientboundCustomPayloadPacket` (configuration) — `CustomPacketPayload`.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomPayloadC2S(pub CustomPayload);
impl CustomPayloadC2S {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::CUSTOM_PAYLOAD;
}
impl Encode for CustomPayloadC2S {
    fn encode(&self, out: &mut Vec<u8>) {
        self.0.encode(out);
    }
}

/// `ClientboundDisconnectPacket` — `Component reason` as NBT
/// (`ComponentSerialization.TRUSTED_CONTEXT_FREE_STREAM_CODEC` =
/// `fromCodecTrusted(ComponentSerialization.CODEC)`; network NBT form, i.e.
/// no length prefix). We store the decoded `Text` and re-encode to a
/// `Compound` on the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct Disconnect {
    pub reason: crate::text::Text,
}
impl Disconnect {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::DISCONNECT;
}
impl Encode for Disconnect {
    fn encode(&self, out: &mut Vec<u8>) {
        self.reason.encode(out);
    }
}

/// `ClientboundFinishConfigurationPacket` — unit packet
/// (configuration/ClientboundFinishConfigurationPacket:
/// `StreamCodec.unit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FinishConfiguration;
impl FinishConfiguration {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::FINISH_CONFIGURATION;
}
impl Encode for FinishConfiguration {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

/// `ClientboundKeepAlivePacket` — `i64 id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientboundKeepAlive {
    pub id: i64,
}
impl ClientboundKeepAlive {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::KEEP_ALIVE;
}
impl Encode for ClientboundKeepAlive {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

/// `ClientboundPingPacket` — `i32 id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientboundPing {
    pub id: i32,
}
impl ClientboundPing {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::PING;
}
impl Encode for ClientboundPing {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

/// `ClientboundResetChatPacket` — unit packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResetChat;
impl ResetChat {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::RESET_CHAT;
}
impl Encode for ResetChat {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

/// `ClientboundRegistryDataPacket` — `registry Identifier | list(entries)`
/// where each entry is `Identifier id | Optional<Tag> data`
/// (configuration/ClientboundRegistryDataPacket +
/// core/RegistrySynchronization:PackedRegistryEntry).
/// `data` = `None` when the entry is covered by a `KnownPack` the client
/// acknowledged.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistryData {
    /// `ResourceKey` of the registry, e.g. `minecraft:dimension_type`.
    pub registry: Identifier,
    pub entries: Vec<RegistryEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RegistryEntry {
    pub id: Identifier,
    /// `None` = skip contents (known pack covers it); `Some(tag)` = full
    /// serialized element (vanilla `Optional<Tag>` = bool + TAG codec).
    pub data: Option<Tag>,
}

impl RegistryData {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::REGISTRY_DATA;
}
impl Encode for RegistryData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.registry.encode(out);
        write_count(out, self.entries.len(), usize::MAX);
        for e in &self.entries {
            e.id.encode(out);
            // ByteBufCodecs.optional(TAG) = bool + TAG.
            match &e.data {
                Some(tag) => {
                    true.encode(out);
                    write_tag(tag, out);
                }
                None => false.encode(out),
            }
        }
    }
}

/// `ClientboundResourcePackPopPacket` — `Optional<UUID id>`
/// (common/ClientboundResourcePackPopPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct ResourcePackPop {
    pub id: Option<Uuid>,
}
impl ResourcePackPop {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::RESOURCE_PACK_POP;
}
impl Encode for ResourcePackPop {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

/// `ClientboundResourcePackPushPacket` — `UUID id | utf8 url | utf8(40) hash
/// | bool required | Optional<Component> prompt`
/// (common/ClientboundResourcePackPushPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct ResourcePackPush {
    pub id: Uuid,
    pub url: String,
    pub hash: String,
    pub required: bool,
    pub prompt: Option<crate::text::Text>,
}
impl ResourcePackPush {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::RESOURCE_PACK_PUSH;
    pub const MAX_HASH_LEN: usize = 40;
}
impl Encode for ResourcePackPush {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        write_utf8(out, &self.url, 32767);
        write_utf8(out, &self.hash, Self::MAX_HASH_LEN);
        self.required.encode(out);
        self.prompt.encode(out);
    }
}

/// Client-side mirror of [`ResourcePackPush`]'s `Encode` (test clients read the push).
impl<'a> Decode<'a> for ResourcePackPush {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = Uuid::decode(r)?;
        let url = String::decode(r)?;
        let hash = read_utf8(r, Self::MAX_HASH_LEN)?;
        let required = bool::decode(r)?;
        let prompt = if bool::decode(r)? { Some(crate::text::Text::decode(r)?) } else { None };
        Ok(ResourcePackPush { id, url, hash, required, prompt })
    }
}

/// `ClientboundStoreCookiePacket` — `Identifier key | byteArray(5120) payload`
/// (common/ClientboundStoreCookiePacket).
#[derive(Debug, Clone, PartialEq)]
pub struct StoreCookie {
    pub key: Identifier,
    pub payload: Vec<u8>,
}
impl StoreCookie {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::STORE_COOKIE;
    pub const MAX_PAYLOAD: usize = 5120;
}
impl Encode for StoreCookie {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key.encode(out);
        VarInt(self.payload.len() as i32).encode(out);
        out.extend_from_slice(&self.payload);
    }
}

/// `ClientboundTransferPacket` (26.4) — `utf8 host | VarInt port | map(utf8, utf8) properties`.
#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub host: String,
    pub port: i32,
    pub properties: Vec<(String, String)>,
}
impl Transfer {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::TRANSFER;
}
impl Encode for Transfer {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.host, 32767);
        VarInt(self.port).encode(out);
        VarInt(self.properties.len() as i32).encode(out);
        for (k, v) in &self.properties {
            write_utf8(out, k, 32767);
            write_utf8(out, v, 32767);
        }
    }
}

/// `ClientboundUpdateEnabledFeaturesPacket` — `Set<Identifier>` =
/// `VarInt count + Identifier*` (configuration/ClientboundUpdateEnabled
/// FeaturesPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateEnabledFeatures {
    pub features: Vec<Identifier>,
}
impl UpdateEnabledFeatures {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::UPDATE_ENABLED_FEATURES;
}
impl Encode for UpdateEnabledFeatures {
    fn encode(&self, out: &mut Vec<u8>) {
        write_count(out, self.features.len(), usize::MAX);
        for f in &self.features {
            f.encode(out);
        }
    }
}

/// `ClientboundUpdateTagsPacket` — `Map<registryKey, Map<tagId, ids[]>>`:
/// `VarInt mapLen | (Identifier registry | VarInt tagCount | (Identifier
/// tagName | VarInt idCount | VarInt id*)* )*`
/// (common/ClientboundUpdateTagsPacket +
/// tags/TagNetworkSerialization:NetworkPayload).
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateTags {
    /// Ordered registry→tags map (`FriendlyByteBuf.readMap` order = wire order).
    /// Each pair is `(registry key Identifier, Vec<(tag Identifier, ids)>)`.
    pub tags: Vec<(Identifier, Vec<(Identifier, Vec<i32>)>)>,
}
impl UpdateTags {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::UPDATE_TAGS;
}
impl Encode for UpdateTags {
    fn encode(&self, out: &mut Vec<u8>) {
        write_count(out, self.tags.len(), usize::MAX);
        for (registry, entries) in &self.tags {
            registry.encode(out);
            write_count(out, entries.len(), usize::MAX);
            for (tag_name, ids) in entries {
                tag_name.encode(out);
                write_count(out, ids.len(), usize::MAX);
                for id in ids {
                    VarInt(*id).encode(out);
                }
            }
        }
    }
}

/// `ClientboundSelectKnownPacks` — `List<KnownPack>`
/// (configuration/ClientboundSelectKnownPacks).
#[derive(Debug, Clone, PartialEq)]
pub struct SelectKnownPacks {
    pub known_packs: Vec<KnownPack>,
}
impl SelectKnownPacks {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::SELECT_KNOWN_PACKS;
}
impl Encode for SelectKnownPacks {
    fn encode(&self, out: &mut Vec<u8>) {
        write_count(out, self.known_packs.len(), usize::MAX);
        for p in &self.known_packs {
            p.encode(out);
        }
    }
}

/// `ClientboundCustomReportDetailsPacket` — `Map<String,String>` (32 max)
/// (common/ClientboundCustomReportDetailsPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomReportDetails {
    /// Ordered (key, value) pairs; `HashMap` in vanilla.
    pub details: Vec<(String, String)>,
}
impl CustomReportDetails {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::CUSTOM_REPORT_DETAILS;
}
impl Encode for CustomReportDetails {
    fn encode(&self, out: &mut Vec<u8>) {
        write_count(out, self.details.len(), 32);
        for (k, v) in &self.details {
            write_utf8(out, k, 128);
            write_utf8(out, v, 4096);
        }
    }
}

/// `ClientboundServerLinksPacket` — `List<UntrustedEntry>`
/// (common/ClientboundServerLinksPacket + server/ServerLinks:
/// `Either<KnownLinkType, Component> type | utf8 link`).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerLinks {
    pub entries: Vec<ServerLinkEntry>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ServerLinkEntry {
    /// `Either`: left = known type id (0..10), right = custom `Text` label.
    pub label: ServerLinkLabel,
    pub link: String,
}
#[derive(Debug, Clone, PartialEq)]
pub enum ServerLinkLabel {
    /// `KnownLinkType` id 0..9 (see ServerLinks enum).
    Known(i32),
    /// `Component` label (NBT network form).
    Custom(crate::text::Text),
}
impl ServerLinks {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::SERVER_LINKS;
}
impl Encode for ServerLinks {
    fn encode(&self, out: &mut Vec<u8>) {
        write_count(out, self.entries.len(), usize::MAX);
        for e in &self.entries {
            match &e.label {
                ServerLinkLabel::Known(id) => {
                    true.encode(out);
                    VarInt(*id).encode(out);
                }
                ServerLinkLabel::Custom(text) => {
                    false.encode(out);
                    text.encode(out);
                }
            }
            write_utf8(out, &e.link, 32767);
        }
    }
}

/// `ClientboundClearDialogPacket` — unit packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearDialog;
impl ClearDialog {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::CLEAR_DIALOG;
}
impl Encode for ClearDialog {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

/// `ClientboundShowDialogPacket` — `Holder<Dialog>` (configuration uses
/// `CONTEXT_FREE_STREAM_CODEC` = direct Dialog codec, no registry reference;
/// `Dialog.CONTEXT_FREE_STREAM_CODEC` = `fromCodecTrusted(DIRECT_CODEC)`,
/// network NBT). We keep the raw encoded bytes — the server never sends
/// dialogs, and the codec is opaque.
#[derive(Debug, Clone, PartialEq)]
pub struct ShowDialog {
    /// Raw `Dialog` NBT-bytes (Tag on the wire, nameless root).
    pub dialog_bytes: Vec<u8>,
}
impl ShowDialog {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::SHOW_DIALOG;
}
impl Encode for ShowDialog {
    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.dialog_bytes);
    }
}

/// `ClientboundCodeOfConductPacket` — `utf8 codeOfConduct`
/// (configuration/ClientboundCodeOfConductPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct CodeOfConduct {
    pub code_of_conduct: String,
}
impl CodeOfConduct {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::CODE_OF_CONDUCT;
}
impl Encode for CodeOfConduct {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.code_of_conduct, 32767);
    }
}

/// `ClientboundPostEffectsPacket` — new in 26.3, configuration phase.
///
/// `VarInt count` + that many `Identifier`s
/// (`ClientboundPostEffectsPacket.STREAM_CODEC` =
/// `Identifier.STREAM_CODEC.apply(ByteBufCodecs.list())`,
/// `ClientboundPostEffectsPacket`). It is the common packet the
/// client uses to learn which post-processing effects the world enables;
/// vanilla's dedicated server sends it with the world's list, which we leave
/// empty (nothing in a vanilla survival world enables one).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PostEffects {
    pub post_effects: Vec<Identifier>,
}
impl PostEffects {
    pub const ID: PacketId = mc_data::packets::configuration::clientbound::POST_EFFECTS;
    /// Play-state id (`GameProtocols`); the player's `/posteffect` list is sent with it.
    pub const PLAY_ID: PacketId = mc_data::packets::play::clientbound::POST_EFFECTS;
}
impl Encode for PostEffects {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.post_effects.len() as i32).encode(out);
        for id in &self.post_effects {
            id.encode(out);
        }
    }
}
impl<'a> Decode<'a> for PostEffects {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        if n < 0 {
            return Err(DecodeError::InvalidLength { len: n, max: i32::MAX });
        }
        let mut post_effects = Vec::with_capacity((n as usize).min(r.len()));
        for _ in 0..n {
            post_effects.push(Identifier::decode(r)?);
        }
        Ok(PostEffects { post_effects })
    }
}

// ---------------------------------------------------------------------------
// Serverbound
// ---------------------------------------------------------------------------

/// `ServerboundClientInformationPacket` — shared [`ClientInformation`].
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundClientInformation {
    pub information: ClientInformation,
}
impl ServerboundClientInformation {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::CLIENT_INFORMATION;
}
impl<'a> Decode<'a> for ServerboundClientInformation {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ServerboundClientInformation { information: ClientInformation::decode(r)? })
    }
}

/// `ServerboundCookieResponsePacket` (configuration id) — same wire shape as
/// [`CookieResponse`] but a different packet id; keep a separate struct so
/// callers know which state it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundCookieResponse {
    pub key: Identifier,
    pub payload: Option<Vec<u8>>,
}
impl ServerboundCookieResponse {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::COOKIE_RESPONSE;
}
impl<'a> Decode<'a> for ServerboundCookieResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let c = CookieResponse::decode(r)?;
        Ok(ServerboundCookieResponse { key: c.key, payload: c.payload })
    }
}

/// `ServerboundCustomPayloadPacket` — `Identifier channel | bytes to EOF`
/// (common/ServerboundCustomPayloadPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundCustomPayload {
    pub payload: CustomPayload,
}
impl ServerboundCustomPayload {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::CUSTOM_PAYLOAD;
    /// `DiscardedPayload.codec(id, 32767)` (`ServerboundCustomPayloadPacket`).
    pub const MAX_PAYLOAD: usize = 32767;
}
impl<'a> Decode<'a> for ServerboundCustomPayload {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let channel = Identifier::decode(r)?;
        if r.len() > Self::MAX_PAYLOAD {
            return Err(DecodeError::InvalidLength { len: r.len() as i32, max: Self::MAX_PAYLOAD as i32 });
        }
        let data = r.to_vec();
        *r = &r[r.len()..];
        Ok(ServerboundCustomPayload { payload: CustomPayload { channel, data } })
    }
}

/// `ServerboundFinishConfigurationPacket` — unit packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServerboundFinishConfiguration;
impl ServerboundFinishConfiguration {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::FINISH_CONFIGURATION;
}
impl<'a> Decode<'a> for ServerboundFinishConfiguration {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ServerboundFinishConfiguration)
    }
}

/// `ServerboundKeepAlivePacket` — `i64 id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundKeepAlive {
    pub id: i64,
}
impl ServerboundKeepAlive {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::KEEP_ALIVE;
}
impl<'a> Decode<'a> for ServerboundKeepAlive {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ServerboundKeepAlive { id: i64::decode(r)? })
    }
}

/// `ServerboundPongPacket` — `i32 id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerboundPong {
    pub id: i32,
}
impl ServerboundPong {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::PONG;
}
impl<'a> Decode<'a> for ServerboundPong {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ServerboundPong { id: i32::decode(r)? })
    }
}

/// `ServerboundResourcePackPacket` — `uuid id | VarInt action`.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundResourcePack {
    pub id: Uuid,
    /// `Action` ordinal — see [`ResourcePack`].
    pub action: i32,
}
impl ServerboundResourcePack {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::RESOURCE_PACK;
}
impl<'a> Decode<'a> for ServerboundResourcePack {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ServerboundResourcePack { id: Uuid::decode(r)?, action: read_enum(r, "ResourcePack.Action", 8, EnumOutOfBounds::Throw)? })
    }
}

/// `ServerboundResourcePackPacket.Action` ordinals
/// (`common/ServerboundResourcePackPacket`, enum order).
/// `is_terminal` is everything but ACCEPTED/DOWNLOADED.
pub mod resource_pack_action {
    pub const SUCCESSFULLY_LOADED: i32 = 0;
    pub const DECLINED: i32 = 1;
    pub const FAILED_DOWNLOAD: i32 = 2;
    pub const ACCEPTED: i32 = 3;
    pub const DOWNLOADED: i32 = 4;
    pub const INVALID_URL: i32 = 5;
    pub const FAILED_RELOAD: i32 = 6;
    pub const DISCARDED: i32 = 7;

    /// `Action.isTerminal` (`ServerboundResourcePackPacket`).
    pub fn is_terminal(action: i32) -> bool {
        action != ACCEPTED && action != DOWNLOADED
    }
}

/// Client-side mirror of the `Decode` above (test clients answer a push).
impl Encode for ServerboundResourcePack {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        VarInt(self.action).encode(out);
    }
}

/// `ServerboundSelectKnownPacks` — `List<KnownPack>(64)`
/// (configuration/ServerboundSelectKnownPacks — serverbound caps at 64).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundSelectKnownPacks {
    pub known_packs: Vec<KnownPack>,
}
impl ServerboundSelectKnownPacks {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::SELECT_KNOWN_PACKS;
    pub const MAX_PACKS: usize = 64;
}
impl<'a> Decode<'a> for ServerboundSelectKnownPacks {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = read_count(r, Self::MAX_PACKS)?;
        let mut packs = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            packs.push(KnownPack::decode(r)?);
        }
        Ok(ServerboundSelectKnownPacks { known_packs: packs })
    }
}

/// `ServerboundCustomClickActionPacket` — `Identifier id | lengthPrefixed
/// optional<Tag> payload`.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerboundCustomClickAction {
    pub id: Identifier,
    /// Raw tag bytes (already unwrapped from the length prefix + bool flag).
    /// `None` = client sent an absent optional (empty tag list).
    pub payload: Option<Vec<u8>>,
}
impl ServerboundCustomClickAction {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::CUSTOM_CLICK_ACTION;
}
impl<'a> Decode<'a> for ServerboundCustomClickAction {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let c = CustomClickAction::decode(r)?;
        Ok(ServerboundCustomClickAction { id: c.id, payload: c.payload })
    }
}

/// `ServerboundAcceptCodeOfConductPacket` — unit packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AcceptCodeOfConduct;
impl AcceptCodeOfConduct {
    pub const ID: PacketId = mc_data::packets::configuration::serverbound::ACCEPT_CODE_OF_CONDUCT;
}
impl<'a> Decode<'a> for AcceptCodeOfConduct {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(AcceptCodeOfConduct)
    }
}

/// Serverbound configuration packets in `ConfigurationProtocols` (serverbound
/// side).
#[derive(Debug)]
pub enum ServerboundConfiguration {
    ClientInformation(ServerboundClientInformation),
    CookieResponse(ServerboundCookieResponse),
    CustomPayload(ServerboundCustomPayload),
    FinishConfiguration(ServerboundFinishConfiguration),
    KeepAlive(ServerboundKeepAlive),
    Pong(ServerboundPong),
    ResourcePack(ServerboundResourcePack),
    SelectKnownPacks(ServerboundSelectKnownPacks),
    CustomClickAction(ServerboundCustomClickAction),
    AcceptCodeOfConduct(AcceptCodeOfConduct),
}

impl ServerboundConfiguration {
    /// `ConfigurationProtocols.decode` — read packet id + body.
    pub fn decode(id: i32, body: &[u8]) -> Result<Self, DecodeError> {
        let mut r = body;
        Ok(match id {
            i if i == ServerboundClientInformation::ID => {
                ServerboundConfiguration::ClientInformation(ServerboundClientInformation::decode(&mut r)?)
            }
            i if i == ServerboundCookieResponse::ID => {
                ServerboundConfiguration::CookieResponse(ServerboundCookieResponse::decode(&mut r)?)
            }
            i if i == ServerboundCustomPayload::ID => {
                ServerboundConfiguration::CustomPayload(ServerboundCustomPayload::decode(&mut r)?)
            }
            i if i == ServerboundFinishConfiguration::ID => {
                ServerboundConfiguration::FinishConfiguration(ServerboundFinishConfiguration::decode(&mut r)?)
            }
            i if i == ServerboundKeepAlive::ID => {
                ServerboundConfiguration::KeepAlive(ServerboundKeepAlive::decode(&mut r)?)
            }
            i if i == ServerboundPong::ID => {
                ServerboundConfiguration::Pong(ServerboundPong::decode(&mut r)?)
            }
            i if i == ServerboundResourcePack::ID => {
                ServerboundConfiguration::ResourcePack(ServerboundResourcePack::decode(&mut r)?)
            }
            i if i == ServerboundSelectKnownPacks::ID => {
                ServerboundConfiguration::SelectKnownPacks(ServerboundSelectKnownPacks::decode(&mut r)?)
            }
            i if i == ServerboundCustomClickAction::ID => {
                ServerboundConfiguration::CustomClickAction(ServerboundCustomClickAction::decode(&mut r)?)
            }
            i if i == AcceptCodeOfConduct::ID => {
                ServerboundConfiguration::AcceptCodeOfConduct(AcceptCodeOfConduct::decode(&mut r)?)
            }
            // `IdDispatchCodec.decode` throws for an unregistered id
            // (`IdDispatchCodec`).
            _ => return Err(DecodeError::UnknownPacket(id, "configuration")),
        })
    }
}

// ---------------------------------------------------------------------------
// Client-side encoders (fake clients / test harnesses)
// ---------------------------------------------------------------------------
// Mirrors of the `Decode` impls above so in-process clients can drive the
// real configuration handshake.

impl Encode for ServerboundClientInformation {
    fn encode(&self, out: &mut Vec<u8>) {
        self.information.encode(out);
    }
}

impl Encode for ServerboundCustomPayload {
    fn encode(&self, out: &mut Vec<u8>) {
        self.payload.encode(out);
    }
}

impl Encode for ServerboundFinishConfiguration {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Encode for ServerboundKeepAlive {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

impl Encode for ServerboundPong {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
    }
}

impl Encode for ServerboundSelectKnownPacks {
    fn encode(&self, out: &mut Vec<u8>) {
        write_count(out, self.known_packs.len(), usize::MAX);
        for p in &self.known_packs {
            p.encode(out);
        }
    }
}

// Clientbound decoders (client-side of the configuration flow).

impl Decode<'_> for SelectKnownPacks {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let n = read_count(r, usize::MAX)?;
        let mut packs = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            packs.push(KnownPack::decode(r)?);
        }
        Ok(SelectKnownPacks { known_packs: packs })
    }
}

impl Decode<'_> for FinishConfiguration {
    fn decode(_r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(FinishConfiguration)
    }
}

impl Decode<'_> for ClientboundKeepAlive {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ClientboundKeepAlive { id: i64::decode(r)? })
    }
}

impl Decode<'_> for ClientboundPing {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ClientboundPing { id: i32::decode(r)? })
    }
}

impl Decode<'_> for Disconnect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Disconnect { reason: crate::text::Text::decode(r)? })
    }
}

impl Decode<'_> for UpdateEnabledFeatures {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let n = read_count(r, 64)?;
        let mut features = Vec::with_capacity(n.min(r.len()));
        for _ in 0..n {
            features.push(Identifier::decode(r)?);
        }
        Ok(UpdateEnabledFeatures { features })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom_payload_wire(data_len: usize) -> Vec<u8> {
        let mut wire = Vec::new();
        "minecraft:brand".parse::<Identifier>().unwrap().encode(&mut wire);
        wire.extend(vec![b'x'; data_len]);
        wire
    }

    /// `ServerboundCustomPayloadPacket` caps the payload at 32767 bytes (`DiscardedPayload.codec(id, 32767)`,
    /// `ServerboundCustomPayloadPacket`). The configuration decode used to copy any length to the end of
    /// the frame, up to the 8 MiB frame cap, on the connection task before play.
    #[test]
    fn serverbound_config_custom_payload_is_capped_at_32767() {
        let at_cap = custom_payload_wire(32767);
        let mut r: &[u8] = &at_cap;
        assert_eq!(ServerboundCustomPayload::decode(&mut r).unwrap().payload.data.len(), 32767);

        let over = custom_payload_wire(32768);
        assert!(ServerboundCustomPayload::decode(&mut &over[..]).is_err());
    }
}
