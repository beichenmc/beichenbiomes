//! Clientbound play packets: chat, titles, HUD, scoreboard, teams, world
//! border, command graph + suggestions, and misc server/UI signaling.
//!
//! Ports `net.minecraft.network.protocol.game.Clientbound*Packet` (vanilla
//! 26.1.2, `vanilla-reference`) plus the
//! play-state common packets in `net.minecraft.network.protocol.common`.
//! Every packet is a struct with public fields implementing [`Encode`]; the
//! packet id (VarInt head) is NOT written by `encode` — see
//! `packets::encode_packet` (owned by p1-packets-1) — and each packet exposes
//! `const ID: PacketId` matching
//! `mc_data::packets::play::clientbound::*` (protocol 776).
//!
//! Encoding conventions follow `play_clientbound_world.rs`: `VarInt`/`VarLong`
//! heads for enums (`writeEnum`), optionals as bool flag + value, components
//! as network NBT via [`Text`], and registry entries as raw VarInt ids or
//! `+1`-offset holder ids ([`RegistryHolder`]).

use bytes::Bytes;
use uuid::Uuid;

use crate::item::{HolderSet, ItemStackTemplate, RegistryHolder};
use crate::nbt_helpers::write_compound;
use crate::text::{decode_style_nbt, encode_style_nbt, Style, Text};
use crate::types::{
    read_byte_array, read_utf8, write_byte_array, write_utf8, BitSet, Identifier, Instant, VarInt, VarLong,
};
use crate::{Decode, DecodeError, Encode, PacketId};

// ---------------------------------------------------------------------------
// Shared field codecs
// ---------------------------------------------------------------------------

/// `FriendlyByteBuf.writeEnum` / `readEnum`: VarInt ordinal.
fn write_enum(out: &mut Vec<u8>, ordinal: i32) {
    VarInt(ordinal).encode(out);
}

fn read_enum(r: &mut &[u8], what: &'static str, max: i32) -> Result<i32, DecodeError> {
    let v = VarInt::decode(r)?.0;
    if !(0..=max).contains(&v) {
        return Err(DecodeError::InvalidEnum { what, id: v });
    }
    Ok(v)
}

/// `writeNullable`/`readNullable` (`Option<Component>`): bool flag + value.
fn write_opt_text(out: &mut Vec<u8>, text: &Option<Text>) {
    match text {
        Some(t) => {
            true.encode(out);
            t.encode(out);
        }
        None => false.encode(out),
    }
}

fn read_opt_text(r: &mut &[u8]) -> Result<Option<Text>, DecodeError> {
    Ok(if bool::decode(r)? { Some(Text::decode(r)?) } else { None })
}

fn write_opt_ident(out: &mut Vec<u8>, id: &Option<Identifier>) {
    match id {
        Some(i) => {
            true.encode(out);
            i.encode(out);
        }
        None => false.encode(out),
    }
}

/// Write `n` raw bytes (no length prefix).
fn write_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
}

// ---------------------------------------------------------------------------
// Chat / titles / HUD
// ---------------------------------------------------------------------------

/// `ClientboundSystemChatPacket`: `Component content` + `bool overlay`
/// (`overlay` = action-bar rendering).
#[derive(Debug, Clone, PartialEq)]
pub struct SystemChat {
    pub content: Text,
    pub overlay: bool,
}

impl Encode for SystemChat {
    fn encode(&self, out: &mut Vec<u8>) {
        self.content.encode(out);
        self.overlay.encode(out);
    }
}

impl SystemChat {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SYSTEM_CHAT;
}

/// `ChatTypeDecoration` (`ChatTypeDecoration.STREAM_CODEC`):
/// `String translationKey`, `List<Parameter> parameters` (VarInt ids
/// sender=0/target=1/content=2), `Style style` as an NBT compound.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatDecoration {
    pub translation_key: String,
    /// `ChatTypeDecoration.Parameter` ids (0 sender, 1 target, 2 content).
    pub parameters: Vec<i32>,
    pub style: Style,
}

impl ChatDecoration {
    pub const PARAM_SENDER: i32 = 0;
    pub const PARAM_TARGET: i32 = 1;
    pub const PARAM_CONTENT: i32 = 2;

    /// `ChatTypeDecoration.withSender(key)` — `{sender, content}`, empty style.
    pub fn with_sender(translation_key: impl Into<String>) -> Self {
        Self { translation_key: translation_key.into(), parameters: vec![Self::PARAM_SENDER, Self::PARAM_CONTENT], style: Style::default() }
    }
}

impl Encode for ChatDecoration {
    fn encode(&self, out: &mut Vec<u8>) {
        self.translation_key.encode(out);
        VarInt(self.parameters.len() as i32).encode(out);
        for p in &self.parameters {
            VarInt(*p).encode(out);
        }
        encode_style_nbt(&self.style, out);
    }
}

impl<'a> Decode<'a> for ChatDecoration {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let translation_key = String::decode(r)?;
        let count = crate::types::read_count(r, 32767)?;
        let mut parameters = Vec::with_capacity(count.min(r.len()));
        for _ in 0..count {
            parameters.push(VarInt::decode(r)?.0);
        }
        let style = decode_style_nbt(r)?;
        Ok(Self { translation_key, parameters, style })
    }
}

/// `ChatType` direct value (`ChatType.DIRECT_STREAM_CODEC`):
/// chat decoration + narration decoration. Used inside
/// `ChatType.Bound.STREAM_CODEC` when the holder is written inline
/// (`VarInt 0` + this body).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTypeDefinition {
    pub chat: ChatDecoration,
    pub narration: ChatDecoration,
}

/// `ChatType.Bound` (`ChatType.Bound.STREAM_CODEC`): a `Holder<ChatType>`
/// (`ByteBufCodecs.holder(CHAT_TYPE, DIRECT_STREAM_CODEC)` — `VarInt 0` +
/// inline [`ChatTypeDefinition`], or `VarInt n>0` = registry reference to
/// entry `n-1`), then `Component name` and optional `Component targetName`.
/// Encoded via [`ChatBoundField`]/[`ChatTypeBound`].

/// Full bound value including the optional inline definition — the actual
/// wire type used by [`DisguisedChat`] and [`PlayerChat`].
#[derive(Debug, Clone, PartialEq)]
pub enum ChatTypeBound {
    /// Registry reference: `VarInt entry_id + 1`.
    Reference(i32),
    /// Inline definition: `VarInt 0` + [`ChatTypeDefinition`].
    Direct(ChatTypeDefinition),
}

/// One `ChatType.Bound` field bundle (holder + name + optional target).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatBoundField {
    pub holder: ChatTypeBound,
    pub name: Text,
    pub target_name: Option<Text>,
}

impl ChatBoundField {
    /// `minecraft:chat` bound (entry id 0 on the vanilla synced registry).
    pub const CHAT: i32 = 0;
    pub const SAY_COMMAND: i32 = 1;
    pub const MSG_COMMAND_INCOMING: i32 = 2;
    pub const MSG_COMMAND_OUTGOING: i32 = 3;
    pub const TEAM_MSG_COMMAND_INCOMING: i32 = 4;
    pub const TEAM_MSG_COMMAND_OUTGOING: i32 = 5;
    pub const EMOTE_COMMAND: i32 = 6;

    pub fn reference(entry_id: i32, name: Text) -> Self {
        Self { holder: ChatTypeBound::Reference(entry_id), name, target_name: None }
    }
}

impl Encode for ChatBoundField {
    fn encode(&self, out: &mut Vec<u8>) {
        match &self.holder {
            ChatTypeBound::Reference(id) => VarInt(*id + 1).encode(out),
            ChatTypeBound::Direct(def) => {
                VarInt(0).encode(out);
                def.chat.encode(out);
                def.narration.encode(out);
            }
        }
        self.name.encode(out);
        write_opt_text(out, &self.target_name);
    }
}

impl<'a> Decode<'a> for ChatBoundField {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        let holder = if id == 0 {
            ChatTypeBound::Direct(ChatTypeDefinition { chat: ChatDecoration::decode(r)?, narration: ChatDecoration::decode(r)? })
        } else {
            ChatTypeBound::Reference(id - 1)
        };
        let name = Text::decode(r)?;
        let target_name = read_opt_text(r)?;
        Ok(Self { holder, name, target_name })
    }
}

/// `ClientboundDisguisedChatPacket`: `Component message` +
/// `ChatType.Bound chatType`.
#[derive(Debug, Clone, PartialEq)]
pub struct DisguisedChat {
    pub message: Text,
    pub chat_type: ChatBoundField,
}

impl Encode for DisguisedChat {
    fn encode(&self, out: &mut Vec<u8>) {
        self.message.encode(out);
        self.chat_type.encode(out);
    }
}

impl DisguisedChat {
    pub const ID: PacketId = mc_data::packets::play::clientbound::DISGUISED_CHAT;
}

/// `MessageSignature` — 256 raw bytes (`MessageSignature.BYTES`,
/// `readBytes(256)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageSignature(pub [u8; 256]);

impl MessageSignature {
    pub const BYTES: usize = 256;
}

impl Encode for MessageSignature {
    fn encode(&self, out: &mut Vec<u8>) {
        write_bytes(out, &self.0);
    }
}

/// `MessageSignature.Packed`: `VarInt id + 1`; when `id == -1` the full
/// 256-byte signature follows (`MessageSignature.Packed.write`).
#[derive(Debug, Clone, PartialEq)]
pub enum PackedSignature {
    /// Previously acknowledged signature id (no bytes on the wire).
    Id(i32),
    /// Full signature bytes.
    Full(MessageSignature),
}

impl PackedSignature {
    pub fn id(&self) -> i32 {
        match self {
            PackedSignature::Id(i) => *i,
            PackedSignature::Full(_) => -1,
        }
    }
}

impl Encode for PackedSignature {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id() + 1).encode(out);
        if let PackedSignature::Full(sig) = self {
            sig.encode(out);
        }
    }
}

impl<'a> Decode<'a> for PackedSignature {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0 - 1;
        if id == -1 {
            let bytes = crate::take(r, MessageSignature::BYTES)?;
            let mut arr = [0u8; MessageSignature::BYTES];
            arr.copy_from_slice(bytes);
            Ok(PackedSignature::Full(MessageSignature(arr)))
        } else {
            Ok(PackedSignature::Id(id))
        }
    }
}

/// `LastSeenMessages.Packed`: collection of `PackedSignature` (max 20 on
/// decode per `limitValue(ArrayList::new, 20)`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PackedLastSeen {
    pub entries: Vec<PackedSignature>,
}

impl Encode for PackedLastSeen {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entries.len() as i32).encode(out);
        for e in &self.entries {
            e.encode(out);
        }
    }
}

impl<'a> Decode<'a> for PackedLastSeen {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let count = crate::types::read_count(r, 20)?;
        let mut entries = Vec::with_capacity(count.min(r.len()));
        for _ in 0..count {
            entries.push(PackedSignature::decode(r)?);
        }
        Ok(Self { entries })
    }
}

/// `SignedMessageBody.Packed`: `utf8(content, 256)` + `Instant` (i64 epoch
/// millis) + `long salt` + `LastSeenMessages.Packed`.
#[derive(Debug, Clone, PartialEq)]
pub struct SignedMessageBodyPacked {
    pub content: String,
    pub timestamp: Instant,
    pub salt: i64,
    pub last_seen: PackedLastSeen,
}

impl Encode for SignedMessageBodyPacked {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.content, 256);
        self.timestamp.encode(out);
        self.salt.encode(out);
        self.last_seen.encode(out);
    }
}

impl<'a> Decode<'a> for SignedMessageBodyPacked {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self {
            content: read_utf8(r, 256)?,
            timestamp: Instant::decode(r)?,
            salt: i64::decode(r)?,
            last_seen: PackedLastSeen::decode(r)?,
        })
    }
}

/// `FilterMask` (`FilterMask.read/write`): VarInt `Type` enum ordinal
/// (`PASS_THROUGH` = 0, `FULLY_FILTERED` = 1, `PARTIALLY_FILTERED` = 2);
/// `PARTIALLY_FILTERED` additionally writes `writeBitSet(mask)`.
#[derive(Debug, Clone, PartialEq)]
pub enum FilterMask {
    PassThrough,
    FullyFiltered,
    /// Per-character mask (`BitSet`).
    PartiallyFiltered(BitSet),
}

impl Encode for FilterMask {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            FilterMask::PassThrough => write_enum(out, 0),
            FilterMask::FullyFiltered => write_enum(out, 1),
            FilterMask::PartiallyFiltered(mask) => {
                write_enum(out, 2);
                mask.encode(out);
            }
        }
    }
}

impl<'a> Decode<'a> for FilterMask {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        match read_enum(r, "FilterMask.Type", 2)? {
            0 => Ok(FilterMask::PassThrough),
            1 => Ok(FilterMask::FullyFiltered),
            _ => Ok(FilterMask::PartiallyFiltered(BitSet::decode(r)?)),
        }
    }
}

/// `ClientboundPlayerChatPacket` (full signed-chat form). `signature` may be
/// `None` for unsigned/unsigned-capable chat; `filter_mask` is usually
/// [`FilterMask::PassThrough`].
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerChat {
    /// `globalIndex` (VarInt) — packet-order index of the chat message.
    pub global_index: i32,
    pub sender: Uuid,
    /// Per-sender index (VarInt).
    pub index: i32,
    pub signature: Option<MessageSignature>,
    pub body: SignedMessageBodyPacked,
    pub unsigned_content: Option<Text>,
    pub filter_mask: FilterMask,
    pub chat_type: ChatBoundField,
}

impl Encode for PlayerChat {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.global_index).encode(out);
        self.sender.encode(out);
        VarInt(self.index).encode(out);
        match &self.signature {
            Some(s) => {
                true.encode(out);
                s.encode(out);
            }
            None => false.encode(out),
        }
        self.body.encode(out);
        write_opt_text(out, &self.unsigned_content);
        self.filter_mask.encode(out);
        self.chat_type.encode(out);
    }
}

impl PlayerChat {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLAYER_CHAT;
}

/// `ClientboundDeleteChatPacket`: `MessageSignature.Packed`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeleteChat {
    pub message_signature: PackedSignature,
}

impl Encode for DeleteChat {
    fn encode(&self, out: &mut Vec<u8>) {
        self.message_signature.encode(out);
    }
}

impl DeleteChat {
    pub const ID: PacketId = mc_data::packets::play::clientbound::DELETE_CHAT;
}

/// `ClientboundSetActionBarTextPacket`: `Component text`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetActionBarText {
    pub text: Text,
}

impl Encode for SetActionBarText {
    fn encode(&self, out: &mut Vec<u8>) {
        self.text.encode(out);
    }
}

impl SetActionBarText {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_ACTION_BAR_TEXT;
}

impl Decode<'_> for SetActionBarText {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetActionBarText { text: Text::decode(r)? })
    }
}

/// `ClientboundSetTitleTextPacket`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetTitleText {
    pub text: Text,
}

impl Encode for SetTitleText {
    fn encode(&self, out: &mut Vec<u8>) {
        self.text.encode(out);
    }
}

impl SetTitleText {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_TITLE_TEXT;
}

impl Decode<'_> for SetTitleText {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetTitleText { text: Text::decode(r)? })
    }
}

/// `ClientboundSetSubtitleTextPacket`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetSubtitleText {
    pub text: Text,
}

impl Encode for SetSubtitleText {
    fn encode(&self, out: &mut Vec<u8>) {
        self.text.encode(out);
    }
}

impl SetSubtitleText {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_SUBTITLE_TEXT;
}

impl Decode<'_> for SetSubtitleText {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetSubtitleText { text: Text::decode(r)? })
    }
}

/// `ClientboundSetTitlesAnimationPacket`: three big-endian i32 tick counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetTitlesAnimation {
    pub fade_in: i32,
    pub stay: i32,
    pub fade_out: i32,
}

impl Encode for SetTitlesAnimation {
    fn encode(&self, out: &mut Vec<u8>) {
        self.fade_in.encode(out);
        self.stay.encode(out);
        self.fade_out.encode(out);
    }
}

impl SetTitlesAnimation {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_TITLES_ANIMATION;
}

impl Decode<'_> for SetTitlesAnimation {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetTitlesAnimation { fade_in: i32::decode(r)?, stay: i32::decode(r)?, fade_out: i32::decode(r)? })
    }
}

/// `ClientboundClearTitlesPacket`: `bool resetTimes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClearTitles {
    pub reset_times: bool,
}

impl Encode for ClearTitles {
    fn encode(&self, out: &mut Vec<u8>) {
        self.reset_times.encode(out);
    }
}

impl ClearTitles {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CLEAR_TITLES;
}

impl Decode<'_> for ClearTitles {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ClearTitles { reset_times: bool::decode(r)? })
    }
}

/// `ClientboundTabListPacket`: header + footer components.
#[derive(Debug, Clone, PartialEq)]
pub struct TabList {
    pub header: Text,
    pub footer: Text,
}

impl Encode for TabList {
    fn encode(&self, out: &mut Vec<u8>) {
        self.header.encode(out);
        self.footer.encode(out);
    }
}

impl TabList {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TAB_LIST;
}

impl<'a> Decode<'a> for TabList {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self { header: Text::decode(r)?, footer: Text::decode(r)? })
    }
}

impl<'a> Decode<'a> for ResetScore {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let owner = String::decode(r)?;
        let objective_name = if bool::decode(r)? { Some(String::decode(r)?) } else { None };
        Ok(Self { owner, objective_name })
    }
}

// ---------------------------------------------------------------------------
// Boss bars
// ---------------------------------------------------------------------------

/// `BossEvent.BossBarColor` ordinals (VarInt enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum BossBarColor {
    Pink = 0,
    Blue = 1,
    Red = 2,
    Green = 3,
    Yellow = 4,
    Purple = 5,
    White = 6,
}

/// `BossEvent.BossBarOverlay` ordinals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum BossBarOverlay {
    Progress = 0,
    Notched6 = 1,
    Notched10 = 2,
    Notched12 = 3,
    Notched20 = 4,
}

/// Boss bar property flags (`ClientboundBossEventPacket.FLAG_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BossBarProperties {
    pub darken_screen: bool,
    pub play_music: bool,
    pub create_world_fog: bool,
}

impl BossBarProperties {
    fn bits(self) -> u8 {
        (self.darken_screen as u8) | ((self.play_music as u8) << 1) | ((self.create_world_fog as u8) << 2)
    }
    fn from_bits(b: u8) -> Self {
        Self { darken_screen: b & 1 != 0, play_music: b & 2 != 0, create_world_fog: b & 4 != 0 }
    }
}

/// `ClientboundBossEventPacket` operation dispatch (`OperationType` enum
/// ordinal then the operation payload).
#[derive(Debug, Clone, PartialEq)]
pub enum BossEventOperation {
    /// `ADD`: name + progress + color + overlay + property byte.
    Add {
        name: Text,
        progress: f32,
        color: BossBarColor,
        overlay: BossBarOverlay,
        properties: BossBarProperties,
    },
    /// `REMOVE`: nothing further.
    Remove,
    /// `UPDATE_PROGRESS`: float.
    UpdateProgress { progress: f32 },
    /// `UPDATE_NAME`: component.
    UpdateName { name: Text },
    /// `UPDATE_STYLE`: color + overlay.
    UpdateStyle { color: BossBarColor, overlay: BossBarOverlay },
    /// `UPDATE_PROPERTIES`: property byte.
    UpdateProperties { properties: BossBarProperties },
}

/// `ClientboundBossEventPacket`: `UUID id` + `VarInt opType` + payload.
#[derive(Debug, Clone, PartialEq)]
pub struct BossEvent {
    pub id: Uuid,
    pub operation: BossEventOperation,
}

impl Encode for BossEvent {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        match &self.operation {
            BossEventOperation::Add { name, progress, color, overlay, properties } => {
                write_enum(out, 0);
                name.encode(out);
                progress.encode(out);
                write_enum(out, *color as i32);
                write_enum(out, *overlay as i32);
                properties.bits().encode(out);
            }
            BossEventOperation::Remove => write_enum(out, 1),
            BossEventOperation::UpdateProgress { progress } => {
                write_enum(out, 2);
                progress.encode(out);
            }
            BossEventOperation::UpdateName { name } => {
                write_enum(out, 3);
                name.encode(out);
            }
            BossEventOperation::UpdateStyle { color, overlay } => {
                write_enum(out, 4);
                write_enum(out, *color as i32);
                write_enum(out, *overlay as i32);
            }
            BossEventOperation::UpdateProperties { properties } => {
                write_enum(out, 5);
                properties.bits().encode(out);
            }
        }
    }
}

impl<'a> Decode<'a> for BossEvent {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = Uuid::decode(r)?;
        let ty = VarInt::decode(r)?.0;
        let operation = match ty {
            0 => BossEventOperation::Add {
                name: Text::decode(r)?,
                progress: f32::decode(r)?,
                color: boss_color(VarInt::decode(r)?.0)?,
                overlay: boss_overlay(VarInt::decode(r)?.0)?,
                properties: BossBarProperties::from_bits(u8::decode(r)?),
            },
            1 => BossEventOperation::Remove,
            2 => BossEventOperation::UpdateProgress { progress: f32::decode(r)? },
            3 => BossEventOperation::UpdateName { name: Text::decode(r)? },
            4 => BossEventOperation::UpdateStyle {
                color: boss_color(VarInt::decode(r)?.0)?,
                overlay: boss_overlay(VarInt::decode(r)?.0)?,
            },
            5 => BossEventOperation::UpdateProperties { properties: BossBarProperties::from_bits(u8::decode(r)?) },
            other => return Err(DecodeError::InvalidEnum { what: "BossEvent.OperationType", id: other }),
        };
        Ok(Self { id, operation })
    }
}

fn boss_color(v: i32) -> Result<BossBarColor, DecodeError> {
    Ok(match v {
        0 => BossBarColor::Pink,
        1 => BossBarColor::Blue,
        2 => BossBarColor::Red,
        3 => BossBarColor::Green,
        4 => BossBarColor::Yellow,
        5 => BossBarColor::Purple,
        6 => BossBarColor::White,
        other => return Err(DecodeError::InvalidEnum { what: "BossBarColor", id: other }),
    })
}

fn boss_overlay(v: i32) -> Result<BossBarOverlay, DecodeError> {
    Ok(match v {
        0 => BossBarOverlay::Progress,
        1 => BossBarOverlay::Notched6,
        2 => BossBarOverlay::Notched10,
        3 => BossBarOverlay::Notched12,
        4 => BossBarOverlay::Notched20,
        other => return Err(DecodeError::InvalidEnum { what: "BossBarOverlay", id: other }),
    })
}

impl BossEvent {
    pub const ID: PacketId = mc_data::packets::play::clientbound::BOSS_EVENT;

    pub fn add(id: Uuid, name: Text, progress: f32, color: BossBarColor, overlay: BossBarOverlay, properties: BossBarProperties) -> Self {
        Self { id, operation: BossEventOperation::Add { name, progress, color, overlay, properties } }
    }
    pub fn remove(id: Uuid) -> Self {
        Self { id, operation: BossEventOperation::Remove }
    }
    pub fn update_progress(id: Uuid, progress: f32) -> Self {
        Self { id, operation: BossEventOperation::UpdateProgress { progress } }
    }
    pub fn update_name(id: Uuid, name: Text) -> Self {
        Self { id, operation: BossEventOperation::UpdateName { name } }
    }
    pub fn update_style(id: Uuid, color: BossBarColor, overlay: BossBarOverlay) -> Self {
        Self { id, operation: BossEventOperation::UpdateStyle { color, overlay } }
    }
    pub fn update_properties(id: Uuid, properties: BossBarProperties) -> Self {
        Self { id, operation: BossEventOperation::UpdateProperties { properties } }
    }
}

// ---------------------------------------------------------------------------
// Scoreboard
// ---------------------------------------------------------------------------

/// `ObjectiveCriteria.RenderType` ordinals (VarInt enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ScoreboardRenderType {
    Integer = 0,
    Hearts = 1,
}

/// `NumberFormat` dispatch (`NumberFormatTypes.STREAM_CODEC` —
/// `ByteBufCodecs.registry(NUMBER_FORMAT_TYPE)`): `VarInt` registry id +
/// type body. Registry order (`registries.json:minecraft:number_format_type`):
/// 0 `blank`, 1 `styled`, 2 `fixed`.
#[derive(Debug, Clone, PartialEq)]
pub enum NumberFormat {
    /// `minecraft:blank` — unit, hides the number.
    Blank,
    /// `minecraft:styled` — `Style` NBT compound.
    Styled(Style),
    /// `minecraft:fixed` — `Component`.
    Fixed(Text),
}

impl Encode for NumberFormat {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            NumberFormat::Blank => VarInt(0).encode(out),
            NumberFormat::Styled(style) => {
                VarInt(1).encode(out);
                encode_style_nbt(style, out);
            }
            NumberFormat::Fixed(text) => {
                VarInt(2).encode(out);
                text.encode(out);
            }
        }
    }
}

impl<'a> Decode<'a> for NumberFormat {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        match VarInt::decode(r)?.0 {
            0 => Ok(NumberFormat::Blank),
            1 => Ok(NumberFormat::Styled(decode_style_nbt(r)?)),
            2 => Ok(NumberFormat::Fixed(Text::decode(r)?)),
            other => Err(DecodeError::InvalidEnum { what: "NumberFormatType", id: other }),
        }
    }
}

fn write_opt_number_format(out: &mut Vec<u8>, f: &Option<NumberFormat>) {
    match f {
        Some(f) => {
            true.encode(out);
            f.encode(out);
        }
        None => false.encode(out),
    }
}

fn read_opt_number_format(r: &mut &[u8]) -> Result<Option<NumberFormat>, DecodeError> {
    Ok(if bool::decode(r)? { Some(NumberFormat::decode(r)?) } else { None })
}

/// `ClientboundSetObjectivePacket`: `utf8 name` + `byte method` +
/// (method 0|2 only) `displayName`, `renderType` enum, `optional numberFormat`.
#[derive(Debug, Clone, PartialEq)]
pub struct SetObjective {
    pub objective_name: String,
    /// 0 add, 1 remove, 2 change (`METHOD_ADD`/`REMOVE`/`CHANGE`).
    pub method: i8,
    /// Present only for methods 0/2 on the wire; kept for other methods.
    pub display_name: Text,
    pub render_type: ScoreboardRenderType,
    pub number_format: Option<NumberFormat>,
}

impl SetObjective {
    pub const METHOD_ADD: i8 = 0;
    pub const METHOD_REMOVE: i8 = 1;
    pub const METHOD_CHANGE: i8 = 2;

    pub fn add(objective_name: impl Into<String>, display_name: Text) -> Self {
        Self {
            objective_name: objective_name.into(),
            method: Self::METHOD_ADD,
            display_name,
            render_type: ScoreboardRenderType::Integer,
            number_format: None,
        }
    }
    pub fn remove(objective_name: impl Into<String>) -> Self {
        Self {
            objective_name: objective_name.into(),
            method: Self::METHOD_REMOVE,
            display_name: Text::default(),
            render_type: ScoreboardRenderType::Integer,
            number_format: None,
        }
    }
}

impl Encode for SetObjective {
    fn encode(&self, out: &mut Vec<u8>) {
        self.objective_name.encode(out);
        self.method.encode(out);
        if self.method == Self::METHOD_ADD || self.method == Self::METHOD_CHANGE {
            self.display_name.encode(out);
            write_enum(out, self.render_type as i32);
            write_opt_number_format(out, &self.number_format);
        }
    }
}

impl<'a> Decode<'a> for SetObjective {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let objective_name = String::decode(r)?;
        let method = i8::decode(r)?;
        let (display_name, render_type, number_format) = if method != 0 && method != 2 {
            (Text::default(), ScoreboardRenderType::Integer, None)
        } else {
            let display_name = Text::decode(r)?;
            let rt = match read_enum(r, "ObjectiveCriteria.RenderType", 1)? {
                1 => ScoreboardRenderType::Hearts,
                _ => ScoreboardRenderType::Integer,
            };
            (display_name, rt, read_opt_number_format(r)?)
        };
        Ok(Self { objective_name, method, display_name, render_type, number_format })
    }
}

impl SetObjective {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_OBJECTIVE;
}

/// `ClientboundSetScorePacket`: owner + objective + VarInt score +
/// optional display + optional number format.
#[derive(Debug, Clone, PartialEq)]
pub struct SetScore {
    pub owner: String,
    pub objective_name: String,
    pub score: i32,
    pub display: Option<Text>,
    pub number_format: Option<NumberFormat>,
}

impl Encode for SetScore {
    fn encode(&self, out: &mut Vec<u8>) {
        self.owner.encode(out);
        self.objective_name.encode(out);
        VarInt(self.score).encode(out);
        write_opt_text(out, &self.display);
        write_opt_number_format(out, &self.number_format);
    }
}

impl<'a> Decode<'a> for SetScore {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self {
            owner: String::decode(r)?,
            objective_name: String::decode(r)?,
            score: VarInt::decode(r)?.0,
            display: read_opt_text(r)?,
            number_format: read_opt_number_format(r)?,
        })
    }
}

impl SetScore {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_SCORE;
}

/// `ClientboundResetScorePacket`: owner + nullable objective name.
#[derive(Debug, Clone, PartialEq)]
pub struct ResetScore {
    pub owner: String,
    /// `None` → empty reset across all objectives (`writeNullable`).
    pub objective_name: Option<String>,
}

impl Encode for ResetScore {
    fn encode(&self, out: &mut Vec<u8>) {
        self.owner.encode(out);
        match &self.objective_name {
            Some(n) => {
                true.encode(out);
                n.encode(out);
            }
            None => false.encode(out),
        }
    }
}

impl ResetScore {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RESET_SCORE;
}

/// `DisplaySlot` (`DisplaySlot.BY_ID`, VarInt ordinal → `writeById`).
/// Ids 0-18 as in `DisplaySlot`: 0 list, 1 sidebar, 2 below_name,
/// 3-18 per-color team sidebars (3 black … 18 white).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySlot(pub i32);

impl DisplaySlot {
    pub const LIST: Self = Self(0);
    pub const SIDEBAR: Self = Self(1);
    pub const BELOW_NAME: Self = Self(2);
    /// `DisplaySlot.teamToSlot(color)` — sidebar for a team color (ids 3..18,
    /// `ChatFormatting` color ordinals 0..15 + 3).
    pub const fn team(color_ordinal: i32) -> Self {
        Self(3 + color_ordinal)
    }
}

impl Encode for DisplaySlot {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.0).encode(out);
    }
}

/// `ClientboundSetDisplayObjectivePacket`: `DisplaySlot` VarInt id +
/// `utf8 objectiveName` (`""` = clear).
#[derive(Debug, Clone, PartialEq)]
pub struct SetDisplayObjective {
    pub slot: DisplaySlot,
    /// `""` clears the slot (vanilla maps `""` to `null` on read).
    pub objective_name: String,
}

impl Encode for SetDisplayObjective {
    fn encode(&self, out: &mut Vec<u8>) {
        self.slot.encode(out);
        self.objective_name.encode(out);
    }
}

impl SetDisplayObjective {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_DISPLAY_OBJECTIVE;
}

impl<'a> Decode<'a> for SetDisplayObjective {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self { slot: DisplaySlot::decode(r)?, objective_name: String::decode(r)? })
    }
}

impl<'a> Decode<'a> for DisplaySlot {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self(VarInt::decode(r)?.0))
    }
}

/// `Team.Visibility` (`idMapper` over explicit ids 0-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum TeamVisibility {
    Always = 0,
    Never = 1,
    HideForOtherTeams = 2,
    HideForOwnTeam = 3,
}

/// `Team.CollisionRule` (`idMapper` over explicit ids 0-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum TeamCollisionRule {
    Always = 0,
    Never = 1,
    PushOtherTeams = 2,
    PushOwnTeam = 3,
}

/// `TeamColor` (`world/scores/TeamColor`, 26.2): the 16 team colours.
/// Wire = VarInt id 0-15 (`ByteBufCodecs.idMapper`; an out-of-range id reads as
/// BLACK, `ByIdMap.OutOfBoundsStrategy.ZERO`). `TeamParameters.color` is
/// `Optional<TeamColor>`: a team with no colour sends the presence bit `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeamColor(pub i32);

impl TeamColor {
    pub const BLACK: Self = Self(0);
    pub const DARK_BLUE: Self = Self(1);
    pub const DARK_GREEN: Self = Self(2);
    pub const DARK_AQUA: Self = Self(3);
    pub const DARK_RED: Self = Self(4);
    pub const DARK_PURPLE: Self = Self(5);
    pub const GOLD: Self = Self(6);
    pub const GRAY: Self = Self(7);
    pub const DARK_GRAY: Self = Self(8);
    pub const BLUE: Self = Self(9);
    pub const GREEN: Self = Self(10);
    pub const AQUA: Self = Self(11);
    pub const RED: Self = Self(12);
    pub const LIGHT_PURPLE: Self = Self(13);
    pub const YELLOW: Self = Self(14);
    pub const WHITE: Self = Self(15);
}

impl Encode for TeamColor {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.0).encode(out);
    }
}

impl Decode<'_> for TeamColor {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        Ok(TeamColor(if (0..=15).contains(&id) { id } else { 0 }))
    }
}

/// `PlayerTeam.packOptions` bits (`bit 0` friendly fire, `bit 1` see
/// friendly invisibles).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TeamOptions {
    pub friendly_fire: bool,
    pub see_friendly_invisibles: bool,
}

impl TeamOptions {
    fn bits(self) -> i8 {
        (self.friendly_fire as i8) | ((self.see_friendly_invisibles as i8) << 1)
    }
    fn from_bits(b: i8) -> Self {
        Self { friendly_fire: b & 1 != 0, see_friendly_invisibles: b & 2 != 0 }
    }
}

/// `ClientboundSetPlayerTeamPacket.Parameters` (26.2 record, field order as its
/// `StreamCodec.composite`): prefix/suffix/display-name components, nametag
/// visibility, collision rule, `Optional<TeamColor>`, then the options byte.
/// Present only for methods 0 (add) and 2 (change).
#[derive(Debug, Clone, PartialEq)]
pub struct TeamParameters {
    pub display_name: Text,
    pub player_prefix: Text,
    pub player_suffix: Text,
    pub nametag_visibility: TeamVisibility,
    pub collision_rule: TeamCollisionRule,
    /// `None` = no colour (`PlayerTeam.color == Optional.empty()`).
    pub color: Option<TeamColor>,
    pub options: TeamOptions,
}

impl Encode for TeamParameters {
    fn encode(&self, out: &mut Vec<u8>) {
        self.display_name.encode(out);
        self.player_prefix.encode(out);
        self.player_suffix.encode(out);
        VarInt(self.nametag_visibility as i32).encode(out);
        VarInt(self.collision_rule as i32).encode(out);
        self.color.encode(out);
        self.options.bits().encode(out);
    }
}

impl<'a> Decode<'a> for TeamParameters {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let display_name = Text::decode(r)?;
        let player_prefix = Text::decode(r)?;
        let player_suffix = Text::decode(r)?;
        let nametag_visibility = match read_enum(r, "Team.Visibility", 3)? {
            1 => TeamVisibility::Never,
            2 => TeamVisibility::HideForOtherTeams,
            3 => TeamVisibility::HideForOwnTeam,
            _ => TeamVisibility::Always,
        };
        let collision_rule = match read_enum(r, "Team.CollisionRule", 3)? {
            1 => TeamCollisionRule::Never,
            2 => TeamCollisionRule::PushOtherTeams,
            3 => TeamCollisionRule::PushOwnTeam,
            _ => TeamCollisionRule::Always,
        };
        let color = Option::<TeamColor>::decode(r)?;
        let options = TeamOptions::from_bits(i8::decode(r)?);
        Ok(Self { display_name, player_prefix, player_suffix, nametag_visibility, collision_rule, color, options })
    }
}

/// `ClientboundSetPlayerTeamPacket` methods 0-4.
///
/// Wire layout (`ClientboundSetPlayerTeamPacket.write`): `utf8 name`,
/// `byte method`, then — only when `shouldHaveParameters` (methods 0, 2) —
/// [`TeamParameters`], then — only when `shouldHavePlayerList`
/// (methods 0, 3, 4) — a `utf8` string collection.
#[derive(Debug, Clone, PartialEq)]
pub enum SetPlayerTeam {
    /// Method 0 — create team (parameters + initial players).
    Add { name: String, parameters: TeamParameters, players: Vec<String> },
    /// Method 1 — remove team.
    Remove { name: String },
    /// Method 2 — change team parameters.
    Change { name: String, parameters: TeamParameters },
    /// Method 3 — add players to team.
    Join { name: String, players: Vec<String> },
    /// Method 4 — remove players from team.
    Leave { name: String, players: Vec<String> },
}

impl Encode for SetPlayerTeam {
    fn encode(&self, out: &mut Vec<u8>) {
        let (name, method) = match self {
            SetPlayerTeam::Add { name, .. } => (name, 0i8),
            SetPlayerTeam::Remove { name } => (name, 1),
            SetPlayerTeam::Change { name, .. } => (name, 2),
            SetPlayerTeam::Join { name, .. } => (name, 3),
            SetPlayerTeam::Leave { name, .. } => (name, 4),
        };
        name.encode(out);
        method.encode(out);
        match self {
            SetPlayerTeam::Add { parameters, players, .. } => {
                parameters.encode(out);
                VarInt(players.len() as i32).encode(out);
                for p in players {
                    p.encode(out);
                }
            }
            SetPlayerTeam::Change { parameters, .. } => parameters.encode(out),
            SetPlayerTeam::Join { players, .. } | SetPlayerTeam::Leave { players, .. } => {
                VarInt(players.len() as i32).encode(out);
                for p in players {
                    p.encode(out);
                }
            }
            SetPlayerTeam::Remove { .. } => {}
        }
    }
}

impl SetPlayerTeam {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_PLAYER_TEAM;
}

impl<'a> Decode<'a> for SetPlayerTeam {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        // `ClientboundSetPlayerTeamPacket(FriendlyByteBuf)`: parameters for methods 0/2,
        // the player list for methods 0/3/4 (ClientboundSetPlayerTeamPacket).
        let name = String::decode(r)?;
        let method = i8::decode(r)?;
        let parameters = if method == 0 || method == 2 { Some(TeamParameters::decode(r)?) } else { None };
        let players = if matches!(method, 0 | 3 | 4) { Vec::<String>::decode(r)? } else { Vec::new() };
        Ok(match (method, parameters) {
            (0, Some(parameters)) => SetPlayerTeam::Add { name, parameters, players },
            (1, None) => SetPlayerTeam::Remove { name },
            (2, Some(parameters)) => SetPlayerTeam::Change { name, parameters },
            (3, None) => SetPlayerTeam::Join { name, players },
            (4, None) => SetPlayerTeam::Leave { name, players },
            (other, _) => return Err(DecodeError::Other(format!("team method {other}"))),
        })
    }
}

// ---------------------------------------------------------------------------
// World border
// ---------------------------------------------------------------------------

/// `ClientboundInitializeBorderPacket`: two doubles center, two doubles
/// old/new size, VarLong lerp time, then three VarInts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InitializeBorder {
    pub new_center_x: f64,
    pub new_center_z: f64,
    pub old_size: f64,
    pub new_size: f64,
    /// Lerp duration in milliseconds (`WorldBorder.getLerpTime`).
    pub lerp_time: i64,
    pub new_absolute_max_size: i32,
    pub warning_blocks: i32,
    pub warning_time: i32,
}

impl Encode for InitializeBorder {
    fn encode(&self, out: &mut Vec<u8>) {
        self.new_center_x.encode(out);
        self.new_center_z.encode(out);
        self.old_size.encode(out);
        self.new_size.encode(out);
        VarLong(self.lerp_time).encode(out);
        VarInt(self.new_absolute_max_size).encode(out);
        VarInt(self.warning_blocks).encode(out);
        VarInt(self.warning_time).encode(out);
    }
}

impl InitializeBorder {
    pub const ID: PacketId = mc_data::packets::play::clientbound::INITIALIZE_BORDER;
}

/// `ClientboundSetBorderCenterPacket`: two doubles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetBorderCenter {
    pub new_center_x: f64,
    pub new_center_z: f64,
}

impl Encode for SetBorderCenter {
    fn encode(&self, out: &mut Vec<u8>) {
        self.new_center_x.encode(out);
        self.new_center_z.encode(out);
    }
}

impl SetBorderCenter {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_BORDER_CENTER;
}

/// `ClientboundSetBorderLerpSizePacket`: old size, new size, VarLong lerp ms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetBorderLerpSize {
    pub old_size: f64,
    pub new_size: f64,
    pub lerp_time: i64,
}

impl Encode for SetBorderLerpSize {
    fn encode(&self, out: &mut Vec<u8>) {
        self.old_size.encode(out);
        self.new_size.encode(out);
        VarLong(self.lerp_time).encode(out);
    }
}

impl SetBorderLerpSize {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_BORDER_LERP_SIZE;
}

/// `ClientboundSetBorderSizePacket`: one double (lerp target).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetBorderSize {
    pub size: f64,
}

impl Encode for SetBorderSize {
    fn encode(&self, out: &mut Vec<u8>) {
        self.size.encode(out);
    }
}

impl SetBorderSize {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_BORDER_SIZE;
}

/// `ClientboundSetBorderWarningDelayPacket`: VarInt warning time (ticks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetBorderWarningDelay {
    pub warning_delay: i32,
}

impl Encode for SetBorderWarningDelay {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.warning_delay).encode(out);
    }
}

impl SetBorderWarningDelay {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_BORDER_WARNING_DELAY;
}

/// `ClientboundSetBorderWarningDistancePacket`: VarInt warning blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetBorderWarningDistance {
    pub warning_blocks: i32,
}

impl Encode for SetBorderWarningDistance {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.warning_blocks).encode(out);
    }
}

impl SetBorderWarningDistance {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SET_BORDER_WARNING_DISTANCE;
}

// ---------------------------------------------------------------------------
// Brigadier command graph
// ---------------------------------------------------------------------------

/// `ClientboundCommandsPacket` node flag bits (`MASK_TYPE`/`FLAG_*`).
pub mod command_flags {
    pub const MASK_TYPE: u8 = 0x03;
    pub const TYPE_ROOT: u8 = 0x00;
    pub const TYPE_LITERAL: u8 = 0x01;
    pub const TYPE_ARGUMENT: u8 = 0x02;
    pub const FLAG_EXECUTABLE: u8 = 0x04;
    pub const FLAG_REDIRECT: u8 = 0x08;
    pub const FLAG_CUSTOM_SUGGESTIONS: u8 = 0x10;
    pub const FLAG_RESTRICTED: u8 = 0x20;
}

/// `StringArgumentType.StringType` (`writeEnum` ordinal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum StringArgumentKind {
    SingleWord = 0,
    QuotablePhrase = 1,
    GreedyPhrase = 2,
}

/// Typed argument "properties" for the parser ids we use
/// (`mc_data::registry::protocol_id("minecraft:command_argument_type", …)`;
/// 26.4 registry ids): `minecraft:bool` 4, `minecraft:integer` 24,
/// `minecraft:long` 29, `minecraft:float` 15, `minecraft:double` 11,
/// `minecraft:word` 62, `minecraft:quoted_string` 42,
/// `minecraft:greedy_string` 20, `minecraft:entity` 12,
/// `minecraft:game_profile` 18, `minecraft:block_pos` 1,
/// `minecraft:vec3` 61, `minecraft:item_stack` 28, `minecraft:message` 33,
/// `minecraft:resource_location` 44, `minecraft:time` 58.
///
/// The `Raw` fallback carries the registry id verbatim so graphs can use
/// parsers we have not modeled. Context-key-set parsers
/// (`minecraft:context_float_provider` 7, `minecraft:context_int_provider` 8,
/// `minecraft:loot_modifier` 30, `minecraft:loot_predicate` 31,
/// `minecraft:loot_table` 32, `minecraft:slot_source` 50), `minecraft:vec2`
/// (60), and the uncentered `minecraft:vec3` form are represented as `Raw`
/// with their exact property bytes.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandArgument {
    /// `brigadier:bool` — no properties.
    Bool,
    /// `brigadier:integer` — flags byte + optional i32 min/max
    /// (`IntegerArgumentInfo.serializeToNetwork`).
    Integer { min: Option<i32>, max: Option<i32> },
    /// `brigadier:long` — flags byte + optional i64 min/max.
    Long { min: Option<i64>, max: Option<i64> },
    /// `brigadier:float` — flags byte + optional f32 min/max.
    Float { min: Option<f32>, max: Option<f32> },
    /// `brigadier:double` — flags byte + optional f64 min/max.
    Double { min: Option<f64>, max: Option<f64> },
    /// `brigadier:string` — VarInt `StringType` ordinal.
    String(StringArgumentKind),
    /// `minecraft:entity` — flags byte (`1` single, `2` players only).
    Entity { single: bool, players_only: bool },
    /// `minecraft:game_profile` — singleton (no properties).
    GameProfile,
    /// `minecraft:block_pos` — singleton.
    BlockPos,
    /// `minecraft:vec3` — one boolean center-corrected flag. This unit variant
    /// is the centered form (`true`); the uncentered form
    /// (`/particle … delta`) is `Raw { id: 61, bytes: vec![0] }`.
    Vec3,
    /// `minecraft:item_stack` — singleton.
    ItemStack,
    /// `minecraft:message` — singleton.
    Message,
    /// `minecraft:resource_location` — singleton.
    ResourceLocation,
    /// `minecraft:time` — i32 minimum.
    Time { min: i32 },
    /// Any other registered parser: `command_argument_type` registry id +
    /// verbatim property bytes. `id` must be ≥ 0. This also carries the
    /// one-byte vector flags (`minecraft:vec2` 60 centered is `vec![1]`,
    /// uncentered `vec![0]`) and the exact `VarInt` `context_key_set` bytes of
    /// the context providers (7/8), loot parsers (30/31/32) and slot source (50).
    Raw { id: i32, bytes: Vec<u8> },
}

impl CommandArgument {
    /// `command_argument_type` registry id (26.4 alphabetical order: `0..=62`).
    fn parser_id(&self) -> i32 {
        match self {
            CommandArgument::Bool => 4,
            CommandArgument::Double { .. } => 11,
            CommandArgument::Entity { .. } => 12,
            CommandArgument::Float { .. } => 15,
            CommandArgument::GameProfile => 18,
            CommandArgument::BlockPos => 1,
            CommandArgument::Integer { .. } => 24,
            CommandArgument::ItemStack => 28,
            CommandArgument::Long { .. } => 29,
            CommandArgument::Message => 33,
            CommandArgument::ResourceLocation => 44,
            CommandArgument::String(StringArgumentKind::GreedyPhrase) => 20,
            CommandArgument::String(StringArgumentKind::QuotablePhrase) => 42,
            CommandArgument::String(StringArgumentKind::SingleWord) => 62,
            CommandArgument::Time { .. } => 58,
            CommandArgument::Vec3 => 61,
            CommandArgument::Raw { id, .. } => *id,
        }
    }

    /// 26.4 `SerializableArgument` stream-codec property body.
    fn encode_properties(&self, out: &mut Vec<u8>) {
        match self {
            CommandArgument::Bool
            | CommandArgument::GameProfile
            | CommandArgument::BlockPos
            | CommandArgument::ItemStack
            | CommandArgument::Message
            | CommandArgument::ResourceLocation
            | CommandArgument::String(_) => {}
            CommandArgument::Vec3 => true.encode(out),
            CommandArgument::Integer { min, max } => write_number_flags(out, *min, *max, |v, o| v.encode(o)),
            CommandArgument::Long { min, max } => write_number_flags(out, *min, *max, |v, o| v.encode(o)),
            CommandArgument::Float { min, max } => write_number_flags(out, *min, *max, |v, o| v.encode(o)),
            CommandArgument::Double { min, max } => write_number_flags(out, *min, *max, |v, o| v.encode(o)),
            CommandArgument::Entity { single, players_only } => {
                ((*single as u8) | ((*players_only as u8) << 1)).encode(out);
            }
            // 26.4 `TimeArgument.STREAM_CODEC`: `MinMaxBounds$Bounds` of `i32` (flags byte + optional min/max).
            CommandArgument::Time { min } => write_number_flags(out, Some(*min), None, |v, o| v.encode(o)),
            CommandArgument::Raw { bytes, .. } => write_bytes(out, bytes),
        }
    }
}

fn write_number_flags<T: Copy>(out: &mut Vec<u8>, min: Option<T>, max: Option<T>, put: impl Fn(T, &mut Vec<u8>)) {
    let mut flags = 0u8;
    if min.is_some() {
        flags |= 1;
    }
    if max.is_some() {
        flags |= 2;
    }
    flags.encode(out);
    if let Some(v) = min {
        put(v, out);
    }
    if let Some(v) = max {
        put(v, out);
    }
}

/// One node of the brigadier command graph
/// (`ClientboundCommandsPacket.Entry`). `stub` determines the node type
/// inside the flag byte.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandNodeStub {
    /// Type 0 — no extra fields.
    Root,
    /// Type 1 — literal name (`utf8`).
    Literal { name: String },
    /// Type 2 — argument: name, parser id + properties, optional
    /// suggestion id (`FLAG_CUSTOM_SUGGESTIONS`).
    Argument {
        name: String,
        properties: CommandArgument,
        /// Suggestion provider id, e.g. `minecraft:ask_server`.
        /// `Some` sets `FLAG_CUSTOM_SUGGESTIONS` (0x10).
        suggestion: Option<Identifier>,
    },
}

/// `ClientboundCommandsPacket.Entry` — `byte flags`, `VarInt children[]`,
/// optional `VarInt redirect` (`FLAG_REDIRECT`), then the stub payload
/// (literal name, or argument `utf8 name` + `VarInt parserId` + properties +
/// optional suggestion id).
#[derive(Debug, Clone, PartialEq)]
pub struct CommandNode {
    /// Index of the redirect target in `entries` when `redirect` is `Some`.
    pub redirect: Option<i32>,
    pub executable: bool,
    /// `FLAG_RESTRICTED` (0x20) — permission-gated node.
    pub restricted: bool,
    /// Child node indices (`VarInt` array).
    pub children: Vec<i32>,
    pub stub: CommandNodeStub,
}

impl CommandNode {
    /// Root of a tree (`type ROOT`, no stub payload).
    pub fn root(children: Vec<i32>) -> Self {
        Self { redirect: None, executable: false, restricted: false, children, stub: CommandNodeStub::Root }
    }
    pub fn literal(name: impl Into<String>, children: Vec<i32>, executable: bool) -> Self {
        Self { redirect: None, executable, restricted: false, children, stub: CommandNodeStub::Literal { name: name.into() } }
    }
    pub fn argument(
        name: impl Into<String>,
        properties: CommandArgument,
        children: Vec<i32>,
        executable: bool,
    ) -> Self {
        Self {
            redirect: None,
            executable,
            restricted: false,
            children,
            stub: CommandNodeStub::Argument { name: name.into(), properties, suggestion: None },
        }
    }

    fn flags(&self) -> u8 {
        let mut flags = match &self.stub {
            CommandNodeStub::Root => command_flags::TYPE_ROOT,
            CommandNodeStub::Literal { .. } => command_flags::TYPE_LITERAL,
            CommandNodeStub::Argument { .. } => command_flags::TYPE_ARGUMENT,
        };
        if self.executable {
            flags |= command_flags::FLAG_EXECUTABLE;
        }
        if self.redirect.is_some() {
            flags |= command_flags::FLAG_REDIRECT;
        }
        if let CommandNodeStub::Argument { suggestion: Some(_), .. } = &self.stub {
            flags |= command_flags::FLAG_CUSTOM_SUGGESTIONS;
        }
        if self.restricted {
            flags |= command_flags::FLAG_RESTRICTED;
        }
        flags
    }

    fn encode(&self, out: &mut Vec<u8>) {
        self.flags().encode(out);
        VarInt(self.children.len() as i32).encode(out);
        for c in &self.children {
            VarInt(*c).encode(out);
        }
        if let Some(redirect) = self.redirect {
            VarInt(redirect).encode(out);
        }
        match &self.stub {
            CommandNodeStub::Root => {}
            CommandNodeStub::Literal { name } => name.encode(out),
            CommandNodeStub::Argument { name, properties, suggestion } => {
                name.encode(out);
                VarInt(properties.parser_id()).encode(out);
                properties.encode_properties(out);
                if let Some(s) = suggestion {
                    // 26.4 `SerializableSuggestionTypes.STREAM_CODEC`: VarInt id in
                    // `minecraft:command_suggestion_type` (`0=ask_server`, `1=available_sounds`,
                    // `2=summonable_entities`, `3=post_effects`, `4=literal`).
                    let sid = mc_data::registry::protocol_id(
                        "minecraft:command_suggestion_type",
                        &s.to_string(),
                    )
                    .unwrap_or(0);
                    VarInt(sid).encode(out);
                    // `minecraft:literal` (id 4) carries a VarInt-counted list of strings.
                    if sid == 4 {
                        VarInt(0).encode(out);
                    }
                }
            }
        }
    }

    fn decode(r: &mut &[u8]) -> Result<CommandNode, DecodeError> {
        let flags = u8::decode(r)?;
        let children_len = crate::types::read_count(r, 65536)?;
        let mut children = Vec::with_capacity(children_len.min(r.len()));
        for _ in 0..children_len {
            children.push(VarInt::decode(r)?.0);
        }
        let redirect = if flags & command_flags::FLAG_REDIRECT != 0 { Some(VarInt::decode(r)?.0) } else { None };
        let stub = match flags & command_flags::MASK_TYPE {
            0 => CommandNodeStub::Root,
            1 => CommandNodeStub::Literal { name: String::decode(r)? },
            _ => {
                let name = String::decode(r)?;
                let id = VarInt::decode(r)?.0;
                let properties = decode_argument_properties(id, r)?;
                let suggestion = if flags & command_flags::FLAG_CUSTOM_SUGGESTIONS != 0 {
                    let sid = VarInt::decode(r)?.0;
                    // `minecraft:literal` (id 4) carries a VarInt-counted list of strings.
                    if sid == 4 {
                        let n = crate::types::read_count(r, 65536)?;
                        for _ in 0..n {
                            let _ = String::decode(r)?;
                        }
                    }
                    let path = match sid {
                        1 => "available_sounds",
                        2 => "summonable_entities",
                        3 => "post_effects",
                        4 => "literal",
                        _ => "ask_server",
                    };
                    Some(Identifier::vanilla(path))
                } else {
                    None
                };
                CommandNodeStub::Argument { name, properties, suggestion }
            }
        };
        Ok(CommandNode {
            redirect,
            executable: flags & command_flags::FLAG_EXECUTABLE != 0,
            restricted: flags & command_flags::FLAG_RESTRICTED != 0,
            children,
            stub,
        })
    }
}

fn read_number_flags<T>(r: &mut &[u8], get: impl Fn(&mut &[u8]) -> Result<T, DecodeError>) -> Result<(Option<T>, Option<T>), DecodeError> {
    let flags = u8::decode(r)?;
    let min = if flags & 1 != 0 { Some(get(r)?) } else { None };
    let max = if flags & 2 != 0 { Some(get(r)?) } else { None };
    Ok((min, max))
}

/// Decode one `VarInt` and return its exact wire bytes so `CommandArgument::Raw`
/// re-encodes the context id byte-for-byte.
fn read_raw_varint(r: &mut &[u8]) -> Result<Vec<u8>, DecodeError> {
    let before = *r;
    let _ = VarInt::decode(r)?;
    let consumed = before.len() - r.len();
    Ok(before[..consumed].to_vec())
}

/// 26.4 `command_argument_type` registry ids (`0..=62`, alphabetical).
fn decode_argument_properties(id: i32, r: &mut &[u8]) -> Result<CommandArgument, DecodeError> {
    Ok(match id {
        1 => CommandArgument::BlockPos,
        4 => CommandArgument::Bool,
        11 => {
            let (min, max) = read_number_flags(r, |s| f64::decode(s))?;
            CommandArgument::Double { min, max }
        }
        12 => {
            let flags = u8::decode(r)?;
            CommandArgument::Entity { single: flags & 1 != 0, players_only: flags & 2 != 0 }
        }
        15 => {
            let (min, max) = read_number_flags(r, |s| f32::decode(s))?;
            CommandArgument::Float { min, max }
        }
        18 => CommandArgument::GameProfile,
        20 => CommandArgument::String(StringArgumentKind::GreedyPhrase),
        24 => {
            let (min, max) = read_number_flags(r, |s| i32::decode(s))?;
            CommandArgument::Integer { min, max }
        }
        28 => CommandArgument::ItemStack,
        29 => {
            let (min, max) = read_number_flags(r, |s| i64::decode(s))?;
            CommandArgument::Long { min, max }
        }
        7 | 8 | 30 | 31 | 32 | 50 => {
            // One `VarInt` `minecraft:context_key_set` id; preserve wire bytes.
            CommandArgument::Raw { id, bytes: read_raw_varint(r)? }
        }
        33 => CommandArgument::Message,
        41 => {
            // `minecraft:pattern` (`PatternStringArgument`): utf8 pattern + optional Text message.
            let mut bytes = Vec::new();
            String::decode(r)?.encode(&mut bytes);
            let has_msg = bool::decode(r)?;
            has_msg.encode(&mut bytes);
            if has_msg {
                Text::decode(r)?.encode(&mut bytes);
            }
            CommandArgument::Raw { id, bytes }
        }
        42 => CommandArgument::String(StringArgumentKind::QuotablePhrase),
        43 | 45 | 46 => {
            // `resource` (43), `resource_or_tag` (45), `resource_selector` (46): 1 registry Identifier.
            let mut bytes = Vec::new();
            Identifier::decode(r)?.encode(&mut bytes);
            CommandArgument::Raw { id, bytes }
        }
        44 => CommandArgument::ResourceLocation,
        48 => CommandArgument::Raw { id: 48, bytes: vec![u8::decode(r)?] },
        58 => {
            let (min, _max) = read_number_flags(r, |s| i32::decode(s))?;
            CommandArgument::Time { min: min.unwrap_or(0) }
        }
        60 => {
            // `minecraft:vec2`: one boolean center-corrected flag.
            let center_corrected = bool::decode(r)? as u8;
            CommandArgument::Raw { id, bytes: vec![center_corrected] }
        }
        61 => {
            // `minecraft:vec3`: one boolean center-corrected flag; only the
            // centered form has a typed variant.
            if bool::decode(r)? {
                CommandArgument::Vec3
            } else {
                CommandArgument::Raw { id, bytes: vec![0] }
            }
        }
        62 => CommandArgument::String(StringArgumentKind::SingleWord),
        // Singleton argument types (empty property body).
        0 | 2 | 3 | 5 | 6 | 9 | 10 | 13 | 14 | 16 | 17 | 19 | 21 | 22 | 23 | 25 | 26
        | 27 | 34 | 35 | 36 | 37 | 38 | 39 | 40 | 47 | 49 | 51 | 52 | 53
        | 54 | 55 | 56 | 57 | 59 => CommandArgument::Raw { id, bytes: Vec::new() },
        other => {
            return Err(DecodeError::Other(format!(
                "unmodelled command_argument_type id {other}"
            )))
        }
    })
}

/// `ClientboundCommandsPacket`: `VarInt`-counted node entries in vanilla's
/// BFS order then `VarInt rootIndex`.
#[derive(Debug, Clone, PartialEq)]
pub struct Commands {
    pub entries: Vec<CommandNode>,
    /// Index into `entries` of the root node.
    pub root_index: i32,
}

impl Encode for Commands {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entries.len() as i32).encode(out);
        for e in &self.entries {
            e.encode(out);
        }
        VarInt(self.root_index).encode(out);
    }
}

impl<'a> Decode<'a> for Commands {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let len = crate::types::read_count(r, 65536)?;
        let mut entries = Vec::with_capacity(len.min(r.len()));
        for _ in 0..len {
            entries.push(CommandNode::decode(r)?);
        }
        let root_index = VarInt::decode(r)?.0;
        Ok(Self { entries, root_index })
    }
}

impl Commands {
    pub const ID: PacketId = mc_data::packets::play::clientbound::COMMANDS;
    /// 26.4 also registers `minecraft:commands` in the configuration phase.
    pub const CONFIG_ID: PacketId = mc_data::packets::configuration::clientbound::COMMANDS;

    /// Minimal tree: root only (declares no commands — vanilla servers must
    /// still send this so tab completion doesn't choke).
    pub fn empty() -> Self {
        Self { entries: vec![CommandNode::root(Vec::new())], root_index: 0 }
    }
}

// ---------------------------------------------------------------------------
// Suggestions / completions
// ---------------------------------------------------------------------------

/// `ClientboundCommandSuggestionsPacket.Entry`: `utf8 text` + optional
/// `Component tooltip`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSuggestionEntry {
    pub text: String,
    pub tooltip: Option<Text>,
}

/// `ClientboundCommandSuggestionsPacket`: `VarInt id` (request id echoed),
/// `VarInt start`, `VarInt length`, `List<Entry>`.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandSuggestions {
    /// Request id (`ServerboundCommandSuggestionPacket.transactionId`).
    pub id: i32,
    /// `StringRange` start of the suggestion span.
    pub start: i32,
    /// `StringRange` length.
    pub length: i32,
    pub suggestions: Vec<CommandSuggestionEntry>,
}

impl Encode for CommandSuggestions {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        VarInt(self.start).encode(out);
        VarInt(self.length).encode(out);
        VarInt(self.suggestions.len() as i32).encode(out);
        for e in &self.suggestions {
            e.text.encode(out);
            write_opt_text(out, &e.tooltip);
        }
    }
}

impl CommandSuggestions {
    pub const ID: PacketId = mc_data::packets::play::clientbound::COMMAND_SUGGESTIONS;
}

/// `ClientboundCustomChatCompletionsPacket.Action` (VarInt enum).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ChatCompletionAction {
    Add = 0,
    Remove = 1,
    Set = 2,
}

/// `ClientboundCustomChatCompletionsPacket`: `Action` enum + `utf8` list.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomChatCompletions {
    pub action: ChatCompletionAction,
    pub entries: Vec<String>,
}

impl Encode for CustomChatCompletions {
    fn encode(&self, out: &mut Vec<u8>) {
        write_enum(out, self.action as i32);
        VarInt(self.entries.len() as i32).encode(out);
        for e in &self.entries {
            e.encode(out);
        }
    }
}

impl CustomChatCompletions {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CUSTOM_CHAT_COMPLETIONS;
}

// ---------------------------------------------------------------------------
// Server data / custom payloads / dialogs
// ---------------------------------------------------------------------------

/// `ClientboundServerDataPacket`: `Component motd` + optional PNG icon bytes
/// (`byte[]` → VarInt length prefix).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerData {
    pub motd: Text,
    pub icon_bytes: Option<Vec<u8>>,
}

impl Encode for ServerData {
    fn encode(&self, out: &mut Vec<u8>) {
        self.motd.encode(out);
        match &self.icon_bytes {
            Some(b) => {
                true.encode(out);
                write_byte_array(out, b);
            }
            None => false.encode(out),
        }
    }
}

impl ServerData {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SERVER_DATA;
}

/// `ClientboundCustomPayloadPacket` (play state uses the common-state codec
/// `CustomPacketPayload.codec`): `Identifier channel` + payload bytes
/// (`BrandPayload` is `minecraft:brand` + `utf8`).
///
/// `payload` is verbatim bytes (already encoded); use
/// [`CustomPayload::brand`] for the brand channel.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomPayload {
    pub channel: Identifier,
    pub payload: Bytes,
}

impl CustomPayload {
    /// `BrandPayload` — `minecraft:brand` + utf8 brand string.
    pub fn brand(brand: &str) -> Self {
        let mut payload = Vec::with_capacity(brand.len() + 5);
        write_utf8(&mut payload, brand, 32767);
        Self { channel: Identifier::new("minecraft", "brand"), payload: Bytes::from(payload) }
    }
}

impl Encode for CustomPayload {
    fn encode(&self, out: &mut Vec<u8>) {
        self.channel.encode(out);
        write_bytes(out, &self.payload);
    }
}

impl<'a> Decode<'a> for CustomPayload {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let channel = Identifier::decode(r)?;
        let payload = Bytes::copy_from_slice(r);
        *r = &[];
        Ok(Self { channel, payload })
    }
}

/// `ClientboundShowDialogPacket`: `Holder<Dialog>` —
/// `ByteBufCodecs.holder(DIALOG, fromCodecWithRegistriesTrusted(DIRECT_CODEC))`,
/// i.e. `VarInt entry+1` registry reference or `VarInt 0` + the dialog's
/// NBT (`Codec`) form.
#[derive(Debug, Clone, PartialEq)]
pub enum ShowDialog {
    /// Registry reference to a `minecraft:dialog` entry.
    Reference(i32),
    /// Inline dialog value as an NBT compound (vanilla `DIRECT_CODEC`
    /// over NbtOps).
    Inline(mc_nbt::Compound),
}

impl Encode for ShowDialog {
    fn encode(&self, out: &mut Vec<u8>) {
        match self {
            ShowDialog::Reference(id) => VarInt(*id + 1).encode(out),
            ShowDialog::Inline(c) => {
                VarInt(0).encode(out);
                write_compound(c, out);
            }
        }
    }
}

impl<'a> Decode<'a> for ShowDialog {
    /// `ByteBufCodecs.holder` decode: `entry+1` or `0` + the inline NBT
    /// (`readNbt` → network tag; a non-compound inline value cannot occur for
    /// the dialog registry).
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let entry = VarInt::decode(r)?.0;
        if entry != 0 {
            return Ok(ShowDialog::Reference(entry - 1));
        }
        let tag = mc_nbt::binary::read_network(r).map_err(|e| DecodeError::Nbt(e.to_string()))?;
        match tag {
            mc_nbt::Tag::Compound(c) => Ok(ShowDialog::Inline(c)),
            other => Err(DecodeError::Nbt(format!(
                "inline dialog must be a compound, got {}",
                other.type_name()
            ))),
        }
    }
}

impl ShowDialog {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SHOW_DIALOG;

    pub fn reference_entry(entry_id: i32) -> Self {
        ShowDialog::Reference(entry_id)
    }
}

/// `ClientboundClearDialogPacket` — unit packet (empty body).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClearDialog;

impl Encode for ClearDialog {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl<'a> Decode<'a> for ClearDialog {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(ClearDialog)
    }
}

impl ClearDialog {
    pub const ID: PacketId = mc_data::packets::play::clientbound::CLEAR_DIALOG;
}

// ---------------------------------------------------------------------------
// Resource packs / transfer / cookies
// ---------------------------------------------------------------------------

/// `ClientboundResourcePackPushPacket` (common state codec):
/// `UUID id`, `utf8 url`, `utf8 hash` (max 40 chars), `bool required`,
/// optional `Component prompt`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourcePackPush {
    pub id: Uuid,
    pub url: String,
    /// SHA-1 hex, max 40 chars (vanilla `MAX_HASH_LENGTH`).
    pub hash: String,
    pub required: bool,
    pub prompt: Option<Text>,
}

impl ResourcePackPush {
    pub const MAX_HASH_LENGTH: usize = 40;
}

impl Encode for ResourcePackPush {
    fn encode(&self, out: &mut Vec<u8>) {
        self.id.encode(out);
        self.url.encode(out);
        write_utf8(out, &self.hash, Self::MAX_HASH_LENGTH);
        self.required.encode(out);
        write_opt_text(out, &self.prompt);
    }
}

impl<'a> Decode<'a> for ResourcePackPush {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self {
            id: Uuid::decode(r)?,
            url: String::decode(r)?,
            hash: read_utf8(r, Self::MAX_HASH_LENGTH)?,
            required: bool::decode(r)?,
            prompt: read_opt_text(r)?,
        })
    }
}

impl ResourcePackPush {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RESOURCE_PACK_PUSH;
}

/// `ClientboundResourcePackPopPacket`: optional `UUID` (`None` pops all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourcePackPop {
    pub id: Option<Uuid>,
}

impl Encode for ResourcePackPop {
    fn encode(&self, out: &mut Vec<u8>) {
        match self.id {
            Some(u) => {
                true.encode(out);
                u.encode(out);
            }
            None => false.encode(out),
        }
    }
}

impl<'a> Decode<'a> for ResourcePackPop {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self { id: if bool::decode(r)? { Some(Uuid::decode(r)?) } else { None } })
    }
}

impl ResourcePackPop {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RESOURCE_PACK_POP;
}

/// `ClientboundTransferPacket` (26.4): `utf8 host` + `VarInt port` + `map(utf8, utf8) properties`.
#[derive(Debug, Clone, PartialEq)]
pub struct Transfer {
    pub host: String,
    pub port: i32,
    pub properties: Vec<(String, String)>,
}

impl Encode for Transfer {
    fn encode(&self, out: &mut Vec<u8>) {
        self.host.encode(out);
        VarInt(self.port).encode(out);
        VarInt(self.properties.len() as i32).encode(out);
        for (k, v) in &self.properties {
            k.encode(out);
            v.encode(out);
        }
    }
}

impl Decode<'_> for Transfer {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let host = String::decode(r)?;
        let port = VarInt::decode(r)?.0;
        let len = crate::types::read_count(r, 1024)?;
        let mut properties = Vec::with_capacity(len.min(r.len()));
        for _ in 0..len {
            let k = String::decode(r)?;
            let v = String::decode(r)?;
            properties.push((k, v));
        }
        Ok(Transfer { host, port, properties })
    }
}

impl Transfer {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TRANSFER;
}

/// `ClientboundStoreCookiePacket`: `Identifier key` + `byte[]` payload
/// (`PAYLOAD_STREAM_CODEC` = `byteArray(5120)` — VarInt length, max 5120).
#[derive(Debug, Clone, PartialEq)]
pub struct StoreCookie {
    pub key: Identifier,
    pub payload: Vec<u8>,
}

impl StoreCookie {
    pub const MAX_PAYLOAD_SIZE: usize = 5120;
}

impl Encode for StoreCookie {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key.encode(out);
        // `ByteBufCodecs.byteArray(5120)`: writeByteArray = VarInt len + bytes.
        debug_assert!(self.payload.len() <= Self::MAX_PAYLOAD_SIZE);
        write_byte_array(out, &self.payload);
    }
}

impl<'a> Decode<'a> for StoreCookie {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(Self { key: Identifier::decode(r)?, payload: read_byte_array(r, Self::MAX_PAYLOAD_SIZE)?.to_vec() })
    }
}

impl StoreCookie {
    pub const ID: PacketId = mc_data::packets::play::clientbound::STORE_COOKIE;
}

// ---------------------------------------------------------------------------
// Recipe book / advancements / stats
// ---------------------------------------------------------------------------

/// `RecipeBookSettings.TypeSettings` — two booleans (`open`, `filtering`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecipeBookTypeSettings {
    pub open: bool,
    pub filtering: bool,
}

/// `RecipeBookSettings` — four `TypeSettings` in order
/// crafting, furnace, blast furnace, smoker (`RecipeBookSettings.STREAM_CODEC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecipeBookSettings {
    pub crafting: RecipeBookTypeSettings,
    pub furnace: RecipeBookTypeSettings,
    pub blast_furnace: RecipeBookTypeSettings,
    pub smoker: RecipeBookTypeSettings,
}

impl Encode for RecipeBookSettings {
    fn encode(&self, out: &mut Vec<u8>) {
        for s in [&self.crafting, &self.furnace, &self.blast_furnace, &self.smoker] {
            s.open.encode(out);
            s.filtering.encode(out);
        }
    }
}

/// `ClientboundRecipeBookSettingsPacket`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SetRecipeBookSettings {
    pub book_settings: RecipeBookSettings,
}

impl Encode for SetRecipeBookSettings {
    fn encode(&self, out: &mut Vec<u8>) {
        self.book_settings.encode(out);
    }
}

impl SetRecipeBookSettings {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RECIPE_BOOK_SETTINGS;
}

/// `SelectableRecipe.SingleInputEntry` (`noRecipeCodec` form):
/// `Ingredient` (`holderSet(ITEM)`) + `SlotDisplay` option display.
#[derive(Debug, Clone, PartialEq)]
pub struct StonecutterEntry {
    /// Ingredient as a `HolderSet<Item>` (`Ingredient.CONTENTS_STREAM_CODEC`).
    pub input: HolderSet,
    /// `SelectableRecipe.optionDisplay` (`SlotDisplay.STREAM_CODEC` value —
    /// encoded via [`encode_slot_display`]).
    pub option_display: SlotDisplay,
}

/// Minimal `SlotDisplay` (`ByteBufCodecs.registry(SLOT_DISPLAY).dispatch`)
/// covering the recipes we send: registry ids from
/// `registries.json:minecraft:slot_display`.
#[derive(Debug, Clone, PartialEq)]
pub enum SlotDisplay {
    /// `minecraft:empty` (0) — unit.
    Empty,
    /// `minecraft:any_fuel` (1) — unit.
    AnyFuel,
    /// `minecraft:with_any_potion` (2) — nested display.
    WithAnyPotion(Box<SlotDisplay>),
    /// `minecraft:only_with_component` (3) — display + data component type
    /// registry id (`DataComponentType.STREAM_CODEC` = `registry(DATA_COMPONENT_TYPE)`).
    OnlyWithComponent { source: Box<SlotDisplay>, component: i32 },
    /// `minecraft:item` (4) — raw `minecraft:item` protocol id (vanilla's
    /// `Item.STREAM_CODEC`; the +1 holder offset never reaches the item
    /// wire — air has no holder, oracle-verified).
    Item(i32),
    /// `minecraft:item_stack` (5) — `ItemStackTemplate`.
    ItemStack(ItemStackTemplate),
    /// `minecraft:tag` (6) — 26.3's `TagSlotDisplay(HolderSet<Item>)`
    /// (`.vanilla-26.3/src/SlotDisplay`,
    /// `ByteBufCodecs.holderSet(Registries.ITEM)`), i.e. the same
    /// `HolderSet` form as an ingredient: `VarInt 0` + tag location, or
    /// `VarInt n+1` + `n` item-entry ids. 26.2 sent a bare `TagKey`
    /// location here (`TagKey.streamCodec`, `SlotDisplay` of the
    /// 26.2 tree), which is why a `minecraft:tag` display no longer decodes.
    Tag(HolderSet),
    /// `minecraft:dyed` (7) — dye + target.
    Dyed { dye: Box<SlotDisplay>, target: Box<SlotDisplay> },
    /// `minecraft:smithing_trim` (8) — base + material + `Holder<TrimPattern>`
    /// (`TrimPattern.STREAM_CODEC` = `holder(TRIM_PATTERN)` → id+1, 0=inline;
    /// TrimPattern).
    SmithingTrim { base: Box<SlotDisplay>, material: Box<SlotDisplay>, pattern: i32 },
    /// `minecraft:with_remainder` (9) — input + remainder.
    WithRemainder { input: Box<SlotDisplay>, remainder: Box<SlotDisplay> },
    /// `minecraft:composite` (10) — list of displays.
    Composite(Vec<SlotDisplay>),
    /// Fallback: explicit type id + verbatim body bytes.
    Raw { type_id: i32, bytes: Vec<u8> },
}

fn slot_display_id(d: &SlotDisplay) -> i32 {
    match d {
        SlotDisplay::Empty => 0,
        SlotDisplay::AnyFuel => 1,
        SlotDisplay::WithAnyPotion(_) => 2,
        SlotDisplay::OnlyWithComponent { .. } => 3,
        SlotDisplay::Item(_) => 4,
        SlotDisplay::ItemStack(_) => 5,
        SlotDisplay::Tag(_) => 6,
        SlotDisplay::Dyed { .. } => 7,
        SlotDisplay::SmithingTrim { .. } => 8,
        SlotDisplay::WithRemainder { .. } => 9,
        SlotDisplay::Composite(_) => 10,
        SlotDisplay::Raw { type_id, .. } => *type_id,
    }
}

/// `SlotDisplay.STREAM_CODEC` encode: VarInt type id + body.
pub fn encode_slot_display(d: &SlotDisplay, out: &mut Vec<u8>) {
    VarInt(slot_display_id(d)).encode(out);
    match d {
        SlotDisplay::Empty | SlotDisplay::AnyFuel => {}
        SlotDisplay::WithAnyPotion(inner) => encode_slot_display(inner, out),
        SlotDisplay::OnlyWithComponent { source, component } => {
            encode_slot_display(source, out);
            VarInt(*component).encode(out);
        }
        SlotDisplay::Item(item_id) => VarInt(*item_id).encode(out),
        SlotDisplay::ItemStack(stack) => stack.encode(out),
        SlotDisplay::Tag(set) => set.encode(out),
        SlotDisplay::Dyed { dye, target } => {
            encode_slot_display(dye, out);
            encode_slot_display(target, out);
        }
        SlotDisplay::SmithingTrim { base, material, pattern } => {
            encode_slot_display(base, out);
            encode_slot_display(material, out);
            RegistryHolder::for_entry(*pattern).encode(out);
        }
        SlotDisplay::WithRemainder { input, remainder } => {
            encode_slot_display(input, out);
            encode_slot_display(remainder, out);
        }
        SlotDisplay::Composite(list) => {
            VarInt(list.len() as i32).encode(out);
            for s in list {
                encode_slot_display(s, out);
            }
        }
        SlotDisplay::Raw { bytes, .. } => write_bytes(out, bytes),
    }
}

/// `RecipePropertySet` (`STREAM_CODEC` = `Item.STREAM_CODEC` list): a list of
/// item ids — raw `minecraft:item` protocol ids, oracle-verified against
/// `declare_recipes` (furnace_input carries cobblestone as 35, not 36;
/// the +1 holder offset never reaches the item wire).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecipePropertySet {
    /// `minecraft:item` registry entry ids (written verbatim).
    pub items: Vec<i32>,
}

impl Encode for RecipePropertySet {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.items.len() as i32).encode(out);
        for id in &self.items {
            VarInt(*id).encode(out);
        }
    }
}

/// `ClientboundUpdateRecipesPacket`
/// (`map(ResourceKey.recipe_property_set -> RecipePropertySet)` +
/// `SelectableRecipe.SingleInputSet.noRecipeCodec()` for stonecutter).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateRecipes {
    /// `resource_key(RECIPE_PROPERTY_SET)` → property set, as `(key_location,
    /// item-holder-entry-ids)` pairs; preserves insertion order.
    pub item_sets: Vec<(Identifier, RecipePropertySet)>,
    /// `SelectableRecipe.SingleInputEntry` list (stonecutter recipes).
    pub stonecutter_recipes: Vec<StonecutterEntry>,
}

impl Encode for UpdateRecipes {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.item_sets.len() as i32).encode(out);
        for (key, set) in &self.item_sets {
            key.encode(out);
            set.encode(out);
        }
        VarInt(self.stonecutter_recipes.len() as i32).encode(out);
        for e in &self.stonecutter_recipes {
            e.input.encode(out);
            encode_slot_display(&e.option_display, out);
        }
    }
}

impl UpdateRecipes {
    pub const ID: PacketId = mc_data::packets::play::clientbound::UPDATE_RECIPES;

    /// Empty packet — no recipe sets and no stonecutter entries (what a
    /// no-crafting server sends after the recipe registry data).
    pub fn empty() -> Self {
        Self::default()
    }
}

// --- Decoders: the testkit's fake client reads the recipe-book packets back ---

impl<'a> Decode<'a> for RecipePropertySet {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        let mut items = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            items.push(VarInt::decode(r)?.0);
        }
        Ok(RecipePropertySet { items })
    }
}

impl<'a> Decode<'a> for UpdateRecipes {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        let mut item_sets = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            item_sets.push((Identifier::decode(r)?, RecipePropertySet::decode(r)?));
        }
        let m = VarInt::decode(r)?.0;
        let mut stonecutter_recipes = Vec::with_capacity((m.max(0) as usize).min(r.len()));
        for _ in 0..m {
            stonecutter_recipes.push(StonecutterEntry {
                input: HolderSet::decode(r)?,
                option_display: SlotDisplay::decode(r)?,
            });
        }
        Ok(UpdateRecipes { item_sets, stonecutter_recipes })
    }
}

impl<'a> Decode<'a> for StonecutterEntry {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(StonecutterEntry { input: HolderSet::decode(r)?, option_display: SlotDisplay::decode(r)? })
    }
}

impl<'a> Decode<'a> for SlotDisplay {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        Ok(match id {
            0 => SlotDisplay::Empty,
            1 => SlotDisplay::AnyFuel,
            2 => SlotDisplay::WithAnyPotion(Box::new(SlotDisplay::decode(r)?)),
            3 => SlotDisplay::OnlyWithComponent {
                source: Box::new(SlotDisplay::decode(r)?),
                component: VarInt::decode(r)?.0,
            },
            4 => SlotDisplay::Item(VarInt::decode(r)?.0),
            5 => SlotDisplay::ItemStack(ItemStackTemplate::decode(r)?),
            6 => SlotDisplay::Tag(HolderSet::decode(r)?),
            7 => SlotDisplay::Dyed { dye: Box::new(SlotDisplay::decode(r)?), target: Box::new(SlotDisplay::decode(r)?) },
            8 => SlotDisplay::SmithingTrim {
                base: Box::new(SlotDisplay::decode(r)?),
                material: Box::new(SlotDisplay::decode(r)?),
                pattern: RegistryHolder::decode(r)?.entry_id(),
            },
            9 => SlotDisplay::WithRemainder { input: Box::new(SlotDisplay::decode(r)?), remainder: Box::new(SlotDisplay::decode(r)?) },
            10 => {
                let n = VarInt::decode(r)?.0;
                let mut list = Vec::with_capacity((n.max(0) as usize).min(r.len()));
                for _ in 0..n {
                    list.push(SlotDisplay::decode(r)?);
                }
                SlotDisplay::Composite(list)
            }
            other => return Err(DecodeError::InvalidEnum { what: "SlotDisplay", id: other }),
        })
    }
}

impl<'a> Decode<'a> for RecipeDisplay {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        Ok(match id {
            0 => RecipeDisplay::ShapelessCrafting {
                ingredients: read_slot_displays(r)?,
                result: Box::new(SlotDisplay::decode(r)?),
                crafting_station: Box::new(SlotDisplay::decode(r)?),
            },
            1 => RecipeDisplay::ShapedCrafting {
                width: VarInt::decode(r)?.0,
                height: VarInt::decode(r)?.0,
                ingredients: read_slot_displays(r)?,
                result: Box::new(SlotDisplay::decode(r)?),
                crafting_station: Box::new(SlotDisplay::decode(r)?),
            },
            2 => RecipeDisplay::Furnace {
                ingredient: Box::new(SlotDisplay::decode(r)?),
                fuel: Box::new(SlotDisplay::decode(r)?),
                result: Box::new(SlotDisplay::decode(r)?),
                crafting_station: Box::new(SlotDisplay::decode(r)?),
                duration: VarInt::decode(r)?.0,
                experience: f32::decode(r)?,
            },
            3 => RecipeDisplay::Stonecutter {
                input: Box::new(SlotDisplay::decode(r)?),
                result: Box::new(SlotDisplay::decode(r)?),
                crafting_station: Box::new(SlotDisplay::decode(r)?),
            },
            4 => RecipeDisplay::Smithing {
                template: Box::new(SlotDisplay::decode(r)?),
                base: Box::new(SlotDisplay::decode(r)?),
                addition: Box::new(SlotDisplay::decode(r)?),
                result: Box::new(SlotDisplay::decode(r)?),
                crafting_station: Box::new(SlotDisplay::decode(r)?),
            },
            other => return Err(DecodeError::InvalidEnum { what: "RecipeDisplay", id: other }),
        })
    }
}

fn read_slot_displays(r: &mut &[u8]) -> Result<Vec<SlotDisplay>, DecodeError> {
    let n = VarInt::decode(r)?.0;
    let mut out = Vec::with_capacity((n.max(0) as usize).min(r.len()));
    for _ in 0..n {
        out.push(SlotDisplay::decode(r)?);
    }
    Ok(out)
}

impl<'a> Decode<'a> for RecipeDisplayEntry {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let id = VarInt::decode(r)?.0;
        let display = RecipeDisplay::decode(r)?;
        let group = match VarInt::decode(r)?.0 {
            0 => None,
            v => Some(v - 1),
        };
        let category = VarInt::decode(r)?.0;
        let crafting_requirements = if bool::decode(r)? {
            let n = VarInt::decode(r)?.0;
            let mut list = Vec::with_capacity((n.max(0) as usize).min(r.len()));
            for _ in 0..n {
                list.push(HolderSet::decode(r)?);
            }
            Some(list)
        } else {
            None
        };
        Ok(RecipeDisplayEntry { id, display, group, category, crafting_requirements })
    }
}

impl<'a> Decode<'a> for RecipeBookAddEntry {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(RecipeBookAddEntry { contents: RecipeDisplayEntry::decode(r)?, flags: i8::decode(r)? })
    }
}

impl<'a> Decode<'a> for RecipeBookAdd {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        let mut entries = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            entries.push(RecipeBookAddEntry::decode(r)?);
        }
        Ok(RecipeBookAdd { entries, replace: bool::decode(r)? })
    }
}

impl<'a> Decode<'a> for RecipeBookRemove {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        let mut recipes = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            recipes.push(VarInt::decode(r)?.0);
        }
        Ok(RecipeBookRemove { recipes })
    }
}

impl<'a> Decode<'a> for PlaceGhostRecipe {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PlaceGhostRecipe { container_id: VarInt::decode(r)?.0, recipe_display: RecipeDisplay::decode(r)? })
    }
}

impl<'a> Decode<'a> for SetRecipeBookSettings {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let mut pair = || -> Result<RecipeBookTypeSettings, DecodeError> {
            Ok(RecipeBookTypeSettings { open: bool::decode(r)?, filtering: bool::decode(r)? })
        };
        Ok(SetRecipeBookSettings {
            book_settings: RecipeBookSettings {
                crafting: pair()?,
                furnace: pair()?,
                blast_furnace: pair()?,
                smoker: pair()?,
            },
        })
    }
}

/// `RecipeDisplay` — the recipe-book display entry (`RecipeDisplay.STREAM_CODEC`
/// = `registry(RECIPE_DISPLAY)` dispatch on the erased type; each variant's
/// body follows the id). `minecraft:recipe_display` protocol ids:
/// 0 crafting_shapeless, 1 crafting_shaped, 2 furnace, 3 stonecutter,
/// 4 smithing.
#[derive(Debug, Clone, PartialEq)]
pub enum RecipeDisplay {
    /// `ShapelessCraftingRecipeDisplay` (0): ingredients + result + station.
    ShapelessCrafting {
        ingredients: Vec<SlotDisplay>,
        result: Box<SlotDisplay>,
        crafting_station: Box<SlotDisplay>,
    },
    /// `ShapedCraftingRecipeDisplay` (1): width/height + row-major ingredients
    /// (`width * height` entries) + result + station.
    ShapedCrafting {
        width: i32,
        height: i32,
        ingredients: Vec<SlotDisplay>,
        result: Box<SlotDisplay>,
        crafting_station: Box<SlotDisplay>,
    },
    /// `FurnaceRecipeDisplay` (2).
    Furnace {
        ingredient: Box<SlotDisplay>,
        fuel: Box<SlotDisplay>,
        result: Box<SlotDisplay>,
        crafting_station: Box<SlotDisplay>,
        duration: i32,
        experience: f32,
    },
    /// `StonecutterRecipeDisplay` (3).
    Stonecutter {
        input: Box<SlotDisplay>,
        result: Box<SlotDisplay>,
        crafting_station: Box<SlotDisplay>,
    },
    /// `SmithingRecipeDisplay` (4).
    Smithing {
        template: Box<SlotDisplay>,
        base: Box<SlotDisplay>,
        addition: Box<SlotDisplay>,
        result: Box<SlotDisplay>,
        crafting_station: Box<SlotDisplay>,
    },
}

impl RecipeDisplay {
    /// `RecipeDisplay.type` registry id of the variant.
    pub fn type_id(&self) -> i32 {
        match self {
            RecipeDisplay::ShapelessCrafting { .. } => 0,
            RecipeDisplay::ShapedCrafting { .. } => 1,
            RecipeDisplay::Furnace { .. } => 2,
            RecipeDisplay::Stonecutter { .. } => 3,
            RecipeDisplay::Smithing { .. } => 4,
        }
    }
}

impl Encode for RecipeDisplay {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.type_id()).encode(out);
        match self {
            RecipeDisplay::ShapelessCrafting { ingredients, result, crafting_station } => {
                VarInt(ingredients.len() as i32).encode(out);
                for i in ingredients {
                    encode_slot_display(i, out);
                }
                encode_slot_display(result, out);
                encode_slot_display(crafting_station, out);
            }
            RecipeDisplay::ShapedCrafting { width, height, ingredients, result, crafting_station } => {
                VarInt(*width).encode(out);
                VarInt(*height).encode(out);
                VarInt(ingredients.len() as i32).encode(out);
                for i in ingredients {
                    encode_slot_display(i, out);
                }
                encode_slot_display(result, out);
                encode_slot_display(crafting_station, out);
            }
            RecipeDisplay::Furnace { ingredient, fuel, result, crafting_station, duration, experience } => {
                encode_slot_display(ingredient, out);
                encode_slot_display(fuel, out);
                encode_slot_display(result, out);
                encode_slot_display(crafting_station, out);
                VarInt(*duration).encode(out);
                experience.encode(out);
            }
            RecipeDisplay::Stonecutter { input, result, crafting_station } => {
                encode_slot_display(input, out);
                encode_slot_display(result, out);
                encode_slot_display(crafting_station, out);
            }
            RecipeDisplay::Smithing { template, base, addition, result, crafting_station } => {
                for d in [template, base, addition, result, crafting_station] {
                    encode_slot_display(d, out);
                }
            }
        }
    }
}

/// `RecipeDisplayEntry` — one recipe-book entry
/// (`RecipeDisplayEntry.STREAM_CODEC`): `RecipeDisplayId` (VarInt index) +
/// `RecipeDisplay` + `OptionalInt group` (0 = empty, else value + 1) +
/// `RecipeBookCategory` registry id + `Optional<List<Ingredient>>`
/// crafting requirements (`Ingredient.CONTENTS_STREAM_CODEC` per entry).
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeDisplayEntry {
    /// `RecipeDisplayId.index` — position in `RecipeManager.allDisplays`.
    pub id: i32,
    pub display: RecipeDisplay,
    /// `OptionalInt group` — `None` encodes as 0.
    pub group: Option<i32>,
    /// `minecraft:recipe_book_category` registry id.
    pub category: i32,
    /// `Optional<List<Ingredient>>`: `None` = a special (unplaceable) recipe.
    pub crafting_requirements: Option<Vec<HolderSet>>,
}

impl Encode for RecipeDisplayEntry {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.id).encode(out);
        self.display.encode(out);
        match self.group {
            None => VarInt(0).encode(out),
            Some(g) => VarInt(g + 1).encode(out),
        }
        VarInt(self.category).encode(out);
        match &self.crafting_requirements {
            None => false.encode(out),
            Some(reqs) => {
                true.encode(out);
                VarInt(reqs.len() as i32).encode(out);
                for r in reqs {
                    r.encode(out);
                }
            }
        }
    }
}

/// `ClientboundRecipeBookAddPacket.Entry` — a display plus the notification
/// (`1`) and highlight (`2`) flags.
#[derive(Debug, Clone, PartialEq)]
pub struct RecipeBookAddEntry {
    pub contents: RecipeDisplayEntry,
    pub flags: i8,
}

impl RecipeBookAddEntry {
    /// `Entry.contents` with the `notification`/`highlight` flag pair.
    pub fn new(contents: RecipeDisplayEntry, notification: bool, highlight: bool) -> Self {
        let flags = (if notification { 1 } else { 0 }) | (if highlight { 2 } else { 0 });
        Self { contents, flags }
    }
}

/// `ClientboundRecipeBookAddPacket` — `List<Entry>` + `replace` bool
/// (`ClientboundRecipeBookAddPacket`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecipeBookAdd {
    pub entries: Vec<RecipeBookAddEntry>,
    pub replace: bool,
}

impl Encode for RecipeBookAdd {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.entries.len() as i32).encode(out);
        for e in &self.entries {
            e.contents.encode(out);
            e.flags.encode(out);
        }
        self.replace.encode(out);
    }
}

impl RecipeBookAdd {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RECIPE_BOOK_ADD;
}

/// `ClientboundRecipeBookRemovePacket` — the removed `RecipeDisplayId`s.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecipeBookRemove {
    pub recipes: Vec<i32>,
}

impl Encode for RecipeBookRemove {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.recipes.len() as i32).encode(out);
        for id in &self.recipes {
            VarInt(*id).encode(out);
        }
    }
}

impl RecipeBookRemove {
    pub const ID: PacketId = mc_data::packets::play::clientbound::RECIPE_BOOK_REMOVE;
}

/// `ClientboundPlaceGhostRecipePacket` — `containerId` + `RecipeDisplay`
/// (`ClientboundPlaceGhostRecipePacket`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceGhostRecipe {
    pub container_id: i32,
    pub recipe_display: RecipeDisplay,
}

impl Encode for PlaceGhostRecipe {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.container_id).encode(out);
        self.recipe_display.encode(out);
    }
}

impl PlaceGhostRecipe {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PLACE_GHOST_RECIPE;
}

/// `DisplayInfo` (advancement display, `DisplayInfo.serializeToNetwork`):
/// title + description + `ItemStackTemplate` icon + `AdvancementType` enum +
/// int flags (`1` has background [then Identifier], `2` show toast,
/// `4` hidden).
///
/// The tree coordinates are NOT here in 26.3: `DisplayInfo` is a record of
/// exactly `(icon, title, description, background, type, showToast,
/// announceToChat, hidden)` (`.vanilla-26.3/src/DisplayInfo`)
/// and `serializeToNetwork` ends after the optional background
/// (`DisplayInfo`). They moved to
/// `ClientboundUpdateAdvancementsPacket.PositionedAdvancement`.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    pub title: Text,
    pub description: Text,
    pub icon: ItemStackTemplate,
    /// `AdvancementType` ordinal: 0 task, 1 challenge, 2 goal.
    pub frame: i32,
    pub background: Option<Identifier>,
    pub show_toast: bool,
    pub hidden: bool,
}

impl DisplayInfo {
    pub const FRAME_TASK: i32 = 0;
    pub const FRAME_CHALLENGE: i32 = 1;
    pub const FRAME_GOAL: i32 = 2;
}

impl Encode for DisplayInfo {
    fn encode(&self, out: &mut Vec<u8>) {
        self.title.encode(out);
        self.description.encode(out);
        self.icon.encode(out);
        write_enum(out, self.frame);
        let mut flags = 0i32;
        if self.background.is_some() {
            flags |= 1;
        }
        if self.show_toast {
            flags |= 2;
        }
        if self.hidden {
            flags |= 4;
        }
        flags.encode(out);
        if let Some(b) = &self.background {
            b.encode(out);
        }
        // 26.3 `DisplayInfo.serializeToNetwork` ends here
        // (`.vanilla-26.3/src/DisplayInfo`):
        // the two tree coordinates moved OUT of the display into
        // `ClientboundUpdateAdvancementsPacket.PositionedAdvancement`
        // (`ClientboundUpdateAdvancementsPacket`, `FLOAT x` +
        // `FLOAT y` after the holder). 26.2 wrote them here too
        // (`DisplayInfo`), which is why keeping them made the
        // entry 8 bytes long per advancement and desynced `removed`.
    }
}

/// `Advancement` (`Advancement.write`): optional parent Identifier,
/// optional [`DisplayInfo`], `AdvancementRequirements` (list of lists of
/// utf8 criterion names), `bool sendsTelemetryEvent`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdvancementData {
    pub parent: Option<Identifier>,
    pub display: Option<DisplayInfo>,
    /// `AdvancementRequirements` — list of OR-sets of criterion names.
    pub requirements: Vec<Vec<String>>,
    pub sends_telemetry_event: bool,
}

impl Encode for AdvancementData {
    fn encode(&self, out: &mut Vec<u8>) {
        write_opt_ident(out, &self.parent);
        match &self.display {
            Some(d) => {
                true.encode(out);
                d.encode(out);
            }
            None => false.encode(out),
        }
        VarInt(self.requirements.len() as i32).encode(out);
        for set in &self.requirements {
            VarInt(set.len() as i32).encode(out);
            for c in set {
                c.encode(out);
            }
        }
        self.sends_telemetry_event.encode(out);
    }
}

/// `ClientboundUpdateAdvancementsPacket.PositionedAdvancement`: an
/// [`AdvancementHolderEntry`] plus the display coordinates the client sorts
/// the advancement tree by.
///
/// `PositionedAdvancement.STREAM_CODEC` (`ClientboundUpdateAdvancementsPacket`,
/// `PositionedAdvancement`) = `AdvancementHolder.STREAM_CODEC` + `FLOAT x` +
/// `FLOAT y`; the server fills them from `DisplayInfo.x()`/`y()`, or 0/0 for an
/// advancement without a display. 26.3 added the two floats, so a bare
/// `AdvancementHolder` no longer round-trips.
#[derive(Debug, Clone, PartialEq)]
pub struct PositionedAdvancement {
    pub holder: AdvancementHolderEntry,
    pub x: f32,
    pub y: f32,
}

/// `AdvancementHolder`: `Identifier id` + [`AdvancementData`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdvancementHolderEntry {
    pub id: Identifier,
    pub value: AdvancementData,
}

/// `CriterionProgress` (`serializeToNetwork`): optional `Instant` obtained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CriterionProgress {
    pub obtained: Option<Instant>,
}

/// `AdvancementProgress` (`serializeToNetwork`): map of criterion name →
/// [`CriterionProgress`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AdvancementProgressData {
    /// `(criterion name, progress)` pairs — insertion order preserved.
    pub criteria: Vec<(String, CriterionProgress)>,
}

/// `ClientboundUpdateAdvancementsPacket`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UpdateAdvancements {
    pub reset: bool,
    pub added: Vec<PositionedAdvancement>,
    pub removed: Vec<Identifier>,
    /// `(advancement id, progress)` pairs.
    pub progress: Vec<(Identifier, AdvancementProgressData)>,
    pub show_advancements: bool,
}

impl UpdateAdvancements {
    /// The "no advancements" reset packet (`reset=true`, everything else
    /// empty, `showAdvancements=false`).
    pub fn empty_reset() -> Self {
        Self { reset: true, added: Vec::new(), removed: Vec::new(), progress: Vec::new(), show_advancements: false }
    }
}

impl Encode for UpdateAdvancements {
    fn encode(&self, out: &mut Vec<u8>) {
        self.reset.encode(out);
        VarInt(self.added.len() as i32).encode(out);
        for a in &self.added {
            a.holder.id.encode(out);
            a.holder.value.encode(out);
            a.x.encode(out);
            a.y.encode(out);
        }
        VarInt(self.removed.len() as i32).encode(out);
        for r in &self.removed {
            r.encode(out);
        }
        VarInt(self.progress.len() as i32).encode(out);
        for (id, p) in &self.progress {
            id.encode(out);
            VarInt(p.criteria.len() as i32).encode(out);
            for (name, c) in &p.criteria {
                name.encode(out);
                match c.obtained {
                    Some(t) => {
                        true.encode(out);
                        t.encode(out);
                    }
                    None => false.encode(out),
                }
            }
        }
        self.show_advancements.encode(out);
    }
}

impl UpdateAdvancements {
    pub const ID: PacketId = mc_data::packets::play::clientbound::UPDATE_ADVANCEMENTS;
}

/// `ClientboundSelectAdvancementsTabPacket`: nullable `Identifier`.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectAdvancementsTab {
    pub tab: Option<Identifier>,
}

impl Encode for SelectAdvancementsTab {
    fn encode(&self, out: &mut Vec<u8>) {
        write_opt_ident(out, &self.tab);
    }
}

impl SelectAdvancementsTab {
    pub const ID: PacketId = mc_data::packets::play::clientbound::SELECT_ADVANCEMENTS_TAB;
}

// Decoders mirror the encoders above (the client side of the advancement packets; the
// testkit's fake client reads them back to check what the server sent).

fn read_opt_ident(r: &mut &[u8]) -> Result<Option<Identifier>, DecodeError> {
    Ok(if bool::decode(r)? { Some(Identifier::decode(r)?) } else { None })
}

impl<'a> Decode<'a> for DisplayInfo {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let title = Text::decode(r)?;
        let description = Text::decode(r)?;
        let icon = ItemStackTemplate::decode(r)?;
        let frame = read_enum(r, "AdvancementType", 2)?;
        let flags = i32::decode(r)?;
        // `DisplayInfo.fromNetwork` ends here: the coordinates ride the
        // enclosing `PositionedAdvancement`
        // (`.vanilla-26.3/src/DisplayInfo`).
        let background = if flags & 1 != 0 { Some(Identifier::decode(r)?) } else { None };
        Ok(DisplayInfo {
            title,
            description,
            icon,
            frame,
            background,
            show_toast: flags & 2 != 0,
            hidden: flags & 4 != 0,
        })
    }
}

impl<'a> Decode<'a> for AdvancementData {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let parent = read_opt_ident(r)?;
        let display = if bool::decode(r)? { Some(DisplayInfo::decode(r)?) } else { None };
        let n = VarInt::decode(r)?.0;
        let mut requirements = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            let m = VarInt::decode(r)?.0;
            let mut set = Vec::with_capacity((m.max(0) as usize).min(r.len()));
            for _ in 0..m {
                set.push(String::decode(r)?);
            }
            requirements.push(set);
        }
        let sends_telemetry_event = bool::decode(r)?;
        Ok(AdvancementData { parent, display, requirements, sends_telemetry_event })
    }
}

impl<'a> Decode<'a> for PositionedAdvancement {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PositionedAdvancement {
            holder: AdvancementHolderEntry::decode(r)?,
            x: f32::decode(r)?,
            y: f32::decode(r)?,
        })
    }
}

impl<'a> Decode<'a> for AdvancementHolderEntry {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(AdvancementHolderEntry { id: Identifier::decode(r)?, value: AdvancementData::decode(r)? })
    }
}

impl<'a> Decode<'a> for CriterionProgress {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(CriterionProgress { obtained: if bool::decode(r)? { Some(Instant::decode(r)?) } else { None } })
    }
}

impl<'a> Decode<'a> for AdvancementProgressData {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let n = VarInt::decode(r)?.0;
        let mut criteria = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            let name = String::decode(r)?;
            criteria.push((name, CriterionProgress::decode(r)?));
        }
        Ok(AdvancementProgressData { criteria })
    }
}

impl<'a> Decode<'a> for UpdateAdvancements {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let reset = bool::decode(r)?;
        let n = VarInt::decode(r)?.0;
        let mut added = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            added.push(PositionedAdvancement::decode(r)?);
        }
        let n = VarInt::decode(r)?.0;
        let mut removed = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            removed.push(Identifier::decode(r)?);
        }
        let n = VarInt::decode(r)?.0;
        let mut progress = Vec::with_capacity((n.max(0) as usize).min(r.len()));
        for _ in 0..n {
            let id = Identifier::decode(r)?;
            progress.push((id, AdvancementProgressData::decode(r)?));
        }
        let show_advancements = bool::decode(r)?;
        Ok(UpdateAdvancements { reset, added, removed, progress, show_advancements })
    }
}

impl<'a> Decode<'a> for SelectAdvancementsTab {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(SelectAdvancementsTab { tab: read_opt_ident(r)? })
    }
}

/// One `Stat<?>` entry (`Stat.STREAM_CODEC` =
/// `ByteBufCodecs.registry(STAT_TYPE).dispatch` → `VarInt stat_type id` +
/// `stat_type`'s `registry(...)` codec = `VarInt entry id` into the stat's
/// backing registry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatEntry {
    /// `minecraft:stat_type` registry id (e.g. 0 mined, 1 crafted,
    /// 2 used, 3 broken, 4 picked_up, 5 dropped, 6 killed, 7 killed_by,
    /// 8 custom).
    pub stat_type: i32,
    /// Entry id inside the stat type's registry (`minecraft:block` for
    /// `mined`, `minecraft:custom_stat` for `custom`, …).
    pub value: i32,
}

impl StatEntry {
    /// `Stats.CUSTOM` stat (`stat_type` id 8) for a `minecraft:custom_stat`
    /// entry id.
    pub fn custom(custom_stat_id: i32) -> Self {
        Self { stat_type: 8, value: custom_stat_id }
    }
}

/// `ClientboundTickingStatePacket` (`ClientboundTickingStatePacket`): float
/// `tickRate` + `isFrozen` bool — the client's game-time speed follows the server's
/// `/tick rate|freeze` state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TickingState {
    pub tick_rate: f32,
    pub frozen: bool,
}

impl Encode for TickingState {
    fn encode(&self, out: &mut Vec<u8>) {
        self.tick_rate.encode(out);
        self.frozen.encode(out);
    }
}

impl Decode<'_> for TickingState {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(TickingState { tick_rate: f32::decode(r)?, frozen: bool::decode(r)? })
    }
}

impl TickingState {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TICKING_STATE;
}

/// `ClientboundTickingStepPacket` (`ClientboundTickingStepPacket`): VarInt
/// `tickSteps` — the frozen-ticks-left counter `/tick step` sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TickingStep {
    pub tick_steps: i32,
}

impl Encode for TickingStep {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.tick_steps).encode(out);
    }
}

impl Decode<'_> for TickingStep {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(TickingStep { tick_steps: VarInt::decode(r)?.0 })
    }
}

impl TickingStep {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TICKING_STEP;
}

/// `ClientboundAwardStatsPacket`: map `Stat → VarInt value`
/// (insertion order preserved; vanilla uses `Object2IntMap`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AwardStats {
    /// `(stat, value)` pairs.
    pub stats: Vec<(StatEntry, i32)>,
}

impl Encode for AwardStats {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.stats.len() as i32).encode(out);
        for (stat, value) in &self.stats {
            VarInt(stat.stat_type).encode(out);
            VarInt(stat.value).encode(out);
            VarInt(*value).encode(out);
        }
    }
}

impl AwardStats {
    pub const ID: PacketId = mc_data::packets::play::clientbound::AWARD_STATS;
}

impl Decode<'_> for AwardStats {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0.max(0);
        let mut stats = Vec::with_capacity((count as usize).min(1024));
        for _ in 0..count {
            let stat_type = VarInt::decode(r)?.0;
            let value = VarInt::decode(r)?.0;
            let amount = VarInt::decode(r)?.0;
            stats.push((StatEntry { stat_type, value }, amount));
        }
        Ok(AwardStats { stats })
    }
}

/// `ClientboundGameRuleValuesPacket` (`ClientboundGameRuleValuesPacket`):
/// `ByteBufCodecs.map(HashMap::new, ResourceKey.streamCodec(Registries.GAME_RULE),
/// STRING_UTF8)` — a VarInt entry count, then per entry the rule identifier
/// (`minecraft:<rule>`) and its `GameRule.serialize` string. Vanilla's `HashMap`
/// is keyed by `ResourceKey`, which has no `hashCode` override, so the wire order
/// is not fixed; the caller's order is kept.
#[derive(Debug, Clone, PartialEq)]
pub struct GameRuleValues {
    /// `(rule, serialized value)` pairs.
    pub values: Vec<(Identifier, String)>,
}

impl Encode for GameRuleValues {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.values.len() as i32).encode(out);
        for (rule, value) in &self.values {
            rule.encode(out);
            value.encode(out);
        }
    }
}

impl GameRuleValues {
    pub const ID: PacketId = mc_data::packets::play::clientbound::GAME_RULE_VALUES;
}

impl Decode<'_> for GameRuleValues {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let count = VarInt::decode(r)?.0.max(0);
        let mut values = Vec::with_capacity((count as usize).min(1024));
        for _ in 0..count {
            let rule = Identifier::decode(r)?;
            let value = String::decode(r)?;
            values.push((rule, value));
        }
        Ok(GameRuleValues { values })
    }
}


// ---------------------------------------------------------------------------
// Client-side decoders (fake clients / test harnesses)
// ---------------------------------------------------------------------------

impl Decode<'_> for SystemChat {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SystemChat { content: Text::decode(r)?, overlay: bool::decode(r)? })
    }
}

impl Decode<'_> for DisguisedChat {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(DisguisedChat { message: Text::decode(r)?, chat_type: ChatBoundField::decode(r)? })
    }
}

impl Decode<'_> for PlayerChat {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        let global_index = VarInt::decode(r)?.0;
        let sender = Uuid::decode(r)?;
        let index = VarInt::decode(r)?.0;
        let signature = if bool::decode(r)? {
            let bytes = crate::take(r, MessageSignature::BYTES)?;
            let mut arr = [0u8; MessageSignature::BYTES];
            arr.copy_from_slice(bytes);
            Some(MessageSignature(arr))
        } else {
            None
        };
        Ok(PlayerChat {
            global_index,
            sender,
            index,
            signature,
            body: SignedMessageBodyPacked::decode(r)?,
            unsigned_content: read_opt_text(r)?,
            filter_mask: FilterMask::decode(r)?,
            chat_type: ChatBoundField::decode(r)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode_to_vec;

    fn round_trip<T: Encode + for<'a> Decode<'a> + PartialEq + std::fmt::Debug>(v: &T) {
        let mut bytes = encode_to_vec(v);
        let mut slice = &bytes[..];
        let back = T::decode(&mut slice).unwrap();
        assert_eq!(*v, back);
        assert!(slice.is_empty(), "trailing bytes");
        bytes.clear();
    }

    #[test]
    fn commands_tree_encodes() {
        // root → literal "meetup" (executable) → argument "mode" integer
        let p = Commands {
            entries: vec![
                CommandNode::root(vec![1]),
                CommandNode::literal("meetup", vec![2], true),
                CommandNode::argument("mode", CommandArgument::Integer { min: Some(0), max: Some(4) }, vec![], true),
            ],
            root_index: 0,
        };
        let bytes = encode_to_vec(&p);
        let mut slice = &bytes[..];
        let back = Commands::decode(&mut slice).unwrap();
        assert_eq!(p, back);
        assert!(slice.is_empty());
    }

    /// Regression: parsers modelled as `CommandArgument::Raw` (`item_slot`
    /// id 26, `gamemode` id 19, `resource` id 43, `score_holder` id 48 …)
    /// sit between ordinary nodes in a real `ClientboundCommandsPacket`
    /// (e.g. the op-level `/item` + `/gamemode` trees). Their property
    /// bodies must be consumed exactly — the old catch-all took the rest of
    /// the buffer and every later node failed to decode, so the test
    /// client's `last::<Commands>()` came back `None`.
    #[test]
    fn commands_tree_with_raw_parsers_round_trips() {
        let mut resource_bytes = Vec::new();
        Identifier::new("minecraft", "entity_type").encode(&mut resource_bytes);
        let p = Commands {
            entries: vec![
                CommandNode::root(vec![1, 3, 5]),
                CommandNode::literal("item", vec![2], true),
                CommandNode::argument(
                    "slot",
                    CommandArgument::Raw { id: 26, bytes: Vec::new() },
                    vec![],
                    true,
                ),
                CommandNode::literal("gamemode", vec![4], true),
                CommandNode::argument(
                    "gamemode",
                    CommandArgument::Raw { id: 19, bytes: Vec::new() },
                    vec![],
                    true,
                ),
                CommandNode::literal("summon", vec![6], true),
                CommandNode::argument(
                    "entity",
                    CommandArgument::Raw { id: 43, bytes: resource_bytes },
                    vec![7],
                    true,
                ),
                CommandNode::argument(
                    "holders",
                    CommandArgument::Raw { id: 48, bytes: vec![1] },
                    vec![],
                    true,
                ),
            ],
            root_index: 0,
        };
        round_trip(&p);
    }

    /// Hand-built wire graph with argument nodes back to back and a custom
    /// suggestion at the very end of the frame. The body of each argument must
    /// end exactly before the next node's flags byte, `vec3` must use its
    /// boolean flag (centered typed, uncentered raw), `vec2` and the
    /// context-key-set parsers must consume their one-byte/VarInt payloads,
    /// and the non-canonical context VarInt bytes must survive a decode/encode
    /// round-trip. A missed or extra property byte desyncs the next node (or
    /// the trailing suggestion) and fails the decode/assertions.
    #[test]
    fn commands_adjacent_nodes_and_trailing_suggestion_wire() {
        let wire: Vec<u8> = vec![
            6, // entry count
            // 0: root -> [1]
            0x00, 1, 1,
            // 1: argument "pos" (vec3, centered) -> [2]
            0x02, 1, 2, 3, b'p', b'o', b's', 61, 1,
            // 2: argument "from" (vec2, centered) -> [3]
            0x02, 1, 3, 4, b'f', b'r', b'o', b'm', 60, 1,
            // 3: argument "ctx" (context_float_provider, context 6 encoded as
            // a non-canonical two-byte VarInt) -> [4]
            0x02, 1, 4, 3, b'c', b't', b'x', 7, 0x86, 0x00,
            // 4: argument "delta" (uncentered vec3) -> [5]
            0x02, 1, 5, 5, b'd', b'e', b'l', b't', b'a', 61, 0,
            // 5: argument "target" (loot_table context 11) + trailing suggestion
            0x12, 0, 6, b't', b'a', b'r', b'g', b'e', b't', 32, 11, 0,
            // root index
            0,
        ];
        let mut slice = &wire[..];
        let decoded = Commands::decode(&mut slice).unwrap();
        assert!(slice.is_empty(), "trailing bytes after commands graph");

        let expected = Commands {
            entries: vec![
                CommandNode::root(vec![1]),
                CommandNode::argument("pos", CommandArgument::Vec3, vec![2], false),
                CommandNode::argument(
                    "from",
                    CommandArgument::Raw { id: 60, bytes: vec![1] },
                    vec![3],
                    false,
                ),
                CommandNode::argument(
                    "ctx",
                    CommandArgument::Raw { id: 7, bytes: vec![0x86, 0x00] },
                    vec![4],
                    false,
                ),
                CommandNode::argument(
                    "delta",
                    CommandArgument::Raw { id: 61, bytes: vec![0] },
                    vec![5],
                    false,
                ),
                CommandNode {
                    redirect: None,
                    executable: false,
                    restricted: false,
                    children: vec![],
                    stub: CommandNodeStub::Argument {
                        name: "target".into(),
                        properties: CommandArgument::Raw { id: 32, bytes: vec![11] },
                        suggestion: Some(Identifier::vanilla("ask_server")),
                    },
                },
            ],
            root_index: 0,
        };
        assert_eq!(decoded, expected);
        assert_eq!(encode_to_vec(&decoded), wire);
    }

    #[test]
    fn boss_event_encodes() {
        let p = BossEvent::add(
            Uuid::nil(),
            Text::literal("hi"),
            0.5,
            BossBarColor::Blue,
            BossBarOverlay::Notched6,
            BossBarProperties { darken_screen: true, play_music: false, create_world_fog: true },
        );
        round_trip(&p);
        let bytes = encode_to_vec(&p);
        // uuid(16) + VarInt 0 + Text("hi") + f32 + VarInt 1 + VarInt 1 + byte
        assert!(bytes.len() > 16 + 1 + 2);
    }

    #[test]
    fn scoreboard_packets_encode() {
        let so = SetObjective::add("kills", Text::literal("Kills"));
        let b = encode_to_vec(&so);
        let mut s = &b[..];
        let back = SetObjective::decode(&mut s).unwrap();
        assert_eq!(back.objective_name, "kills");
        let ss = SetScore { owner: "p".into(), objective_name: "kills".into(), score: 3, display: None, number_format: Some(NumberFormat::Blank) };
        let _ = encode_to_vec(&ss);
        let team = SetPlayerTeam::Add {
            name: "red".into(),
            parameters: TeamParameters {
                display_name: Text::literal("Red"),
                options: TeamOptions { friendly_fire: true, see_friendly_invisibles: false },
                nametag_visibility: TeamVisibility::Always,
                collision_rule: TeamCollisionRule::PushOwnTeam,
                color: Some(TeamColor::RED),
                player_prefix: Text::default(),
                player_suffix: Text::default(),
            },
            players: vec!["a".into(), "b".into()],
        };
        let _ = encode_to_vec(&team);
    }

    #[test]
    fn chat_packets_encode() {
        let sys = SystemChat { content: Text::literal("hello"), overlay: false };
        let _ = encode_to_vec(&sys);
        let chat = PlayerChat {
            global_index: 0,
            sender: Uuid::nil(),
            index: 0,
            signature: None,
            body: SignedMessageBodyPacked { content: "hi".into(), timestamp: Instant(0), salt: 0, last_seen: PackedLastSeen::default() },
            unsigned_content: Some(Text::literal("hi")),
            filter_mask: FilterMask::PassThrough,
            chat_type: ChatBoundField::reference(0, Text::literal("player")),
        };
        let _ = encode_to_vec(&chat);
    }

    /// 26.3 `SlotDisplay.TagSlotDisplay` carries a `HolderSet<Item>`
    /// (`SlotDisplay`, `ByteBufCodecs.holderSet(Registries.ITEM)`),
    /// so a tag display is `VarInt 0 + tag location` and a direct one is
    /// `VarInt n+1 + n item ids`. 26.2 sent a bare `TagKey` location
    /// (`TagKey.streamCodec`), which a 26.3 client cannot read.
    ///
    /// Expected bytes are the `minecraft:tag` ingredient of the
    /// `minecraft:crafting_table` entry in the vanilla 26.3 oracle's own
    /// `recipe_book_add` (dedicated oracle 25570, captured through the tap
    /// proxy on 2026-10-30): each of the four shaped ingredients decodes as
    /// `06 00 10 "minecraft:planks"` — type 6 (`minecraft:tag`),
    /// `VarInt 0` (NAMED_SET) and the 16-byte location.
    #[test]
    fn tag_slot_display_is_a_holder_set() {
        let named = SlotDisplay::Tag(HolderSet::NamedTag(Identifier::new("minecraft", "planks")));
        let enc = |d: &SlotDisplay| {
            let mut v = Vec::new();
            encode_slot_display(d, &mut v);
            v
        };
        let bytes = enc(&named);
        assert_eq!(
            bytes,
            vec![
                6, 0, 0x10, b'm', b'i', b'n', b'e', b'c', b'r', b'a', b'f', b't', b':', b'p', b'l', b'a', b'n', b'k',
                b's'
            ],
            "a named tag display is VarInt 0 + the location"
        );
        let direct = SlotDisplay::Tag(HolderSet::Direct(vec![34, 35]));
        assert_eq!(enc(&direct), vec![6, 3, 34, 35], "a direct set is VarInt n+1 + ids");
        // Round trip both shapes through our decoder.
        for v in [named, direct] {
            let bytes = enc(&v);
            let mut r: &[u8] = &bytes;
            let back = SlotDisplay::decode(&mut r).expect("decode");
            assert_eq!(back, v);
            assert!(r.is_empty(), "{} bytes left", r.len());
        }
    }

    /// The whole first `recipe_book_add` body the vanilla 26.3 oracle sends on
    /// join (captured 2026-10-30 from the dedicated oracle on 25570 through the
    /// tap proxy; body only, packet id stripped): the `crafting_table` shaped
    /// display, id 339, 2x2 `#minecraft:planks`, a planks result, group 4,
    /// category 405, no crafting requirements, `replace = true`. It must decode
    /// to exactly one entry and consume every byte.
    #[test]
    fn oracle_recipe_book_add_body_decodes() {
        const ORACLE_BODY: [u8; 170] = [
            0x01, 0xd3, 0x02, 0x01, 0x02, 0x02, 0x04, 0x06, 0x00, 0x10, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72,
            0x61, 0x66, 0x74, 0x3a, 0x70, 0x6c, 0x61, 0x6e, 0x6b, 0x73, 0x06, 0x00, 0x10, 0x6d, 0x69, 0x6e,
            0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a, 0x70, 0x6c, 0x61, 0x6e, 0x6b, 0x73, 0x06, 0x00, 0x10,
            0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a, 0x70, 0x6c, 0x61, 0x6e, 0x6b, 0x73,
            0x06, 0x00, 0x10, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a, 0x70, 0x6c, 0x61,
            0x6e, 0x6b, 0x73, 0x05, 0x95, 0x03, 0x01, 0x00, 0x00, 0x04, 0x95, 0x03, 0x00, 0x03, 0x01, 0x04,
            0x00, 0x10, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a, 0x70, 0x6c, 0x61, 0x6e,
            0x6b, 0x73, 0x00, 0x10, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a, 0x70, 0x6c,
            0x61, 0x6e, 0x6b, 0x73, 0x00, 0x10, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66, 0x74, 0x3a,
            0x70, 0x6c, 0x61, 0x6e, 0x6b, 0x73, 0x00, 0x10, 0x6d, 0x69, 0x6e, 0x65, 0x63, 0x72, 0x61, 0x66,
            0x74, 0x3a, 0x70, 0x6c, 0x61, 0x6e, 0x6b, 0x73, 0x02, 0x01,
        ];
        let mut r: &[u8] = &ORACLE_BODY;
        let add = RecipeBookAdd::decode(&mut r).expect("the oracle's recipe_book_add decodes");
        assert!(r.is_empty(), "{} bytes left over", r.len());
        assert!(add.replace, "the join packet replaces the book");
        assert_eq!(add.entries.len(), 1);
        let e = &add.entries[0];
        assert_eq!(e.flags, 2, "FLAG_HIGHLIGHT only: the oracle highlights the just-unlocked page");
        assert_eq!(e.contents.id, 339);
        // category 3 = crafting_misc; group absent; the requirements list is
        // present and holds the four `#minecraft:planks` holder sets.
        assert_eq!(e.contents.category, 3);
        assert_eq!(e.contents.group, None);
        let reqs = e.contents.crafting_requirements.as_ref().expect("requirements present");
        assert_eq!(reqs.len(), 4);
        for r in reqs {
            assert_eq!(*r, HolderSet::NamedTag(Identifier::new("minecraft", "planks")));
        }
        match &e.contents.display {
            RecipeDisplay::ShapedCrafting { width, height, ingredients, .. } => {
                assert_eq!((*width, *height), (2, 2));
                assert_eq!(ingredients.len(), 4);
                for ing in ingredients {
                    assert_eq!(*ing, SlotDisplay::Tag(HolderSet::NamedTag(Identifier::new("minecraft", "planks"))));
                }
            }
            other => panic!("crafting_table is a shaped display, got {other:?}"),
        }
    }

    /// 26.3 moved the advancement tree coordinates out of `DisplayInfo` and
    /// into `PositionedAdvancement`
    /// (`.vanilla-26.3/src/DisplayInfo`
    /// ends at the optional background; `ClientboundUpdateAdvancementsPacket`
    /// appends `FLOAT x` + `FLOAT y` after the holder). A display must
    /// therefore end right after its background — writing the floats twice
    /// made `added` entries 8 bytes too long, which is what the 26.3 client
    /// reported as a short read on `advancements`.
    ///
    /// The expected tail is derived from the codec, not captured: after
    /// `icon` the wire is `VarInt frame`, `i32 flags`, [`Identifier`
    /// background], and nothing else.
    #[test]
    fn display_info_does_not_write_tree_coordinates() {
        let d = DisplayInfo {
            title: Text::literal("t"),
            description: Text::literal("d"),
            icon: ItemStackTemplate { item: 1, count: 1, patch: Default::default() },
            frame: 0,
            background: None,
            show_toast: true,
            hidden: false,
        };
        let bytes = encode_to_vec(&d);
        // `Text::literal` = NBT string tag: `08` + u16 len + chars.
        // icon = `VarInt item 1`, `VarInt count 1`, then the empty patch's
        // two VarInts (`positiveCount 0`, `negativeCount 0`).
        let prefix = [0x08, 0x00, 0x01, b't', 0x08, 0x00, 0x01, b'd', 1, 1, 0, 0];
        assert_eq!(&bytes[..prefix.len()], &prefix, "title, description, icon(item 1, count 1, empty patch)");
        // frame 0 (TASK), flags 2 (show_toast), and then the display is over.
        assert_eq!(&bytes[prefix.len()..], &[0, 0, 0, 0, 2], "frame, then i32 flags = 2, no floats");
        // The coordinates ride the holder instead, in PositionedAdvancement.
        let packet = UpdateAdvancements {
            reset: false,
            added: vec![PositionedAdvancement {
                holder: AdvancementHolderEntry {
                    id: Identifier::new("minecraft", "story/root"),
                    value: AdvancementData { parent: None, display: Some(d), requirements: Vec::new(), sends_telemetry_event: true },
                },
                x: 12.5,
                y: -3.25,
            }],
            removed: Vec::new(),
            progress: Vec::new(),
            show_advancements: true,
        };
        let bytes = encode_to_vec(&packet);
        // ...then the holder tail (`requirements` 0, `sends_telemetry_event` 1),
        // `PositionedAdvancement`'s `x` and `y` as f32 BE (12.5 = 41 48 00 00,
        // -3.25 = c0 50 00 00), the empty `removed` and `progress` lists, and
        // `show_advancements`.
        assert_eq!(
            &bytes[bytes.len() - 12..],
            &[0, 1, 0x41, 0x48, 0x00, 0x00, 0xc0, 0x50, 0x00, 0x00, 0, 0, 1][1..],
            "requirements, telemetry, x, y, removed, progress, show"
        );
    }

    #[test]
    fn misc_packets_encode() {
        let r = UpdateRecipes::empty();
        let bytes = encode_to_vec(&r);
        assert_eq!(bytes, vec![0, 0]); // two empty VarInt lists
        let adv = UpdateAdvancements::empty_reset();
        let bytes = encode_to_vec(&adv);
        // reset=1, empty added list, empty removed, empty progress, show=false
        assert_eq!(bytes, vec![1, 0, 0, 0, 0]);
        let st = AwardStats { stats: vec![(StatEntry::custom(35), 7)] };
        let _ = encode_to_vec(&st);
        let c = CustomPayload::brand("beichenmc");
        let bytes = encode_to_vec(&c);
        assert!(bytes.len() > 10);
    }
}
