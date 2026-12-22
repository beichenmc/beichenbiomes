//! Login state (protocol 776) — offline-mode auth handshake.
//!
//! Ports `net.minecraft.network.protocol.login` (vanilla 26.1.2,
//! `vanilla-reference`) plus the cookie
//! request/response shared types from `net.minecraft.network.protocol.cookie`.
//! Offline-mode server: `ClientboundHelloPacket` carries an empty server id
//! and no real key exchange; we keep the full shape anyway.

use uuid::Uuid;

use crate::item::GameProfile;
use crate::types::{read_byte_array, read_utf8, write_byte_array, write_utf8, Identifier, VarInt};
use crate::{Decode, DecodeError, Encode, PacketId};

// ---------------------------------------------------------------------------
// Clientbound
// ---------------------------------------------------------------------------

/// `ClientboundLoginDisconnectPacket` — `lenientJson(262144) reason`
/// (ClientboundLoginDisconnectPacket). Stored as the raw JSON
/// string; use [`crate::text::Text::from_json`] upstream if needed.
#[derive(Debug, Clone, PartialEq)]
pub struct LoginDisconnect {
    pub reason_json: String,
}

impl LoginDisconnect {
    pub const ID: PacketId = mc_data::packets::login::clientbound::LOGIN_DISCONNECT;
}

impl Encode for LoginDisconnect {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.reason_json, 262_144);
    }
}

/// `ConnectionOptionsPacket` option flag bits (26.4).
pub mod connection_options {
    /// Enable stream encryption after client acknowledges.
    pub const FLAG_ENCRYPTION: u8 = 1;
    /// Enable zlib packet compression after client acknowledges.
    pub const FLAG_COMPRESSION: u8 = 2;
}

/// `ClientboundKeyPacket` (26.4, replaces `ClientboundHelloPacket`):
/// `i64 salt | utf8(20) serverId | byte[] serverKey (X.509 X25519) | bool shouldAuthenticate`.
#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub salt: i64,
    pub server_id: String,
    pub server_key: Vec<u8>,
    pub should_authenticate: bool,
}

impl Key {
    pub const ID: PacketId = mc_data::packets::login::clientbound::KEY;
}

impl Encode for Key {
    fn encode(&self, out: &mut Vec<u8>) {
        self.salt.encode(out);
        write_utf8(out, &self.server_id, 20);
        write_byte_array(out, &self.server_key);
        self.should_authenticate.encode(out);
    }
}

impl Decode<'_> for Key {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(Key {
            salt: i64::decode(r)?,
            server_id: read_utf8(r, 20)?,
            server_key: read_byte_array(r, 512)?.to_vec(),
            should_authenticate: bool::decode(r)?,
        })
    }
}

/// `ClientboundLoginFinishedPacket` (26.4): `GameProfile` + `UUID sessionId` +
/// `u8 options` (`ConnectionOptionsPacket` bitfield: `FLAG_ENCRYPTION=1`, `FLAG_COMPRESSION=2`).
#[derive(Debug, Clone, PartialEq)]
pub struct LoginFinished {
    pub profile: GameProfile,
    pub session_id: Uuid,
    pub options: u8,
}

impl LoginFinished {
    pub const ID: PacketId = mc_data::packets::login::clientbound::LOGIN_FINISHED;
}

impl Encode for LoginFinished {
    fn encode(&self, out: &mut Vec<u8>) {
        self.profile.encode(out);
        self.session_id.encode(out);
        self.options.encode(out);
    }
}

/// `ClientboundSetupCompressionPacket` (26.4, replaces `ClientboundLoginCompressionPacket`):
/// `VarInt compressionThreshold`. Configures threshold; compression takes effect only after
/// `ApplyOptions`/`LoginFinished` with `FLAG_COMPRESSION` is acknowledged by the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupCompression {
    pub compression_threshold: i32,
}

/// Backwards-compatible alias for [`SetupCompression`].
pub type LoginCompression = SetupCompression;

impl SetupCompression {
    pub const ID: PacketId = mc_data::packets::login::clientbound::SETUP_COMPRESSION;
}

impl Encode for SetupCompression {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.compression_threshold).encode(out);
    }
}

/// `ClientboundApplyOptionsPacket` (26.4) — `u8 options` (`ConnectionOptionsPacket` bitfield).
/// Sent when connection options (encryption/compression) are applied mid-login before `LoginFinished`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApplyOptions {
    pub options: u8,
}

impl ApplyOptions {
    pub const ID: PacketId = mc_data::packets::login::clientbound::APPLY_OPTIONS;
}

impl Encode for ApplyOptions {
    fn encode(&self, out: &mut Vec<u8>) {
        self.options.encode(out);
    }
}

impl Decode<'_> for ApplyOptions {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(ApplyOptions { options: u8::decode(r)? })
    }
}

/// `ClientboundCustomQueryPacket` — `VarInt transactionId | Identifier
/// channel | payload bytes to EOF` (ClientboundCustomQueryPacket;
/// `readUnknownPayload` caps at 1_048_576 bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomQuery {
    pub transaction_id: i32,
    pub channel: Identifier,
    /// Raw payload; vanilla discards it (`DiscardedQueryPayload`) — kept here
    /// for logging/debugging.
    pub payload: Vec<u8>,
}

impl CustomQuery {
    pub const ID: PacketId = mc_data::packets::login::clientbound::CUSTOM_QUERY;
}

impl Encode for CustomQuery {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.transaction_id).encode(out);
        self.channel.encode(out);
        out.extend_from_slice(&self.payload);
    }
}

/// `ClientboundCookieRequestPacket` — `Identifier key`
/// (cookie/ClientboundCookieRequestPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieRequest {
    pub key: Identifier,
}

impl CookieRequest {
    pub const ID: PacketId = mc_data::packets::login::clientbound::COOKIE_REQUEST;
}

impl Encode for CookieRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        self.key.encode(out);
    }
}

// ---------------------------------------------------------------------------
// Serverbound
// ---------------------------------------------------------------------------

/// `ServerboundHelloPacket` — `utf8(16) name | uuid profileId`
/// (ServerboundHelloPacket).
#[derive(Debug, Clone, PartialEq)]
pub struct HelloRequest {
    pub name: String,
    pub profile_id: Uuid,
}

impl HelloRequest {
    pub const ID: PacketId = mc_data::packets::login::serverbound::HELLO;
}

impl<'a> Decode<'a> for HelloRequest {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(HelloRequest { name: read_utf8(r, 16)?, profile_id: Uuid::decode(r)? })
    }
}

/// `ServerboundKeyPacket` (26.4) — `byte[] clientKey (X.509 X25519) | byte[32] signature (fixed 32-byte HmacSHA256, no length prefix)`.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyResponse {
    pub client_key: Vec<u8>,
    pub signature: Vec<u8>,
}

impl KeyResponse {
    pub const ID: PacketId = mc_data::packets::login::serverbound::KEY;
    /// Fixed byte length of the 26.4+ HMAC-SHA256 integrity digest.
    pub const SIGNATURE_LEN: usize = 32;
}

impl<'a> Decode<'a> for KeyResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let client_key = read_byte_array(r, 512)?.to_vec();
        let signature = crate::take(r, Self::SIGNATURE_LEN)?.to_vec();
        if !r.is_empty() {
            return Err(DecodeError::Other(format!(
                "trailing {} bytes in ServerboundKeyPacket",
                r.len()
            )));
        }
        Ok(KeyResponse { client_key, signature })
    }
}

impl Encode for KeyResponse {
    fn encode(&self, out: &mut Vec<u8>) {
        write_byte_array(out, &self.client_key);
        debug_assert_eq!(self.signature.len(), Self::SIGNATURE_LEN);
        out.extend_from_slice(&self.signature);
    }
}

/// `ServerboundCustomQueryAnswerPacket` — `VarInt transactionId |
/// nullable(byte[] payload to EOF)` (ServerboundCustomQueryAnswerPacket:
/// 17-39; `writeNullable` = bool + bytes, `readUnknownPayload` skips the rest).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomQueryAnswer {
    pub transaction_id: i32,
    /// `None` = client declined / doesn't understand the query.
    pub payload: Option<Vec<u8>>,
}

impl CustomQueryAnswer {
    pub const ID: PacketId = mc_data::packets::login::serverbound::CUSTOM_QUERY_ANSWER;
}

impl<'a> Decode<'a> for CustomQueryAnswer {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let transaction_id = VarInt::decode(r)?.0;
        let payload = if bool::decode(r)? {
            let n = r.len();
            if n > 1_048_576 {
                return Err(DecodeError::Other(format!("query answer payload {n} > 1048576")));
            }
            let out = r[..n].to_vec();
            *r = &[];
            Some(out)
        } else {
            None
        };
        Ok(CustomQueryAnswer { transaction_id, payload })
    }
}

/// `ServerboundLoginAcknowledgedPacket` — unit packet; client confirms the
/// login transition to configuration state
/// (ServerboundLoginAcknowledgedPacket: `StreamCodec.unit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LoginAcknowledged;

impl LoginAcknowledged {
    pub const ID: PacketId = mc_data::packets::login::serverbound::LOGIN_ACKNOWLEDGED;
}

impl<'a> Decode<'a> for LoginAcknowledged {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(LoginAcknowledged)
    }
}

/// `ServerboundCookieResponsePacket` — `Identifier key | nullable(byte[]
/// payload<=5120)` (cookie/ServerboundCookieResponsePacket; payload
/// codec is `ClientboundStoreCookiePacket.PAYLOAD_STREAM_CODEC` =
/// `byteArray(5120)`).
#[derive(Debug, Clone, PartialEq)]
pub struct CookieResponse {
    pub key: Identifier,
    pub payload: Option<Vec<u8>>,
}

impl CookieResponse {
    pub const ID: PacketId = mc_data::packets::login::serverbound::COOKIE_RESPONSE;
    /// `ClientboundStoreCookiePacket.PAYLOAD_STREAM_CODEC` bound.
    pub const MAX_PAYLOAD: usize = 5120;
}

impl<'a> Decode<'a> for CookieResponse {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        let key = Identifier::decode(r)?;
        let payload = if bool::decode(r)? {
            let b = read_byte_array(r, Self::MAX_PAYLOAD)?;
            Some(b.to_vec())
        } else {
            None
        };
        Ok(CookieResponse { key, payload })
    }
}

/// `ServerboundOptionsAppliedPacket` (26.4) — unit packet confirming mid-login `ApplyOptions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OptionsApplied;

impl OptionsApplied {
    pub const ID: PacketId = mc_data::packets::login::serverbound::OPTIONS_APPLIED;
}

impl<'a> Decode<'a> for OptionsApplied {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(OptionsApplied)
    }
}

impl Encode for OptionsApplied {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

/// Serverbound login packets in `LoginProtocols` (serverbound side).
#[derive(Debug)]
pub enum ServerboundLogin {
    Hello(HelloRequest),
    Key(KeyResponse),
    CustomQueryAnswer(CustomQueryAnswer),
    LoginAcknowledged(LoginAcknowledged),
    CookieResponse(CookieResponse),
    OptionsApplied(OptionsApplied),
}

impl ServerboundLogin {
    /// `LoginProtocols.decode` — read packet id + body.
    pub fn decode(id: i32, body: &[u8]) -> Result<Self, DecodeError> {
        let mut r = body;
        Ok(match id {
            i if i == HelloRequest::ID => ServerboundLogin::Hello(HelloRequest::decode(&mut r)?),
            i if i == KeyResponse::ID => ServerboundLogin::Key(KeyResponse::decode(&mut r)?),
            i if i == CustomQueryAnswer::ID => {
                ServerboundLogin::CustomQueryAnswer(CustomQueryAnswer::decode(&mut r)?)
            }
            i if i == LoginAcknowledged::ID => {
                ServerboundLogin::LoginAcknowledged(LoginAcknowledged::decode(&mut r)?)
            }
            i if i == CookieResponse::ID => {
                ServerboundLogin::CookieResponse(CookieResponse::decode(&mut r)?)
            }
            i if i == OptionsApplied::ID => {
                ServerboundLogin::OptionsApplied(OptionsApplied::decode(&mut r)?)
            }
            // `IdDispatchCodec.decode` throws for an unregistered id
            // (`IdDispatchCodec`).
            _ => return Err(DecodeError::UnknownPacket(id, "login")),
        })
    }
}

// ---------------------------------------------------------------------------
// Client-side impls (fake clients / test harnesses)
// ---------------------------------------------------------------------------

impl Encode for LoginAcknowledged {
    fn encode(&self, _out: &mut Vec<u8>) {}
}

impl Decode<'_> for LoginDisconnect {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LoginDisconnect { reason_json: read_utf8(r, 262_144)? })
    }
}

impl Decode<'_> for LoginFinished {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(LoginFinished {
            profile: GameProfile::decode(r)?,
            session_id: Uuid::decode(r)?,
            options: u8::decode(r)?,
        })
    }
}

impl Decode<'_> for SetupCompression {
    fn decode(r: &mut &[u8]) -> Result<Self, DecodeError> {
        Ok(SetupCompression { compression_threshold: VarInt::decode(r)?.0 })
    }
}

impl Encode for HelloRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        write_utf8(out, &self.name, 16);
        self.profile_id.encode(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_response_uses_fixed_32_byte_signature_without_length_prefix() {
        let client_key = vec![0xABu8; 44];
        // Leading bytes decode as a large VarInt (0x80|0x40, 0x80|0x77, 0x3a) if misread as length prefix.
        let mut signature = vec![0x5Au8; KeyResponse::SIGNATURE_LEN];
        signature[..3].copy_from_slice(&[0xC0, 0xF7, 0x3A]);

        let pkt = KeyResponse {
            client_key: client_key.clone(),
            signature: signature.clone(),
        };
        let mut wire = Vec::new();
        pkt.encode(&mut wire);
        assert_eq!(wire.len(), 1 + client_key.len() + KeyResponse::SIGNATURE_LEN);

        let mut slice = wire.as_slice();
        let decoded = KeyResponse::decode(&mut slice).expect("valid 26.4 KeyResponse");
        assert_eq!(decoded, pkt);
        assert!(slice.is_empty());

        // Truncated (31-byte) signature must fail.
        let mut short = &wire[..wire.len() - 1];
        assert!(KeyResponse::decode(&mut short).is_err());

        // Trailing bytes (33-byte signature) must fail.
        let mut extra = wire.clone();
        extra.push(0x00);
        let mut extra_slice = extra.as_slice();
        assert!(KeyResponse::decode(&mut extra_slice).is_err());
    }
}
