//! Clientbound play packets that share no module grouping (one-offs needed
//! by the server crate): the play-state ping echo and the NBT query reply.
//!
//! Vanilla anchors:
//! - `ClientboundPongResponsePacket` (protocol/game/ClientboundPongResponsePacket
//!    Java) — echoes the `i64`/`i32`… the play-state pong carries an `i64`.
//! - `ClientboundTagQueryPacket` (game/ClientboundTagQueryPacket) —
//!   `VarInt transactionId | CompoundTag` (nameless network NBT).

use mc_nbt::Tag;

use crate::{Encode, PacketId, VarInt};

/// `ClientboundPongResponsePacket` (play state) — `i64 time` echo of
/// `ServerboundPingRequestPacket.time` (client uses it for tab-list ping).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PongResponse {
    pub time: i64,
}

impl PongResponse {
    pub const ID: PacketId = mc_data::packets::play::clientbound::PONG_RESPONSE;
}

impl Encode for PongResponse {
    fn encode(&self, out: &mut Vec<u8>) {
        self.time.encode(out);
    }
}

/// `ClientboundTagQueryPacket` — `VarInt transactionId | CompoundTag nbt`
/// (block-entity/entity inspector reply).
#[derive(Debug, Clone, PartialEq)]
pub struct TagQuery {
    pub transaction_id: i32,
    /// Root is serialized nameless (`writeAnySizeNbt` → NBT network codec).
    pub nbt: Tag,
}

impl TagQuery {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TAG_QUERY;
}

impl Encode for TagQuery {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.transaction_id).encode(out);
        let mark = out.len();
        if mc_nbt::write_network(&self.nbt, out).is_err() {
            out.truncate(mark);
            // Fall back to empty compound tag rather than panicking the tick thread.
            out.push(0x0a);
            out.push(0x00);
        }
    }
}
