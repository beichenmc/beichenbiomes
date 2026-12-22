//! Status state (protocol 776) — server list ping.
//!
//! Ports `net.minecraft.network.protocol.status` and `net.minecraft.network.
//! protocol.ping` (vanilla 26.1.2,
//! `vanilla-reference,ping}/`).

use crate::text::write_lenient_json;
use crate::{Decode, DecodeError, Encode, PacketId};

/// `ClientboundStatusResponsePacket` — `lenientJson(32767) status` as one
/// UTF-8 string of JSON (`ServerStatus.CODEC`).
/// (ClientboundStatusResponsePacket)
#[derive(Debug, Clone, PartialEq)]
pub struct StatusResponse {
    /// `ServerStatus` serialized as a JSON string by the caller.
    pub status_json: String,
}

impl StatusResponse {
    pub const ID: PacketId = mc_data::packets::status::clientbound::STATUS_RESPONSE;
}

impl Encode for StatusResponse {
    fn encode(&self, out: &mut Vec<u8>) {
        write_lenient_json(out, &self.status_json, 32767);
    }
}

/// `ClientboundPongResponsePacket` — one `i64` timestamp echo.
/// (ClientboundPongResponsePacket)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PongResponse {
    pub time: i64,
}

impl PongResponse {
    pub const ID: PacketId = mc_data::packets::status::clientbound::PONG_RESPONSE;
}

impl Encode for PongResponse {
    fn encode(&self, out: &mut Vec<u8>) {
        self.time.encode(out);
    }
}

/// `ServerboundStatusRequestPacket` — empty body unit packet
/// (`StatusProtocols`: `StreamCodec.unit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusRequest;

impl StatusRequest {
    pub const ID: PacketId = mc_data::packets::status::serverbound::STATUS_REQUEST;
}

impl Encode for StatusRequest {
    fn encode(&self, _out: &mut Vec<u8>) {}
}
impl<'a> Decode<'a> for StatusRequest {
    fn decode(_r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(StatusRequest)
    }
}

/// `ServerboundPingRequestPacket` — one `i64` timestamp.
/// (ServerboundPingRequestPacket)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PingRequest {
    pub time: i64,
}

impl PingRequest {
    pub const ID: PacketId = mc_data::packets::status::serverbound::PING_REQUEST;
}

impl Encode for PingRequest {
    fn encode(&self, out: &mut Vec<u8>) {
        self.time.encode(out);
    }
}
impl<'a> Decode<'a> for PingRequest {
    fn decode(r: &mut &'a [u8]) -> Result<Self, DecodeError> {
        Ok(PingRequest { time: i64::decode(r)? })
    }
}

/// Serverbound status packets: `status_request` then `ping_request` (terminal).
#[derive(Debug)]
pub enum ServerboundStatus {
    StatusRequest(StatusRequest),
    PingRequest(PingRequest),
}

impl ServerboundStatus {
    /// `StatusProtocols.decode` — read packet id + body.
    pub fn decode(id: i32, body: &[u8]) -> Result<Self, DecodeError> {
        let mut r = body;
        Ok(match id {
            i if i == StatusRequest::ID => ServerboundStatus::StatusRequest(StatusRequest::decode(&mut r)?),
            i if i == PingRequest::ID => ServerboundStatus::PingRequest(PingRequest::decode(&mut r)?),
            // `IdDispatchCodec.decode` throws for an unregistered id
            // (`IdDispatchCodec`).
            _ => return Err(DecodeError::UnknownPacket(id, "status")),
        })
    }
}
