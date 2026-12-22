//! Packet structs for the handshake, status, login, configuration and play
//! states (protocol 776). Ports `net.minecraft.network.protocol.*` packet
//! records from `vanilla-reference` — cited per
//! packet.
//!
//! Conventions:
//! - `Encode` writes the packet body only (no VarInt id head); use
//!   [`encode_packet`] to prefix it.
//! - Each packet exposes `const ID: PacketId` matching
//!   `mc_data::packets::<state>::<dir>::<NAME>` (protocol 776).
//! - Serverbound decode: pre-play states return `DecodeError::UnknownPacket`
//!   for unregistered ids; play retains its `Unknown`/`Other` fallback.

pub mod configuration;
pub mod extra;
pub mod handshake;
pub mod login;
pub mod map_item;
pub mod play_clientbound_ui;
pub mod play_clientbound_world;
pub mod play_serverbound;
pub mod status;
pub mod tracked_waypoint;

use crate::{Encode, VarInt};

/// `VarInt id | body` head-prefix used by every direction once past the
/// handshake (`net.minecraft.network.PacketDecoder` + `PacketEncoder`).
#[inline]
pub fn encode_packet<P: Encode + ?Sized>(id: i32, packet: &P, out: &mut Vec<u8>) {
    VarInt(id).encode(out);
    packet.encode(out);
}

/// Convenience for `encode_packet(P::ID, p, out)`.
#[inline]
pub fn encode_packet_id<P: Encode>(packet: &P, out: &mut Vec<u8>, id: i32) {
    encode_packet(id, packet, out);
}
