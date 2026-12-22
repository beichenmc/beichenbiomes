//! `ClientboundTrackedWaypointPacket` (`protocol
//! game/ClientboundTrackedWaypointPacket`) and the `TrackedWaypoint`
//! wire model (`world/waypoints/TrackedWaypoint`).
//!
//! Wire order (`TrackedWaypoint.write`): the `operation` VarInt
//! then the waypoint — `Either<UUID, String>` id, the
//! `Waypoint.Icon` stream codec (`Waypoint`), the `Type` enum
//! ordinal and the type-specific contents. An `UNTRACK` packet is
//! `TrackedWaypoint.empty(id)`, so its icon/type are the defaults.

use uuid::Uuid;

use crate::types::{write_utf8, VarInt};
use crate::{Encode, PacketId};

/// `ClientboundTickingStatePacket` (`ClientboundTickingStatePacket`):
/// `float tickRate`, `boolean isFrozen`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TickingState {
    pub tick_rate: f32,
    pub is_frozen: bool,
}

impl TickingState {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TICKING_STATE;
}

impl Encode for TickingState {
    fn encode(&self, out: &mut Vec<u8>) {
        self.tick_rate.encode(out);
        self.is_frozen.encode(out);
    }
}

/// `ClientboundTickingStepPacket` (`ClientboundTickingStepPacket`):
/// one VarInt `tickSteps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickingStep {
    pub tick_steps: i32,
}

impl TickingStep {
    pub const ID: PacketId = mc_data::packets::play::clientbound::TICKING_STEP;
}

impl Encode for TickingStep {
    fn encode(&self, out: &mut Vec<u8>) {
        VarInt(self.tick_steps).encode(out);
    }
}

/// `WaypointStyleAssets.DEFAULT`/`BOWTIE` (`WaypointStyleAssets`).
pub const STYLE_DEFAULT: &str = "minecraft:default";
pub const STYLE_BOWTIE: &str = "minecraft:bowtie";

/// `ClientboundTrackedWaypointPacket.Operation` — the ordinals are
/// the wire ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Track,
    Untrack,
    Update,
}

impl Operation {
    fn id(self) -> i32 {
        match self {
            Operation::Track => 0,
            Operation::Untrack => 1,
            Operation::Update => 2,
        }
    }
}

/// `TrackedWaypoint.Type` — the enum ordinal is the wire id.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WaypointKind {
    /// `EmptyWaypoint`: no contents.
    Empty,
    /// `Vec3iWaypoint`: three VarInts.
    Position { x: i32, y: i32, z: i32 },
    /// `ChunkWaypoint`: two VarInts.
    Chunk { x: i32, z: i32 },
    /// `AzimuthWaypoint`: one float.
    Azimuth { angle: f32 },
}

impl WaypointKind {
    fn id(&self) -> i32 {
        match self {
            WaypointKind::Empty => 0,
            WaypointKind::Position { .. } => 1,
            WaypointKind::Chunk { .. } => 2,
            WaypointKind::Azimuth { .. } => 3,
        }
    }
}

/// `Waypoint.Icon` (`Waypoint`): style key plus an optional RGB
/// colour.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WaypointIcon {
    pub style: String,
    pub color: Option<i32>,
}

impl WaypointIcon {
    /// `Waypoint.Icon.NULL` — the defaults.
    pub fn null() -> Self {
        Self { style: STYLE_DEFAULT.into(), color: None }
    }
}

/// One `ClientboundTrackedWaypointPacket`.
#[derive(Clone, Debug, PartialEq)]
pub struct TrackedWaypoint {
    pub operation: Operation,
    pub uuid: Uuid,
    pub icon: WaypointIcon,
    pub kind: WaypointKind,
}

impl TrackedWaypoint {
    pub const ID: PacketId = mc_data::packets::play::clientbound::WAYPOINT;

    /// `ClientboundTrackedWaypointPacket.removeWaypoint`.
    pub fn remove(uuid: Uuid) -> Self {
        Self {
            operation: Operation::Untrack,
            uuid,
            icon: WaypointIcon::null(),
            kind: WaypointKind::Empty,
        }
    }

    /// `addWaypointPosition`/`updateWaypointPosition`.
    pub fn position(operation: Operation, uuid: Uuid, icon: WaypointIcon, pos: (i32, i32, i32)) -> Self {
        Self {
            operation,
            uuid,
            icon,
            kind: WaypointKind::Position { x: pos.0, y: pos.1, z: pos.2 },
        }
    }

    /// `addWaypointAzimuth`/`updateWaypointAzimuth`.
    pub fn azimuth(operation: Operation, uuid: Uuid, icon: WaypointIcon, angle: f32) -> Self {
        Self { operation, uuid, icon, kind: WaypointKind::Azimuth { angle } }
    }
}

#[inline]
fn encode_tracked_waypoint(
    out: &mut Vec<u8>,
    operation: Operation,
    uuid: Uuid,
    icon_style: &str,
    icon_color: Option<i32>,
    kind: &WaypointKind,
) {
    VarInt(operation.id()).encode(out);
    // `Either<UUID, String>` left variant: `writeEither` writes a **boolean**
    // (`FriendlyByteBuf`), not a VarInt.
    out.push(1);
    uuid.encode(out);
    // `Waypoint.Icon.STREAM_CODEC` (`Waypoint`): the style is
    // `ResourceKey.streamCodec` → `Identifier.STREAM_CODEC` → `STRING_UTF8`,
    // then `optional(RGB_COLOR)` where `RGB_COLOR` is three raw bytes
    // (`ByteBufCodecs`) and the optional is another **boolean**
    // (`ByteBufCodecs`).
    write_utf8(out, icon_style, crate::types::MAX_STRING_CHARS);
    match icon_color {
        Some(color) => {
            out.push(1);
            out.push((color >> 16) as u8);
            out.push((color >> 8) as u8);
            out.push(color as u8);
        }
        None => out.push(0),
    }
    VarInt(kind.id()).encode(out);
    match kind {
        WaypointKind::Empty => {}
        WaypointKind::Position { x, y, z } => {
            VarInt(*x).encode(out);
            VarInt(*y).encode(out);
            VarInt(*z).encode(out);
        }
        WaypointKind::Chunk { x, z } => {
            VarInt(*x).encode(out);
            VarInt(*z).encode(out);
        }
        WaypointKind::Azimuth { angle } => angle.encode(out),
    }
}

impl Encode for TrackedWaypoint {
    fn encode(&self, out: &mut Vec<u8>) {
        encode_tracked_waypoint(
            out,
            self.operation,
            self.uuid,
            &self.icon.style,
            self.icon.color,
            &self.kind,
        );
    }
}

/// Borrowed zero-allocation view of one `ClientboundTrackedWaypointPacket`.
///
/// Produces bit-for-bit identical wire bytes to [`TrackedWaypoint`] without
/// cloning [`WaypointIcon::style`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackedWaypointRef<'a> {
    pub operation: Operation,
    pub uuid: Uuid,
    pub icon_style: &'a str,
    pub icon_color: Option<i32>,
    pub kind: WaypointKind,
}

impl<'a> TrackedWaypointRef<'a> {
    pub const ID: PacketId = TrackedWaypoint::ID;

    #[inline]
    pub fn new(operation: Operation, uuid: Uuid, icon: &'a WaypointIcon, kind: WaypointKind) -> Self {
        Self {
            operation,
            uuid,
            icon_style: &icon.style,
            icon_color: icon.color,
            kind,
        }
    }

    /// Zero-allocation equivalent of [`TrackedWaypoint::remove`].
    #[inline]
    pub fn remove(uuid: Uuid) -> TrackedWaypointRef<'static> {
        TrackedWaypointRef {
            operation: Operation::Untrack,
            uuid,
            icon_style: STYLE_DEFAULT,
            icon_color: None,
            kind: WaypointKind::Empty,
        }
    }

    /// Zero-allocation equivalent of [`TrackedWaypoint::position`].
    #[inline]
    pub fn position(operation: Operation, uuid: Uuid, icon: &'a WaypointIcon, pos: (i32, i32, i32)) -> Self {
        Self::new(operation, uuid, icon, WaypointKind::Position { x: pos.0, y: pos.1, z: pos.2 })
    }

    /// Zero-allocation chunk waypoint packet.
    #[inline]
    pub fn chunk(operation: Operation, uuid: Uuid, icon: &'a WaypointIcon, chunk: (i32, i32)) -> Self {
        Self::new(operation, uuid, icon, WaypointKind::Chunk { x: chunk.0, z: chunk.1 })
    }

    /// Zero-allocation equivalent of [`TrackedWaypoint::azimuth`].
    #[inline]
    pub fn azimuth(operation: Operation, uuid: Uuid, icon: &'a WaypointIcon, angle: f32) -> Self {
        Self::new(operation, uuid, icon, WaypointKind::Azimuth { angle })
    }
}

impl Encode for TrackedWaypointRef<'_> {
    #[inline]
    fn encode(&self, out: &mut Vec<u8>) {
        encode_tracked_waypoint(
            out,
            self.operation,
            self.uuid,
            self.icon_style,
            self.icon_color,
            &self.kind,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes derived by hand from the vanilla codec chain, not from our encoder:
    ///
    /// - `Operation.STREAM_CODEC` = `ByteBufCodecs.idMapper` → VarInt ordinal
    ///   (`ClientboundTrackedWaypointPacket`).
    /// - `TrackedWaypoint.write` (`TrackedWaypoint`):
    ///   `writeEither(identifier, UUIDUtil.STREAM_CODEC, writeUtf)` writes a
    ///   **boolean** then the UUID (`FriendlyByteBuf`);
    ///   `Waypoint.Icon.STREAM_CODEC` = `ResourceKey.streamCodec` (STRING_UTF8 of
    ///   the id, `Waypoint`) + `optional(ByteBufCodecs.RGB_COLOR)`
    ///   where the optional is a boolean (`ByteBufCodecs`) and
    ///   RGB_COLOR is three raw bytes R,G,B (`ByteBufCodecs`);
    ///   `writeEnum` is a VarInt ordinal (`FriendlyByteBuf`);
    ///   then the type payload.
    ///
    /// The client rejected the pre-fix bytes because the Either discriminator was
    /// a VarInt instead of a boolean and the colour was a VarInt instead of RGB.
    #[test]
    fn track_waypoint_position_matches_the_vanilla_bytes() {
        let uuid = Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        let wp = TrackedWaypoint::position(
            Operation::Track,
            uuid,
            WaypointIcon { style: STYLE_DEFAULT.into(), color: None },
            (100, 64, -3),
        );
        let mut out = Vec::new();
        wp.encode(&mut out);

        let mut want: Vec<u8> = Vec::new();
        want.push(0x00); // operation TRACK, VarInt ordinal 0
        want.push(0x01); // Either left -> true (boolean, NOT a VarInt 1)
        want.extend_from_slice(uuid.as_bytes()); // UUIDUtil.STREAM_CODEC: 16 bytes
        want.push(0x11); // STRING_UTF8 "minecraft:default" -> 17 chars
        want.extend_from_slice(b"minecraft:default");
        want.push(0x00); // optional color absent -> boolean false
        want.push(0x01); // Type.VEC3I ordinal 1
        want.push(0x64); // x = 100
        want.push(0x40); // y = 64
        want.extend_from_slice(&[0xfd, 0xff, 0xff, 0xff, 0x0f]); // z = -3: VarInt of 0xFFFFFFFD
        assert_eq!(out, want, "encoder does not match ClientboundTrackedWaypointPacket.STREAM_CODEC");
    }

    /// `addWaypointAzimuth` with a colour: `RGB_COLOR` writes the three low bytes
    /// of the ARGB int (`ByteBufCodecs`), so `0xFF123456` is
    /// `12 34 56` — not a VarInt.
    #[test]
    fn azimuth_waypoint_with_color_matches_the_vanilla_bytes() {
        let uuid = Uuid::from_u128(0);
        let wp = TrackedWaypoint::azimuth(
            Operation::Update,
            uuid,
            WaypointIcon { style: STYLE_BOWTIE.into(), color: Some(0xFF12_3456u32 as i32) },
            90.0,
        );
        let mut out = Vec::new();
        wp.encode(&mut out);

        let mut want: Vec<u8> = Vec::new();
        want.push(0x02); // operation UPDATE
        want.push(0x01); // Either left
        want.extend_from_slice(&[0u8; 16]); // zero UUID
        want.push(0x10); // "minecraft:bowtie" is 16 chars
        want.extend_from_slice(b"minecraft:bowtie");
        want.push(0x01); // color present
        want.extend_from_slice(&[0x12, 0x34, 0x56]); // ARGB red/green/blue bytes
        want.push(0x03); // Type.AZIMUTH
        want.extend_from_slice(&90.0f32.to_be_bytes());
        assert_eq!(out, want, "azimuth/colour bytes diverge from the vanilla codec");
    }

    /// `removeWaypoint` is `TrackedWaypoint.empty`: icon NULL and type
    /// EMPTY, so the trailing payload is empty.
    #[test]
    fn untrack_waypoint_writes_the_null_icon_and_no_payload() {
        let uuid = Uuid::from_u128(1);
        let mut out = Vec::new();
        TrackedWaypoint::remove(uuid).encode(&mut out);

        let mut want: Vec<u8> = Vec::new();
        want.push(0x01); // operation UNTRACK
        want.push(0x01); // Either left
        want.extend_from_slice(uuid.as_bytes());
        want.push(0x11);
        want.extend_from_slice(b"minecraft:default");
        want.push(0x00); // no color
        want.push(0x00); // Type.EMPTY
        assert_eq!(out, want, "untrack bytes diverge from TrackedWaypoint.empty");
    }

    #[test]
    fn tracked_waypoint_ref_matches_owned_wire_bytes_for_all_variants() {
        let uuids = [
            Uuid::from_u128(0),
            Uuid::from_u128(1),
            Uuid::from_u128(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10),
            Uuid::from_u128(u128::MAX),
        ];
        let ops = [Operation::Track, Operation::Untrack, Operation::Update];
        let styles = [STYLE_DEFAULT, STYLE_BOWTIE, "custom:star", ""];
        let colors = [None, Some(0), Some(0x00FF_55AA), Some(0xFF12_3456u32 as i32), Some(-1)];
        let kinds = [
            WaypointKind::Empty,
            WaypointKind::Position { x: 0, y: 0, z: 0 },
            WaypointKind::Position { x: 100, y: 64, z: -3 },
            WaypointKind::Position { x: i32::MIN, y: -64, z: i32::MAX },
            WaypointKind::Chunk { x: 0, z: 0 },
            WaypointKind::Chunk { x: -12345, z: 67890 },
            WaypointKind::Azimuth { angle: 0.0 },
            WaypointKind::Azimuth { angle: -std::f32::consts::PI },
            WaypointKind::Azimuth { angle: 90.0 },
            WaypointKind::Azimuth { angle: f32::MIN_POSITIVE },
        ];

        let mut owned_bytes = Vec::new();
        let mut ref_bytes = Vec::new();

        for &uuid in &uuids {
            owned_bytes.clear();
            ref_bytes.clear();
            TrackedWaypoint::remove(uuid).encode(&mut owned_bytes);
            TrackedWaypointRef::remove(uuid).encode(&mut ref_bytes);
            assert_eq!(ref_bytes, owned_bytes, "remove mismatch for {uuid}");

            for &op in &ops {
                for &style in &styles {
                    for &color in &colors {
                        let icon = WaypointIcon { style: style.into(), color };
                        for &kind in &kinds {
                            let owned = TrackedWaypoint {
                                operation: op,
                                uuid,
                                icon: icon.clone(),
                                kind,
                            };
                            let borrowed = TrackedWaypointRef::new(op, uuid, &icon, kind);
                            owned_bytes.clear();
                            ref_bytes.clear();
                            owned.encode(&mut owned_bytes);
                            borrowed.encode(&mut ref_bytes);
                            assert_eq!(
                                ref_bytes, owned_bytes,
                                "wire mismatch for op={op:?} style={style:?} color={color:?} kind={kind:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
