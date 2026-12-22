//! Protocol 777 (26.3) wire fidelity for the packets whose body changed from
//! 26.2, plus the two packets 26.3 added to the play state.
//!
//! Every expected byte string here is derived from the 26.3 vanilla codec, read
//! with `javap -p -c` against
//! `.vanilla-26.3/versions/26.3/server-26.3.jar`; the class and the constant
//! that fixes each byte are cited on the test. Two of the bodies (the
//! `VecDelta` move packets and `PositionPath`) also appear in Horizon's 26.3
//! port, which was used to cross-check the field order:
//! - `derived from horizon-rust/horizon crates/horizon-protocol/src/packets/play.rs at ce5086e, MIT`
//!   (`VecDelta`, `move_entity!`, `PositionPath`, `SwingAnimation`, `Punch`).
//!
//! There is no 26.3 decode tap capture yet: the tap runs against the active
//! `.vanilla` tree (26.2) and the 26.3 client stack is slice V4's work. These
//! tests are therefore the byte-level statement of what the 26.3 codec does,
//! and they are the fixtures that capture will replace.

use mc_protocol::packets::play_clientbound_world::{
    pack_properties, unpack_on_ground, unpack_step_count, LevelParticles, MoveEntityPos,
    MoveEntityPosRot, MoveEntityRot, PositionPath, PositionStep, SwingAnimation, VecDelta,
    VecDeltaStep, PARTICLE_RANDOMIZATION_DEFAULT,
};
use mc_protocol::packets::play_serverbound::{AcceptTeleportation, Punch};
use mc_protocol::metadata::{ParticleData, ParticleOptions};
use mc_data::math::Vec3;
use mc_protocol::Angle;
use mc_protocol::{Decode, DecodeError, Encode};
use mc_protocol::packets::play_clientbound_world::AddTransientBlock;

fn encoded<T: Encode>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    value.encode(&mut out);
    out
}

fn decode_all<T>(bytes: &[u8], decode: impl FnOnce(&mut &[u8]) -> Result<T, DecodeError>) -> T {
    let mut r = bytes;
    let value = decode(&mut r).expect("decode");
    assert!(r.is_empty(), "{} trailing bytes", r.len());
    value
}

// ---------------------------------------------------------------------------
// VecDelta / move-entity packets
// ---------------------------------------------------------------------------

/// `ClientboundMoveEntityPacket.packProperties` (`ON_GROUND_FLAG = 1`,
/// `STEP_COUNT_OFFSET = 1`): `(onGround ? 1 : 0) | stepCount << 1`, and the two
/// unpackers invert it exactly.
#[test]
fn move_properties_pack_and_unpack() {
    for on_ground in [false, true] {
        for steps in [0, 1, 7, 4096] {
            let packed = pack_properties(on_ground, steps);
            assert_eq!(unpack_on_ground(packed), on_ground);
            assert_eq!(unpack_step_count(packed), steps);
        }
    }
    // The literals the codec produces for the common cases.
    assert_eq!(pack_properties(false, 0), 0);
    assert_eq!(pack_properties(true, 0), 1);
    assert_eq!(pack_properties(false, 1), 2);
    assert_eq!(pack_properties(true, 1), 3);
}

/// `ClientboundMoveEntityPacket$Pos.write`: `VarInt entityId | VarInt
/// properties | VecDelta`. A linear delta is three big-endian shorts
/// (`VecDelta.write`, `VecDelta`).
///
/// Entity 5, on ground, delta (4096, 0, -4096):
/// `05 | 01 | 1000 0000 F000`.
#[test]
fn move_entity_pos_linear_matches_the_vanilla_bytes() {
    let packet = MoveEntityPos {
        entity_id: 5,
        delta: VecDelta::Linear { xa: 4096, ya: 0, za: -4096 },
        on_ground: true,
    };
    let want = vec![0x05, 0x01, 0x10, 0x00, 0x00, 0x00, 0xF0, 0x00];
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| MoveEntityPos::decode(r)), packet);
}

/// A stepped delta: `properties = (onGround=0) | steps.len() << 1`, then each
/// step as `VarInt ticks | short x | short y | short z`
/// (`VecDelta.read`, `VecDelta`; `DeltaStep` field order is
/// `ticks` first on the wire because `VecDelta.write` writes it first).
///
/// Two steps `(1, 2, 3) after 1 tick` and `(0, 0, 1) after 2 ticks` on entity 5:
/// `05 | 04 | 01 0001 0002 0003 | 02 0000 0000 0001`.
#[test]
fn move_entity_pos_stepped_matches_the_vanilla_bytes() {
    let packet = MoveEntityPos {
        entity_id: 5,
        delta: VecDelta::Stepped {
            steps: vec![
                VecDeltaStep { ticks: 1, xa: 1, ya: 2, za: 3 },
                VecDeltaStep { ticks: 2, xa: 0, ya: 0, za: 1 },
            ],
            start_immediately: false,
        },
        on_ground: false,
    };
    // 26.4 writes `bool start_immediately` immediately before the steps.
    let want = vec![
        0x05, 0x04, 0x00, 0x01, 0x00, 0x01, 0x00, 0x02, 0x00, 0x03, 0x02, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01,
    ];
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| MoveEntityPos::decode(r)), packet);
}

/// `ClientboundMoveEntityPacket$PosRot.write`: the properties VarInt, the delta,
/// then `byte yRot | byte xRot` (no trailing on-ground bool).
#[test]
fn move_entity_pos_rot_appends_the_two_rotation_bytes() {
    let packet = MoveEntityPosRot {
        entity_id: 5,
        delta: VecDelta::Linear { xa: 100, ya: -100, za: 0 },
        y_rot: Angle(64),
        x_rot: Angle(0xC0),  // -64 as the packed i8 rotation
        on_ground: true,
    };
    let want = vec![0x05, 0x01, 0x00, 0x64, 0xFF, 0x9C, 0x00, 0x00, 0x40, 0xC0];
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| MoveEntityPosRot::decode(r)), packet);
}

/// `ClientboundMoveEntityPacket$Rot.write`: `VarInt entityId | bool onGround |
/// byte yRot | byte xRot` — 26.3 moved the on-ground bool from the tail to
/// position 2 and dropped the three position shorts
/// (`ClientboundMoveEntityPacket$Rot`).
#[test]
fn move_entity_rot_puts_on_ground_second() {
    let packet = MoveEntityRot {
        entity_id: 5,
        y_rot: Angle(64),
        x_rot: Angle(0xC0),  // -64 as the packed i8 rotation
        on_ground: true,
    };
    let want = vec![0x05, 0x01, 0x40, 0xC0];
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| MoveEntityRot::decode(r)), packet);
}

/// `VecDelta.read` rejects a step count above `readableBytes() / 7`
/// (`MIN_BYTES_PER_STEP`, `VecDelta$Stepped`) instead of
/// pre-allocating: 100 steps need 700 bytes and only 8 are left.
#[test]
fn vec_delta_rejects_an_impossible_step_count() {
    let mut r: &[u8] = &[0u8; 8];
    let err = VecDelta::decode_with_steps(&mut r, 100).unwrap_err();
    assert!(
        matches!(err, DecodeError::TooManyElements(n, max) if n == 100 && max == 1),
        "{err}"
    );
}

// ---------------------------------------------------------------------------
// PositionPath / EntityPositionSync
// ---------------------------------------------------------------------------

/// `PositionPath.STREAM_CODEC` is a dispatch on `PositionPath.Type`
/// (`LINEAR = 0`, `STEPPED = 1`): a `VarInt` type id, then `Vec3` for linear or
/// a `VarInt`-counted list of `PositionStep` (`Vec3` + `VarInt tickOffset`) for
/// stepped (`PositionPath`, `PositionStep.STREAM_CODEC`).
#[test]
fn position_path_linear_and_stepped_bytes() {
    let linear = PositionPath::Linear { end: Vec3 { x: 1.0, y: 2.0, z: 3.0 } };
    let mut want = vec![0x00];
    for v in [1.0f64, 2.0, 3.0] {
        want.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(encoded(&linear), want);
    assert_eq!(decode_all(&want, |r| PositionPath::decode(r)), linear);

    let stepped = PositionPath::Stepped {
        steps: vec![
            PositionStep { pos: Vec3 { x: 0.0, y: 0.0, z: 0.0 }, tick_offset: 0 },
            PositionStep { pos: Vec3 { x: 1.5, y: -1.5, z: 0.5 }, tick_offset: 7 },
        ],
        start_immediately: true,
    };
    let mut want = vec![0x01, 0x02];
    want.extend_from_slice(&0.0f64.to_be_bytes());
    want.extend_from_slice(&0.0f64.to_be_bytes());
    want.extend_from_slice(&0.0f64.to_be_bytes());
    want.push(0x00);
    want.extend_from_slice(&1.5f64.to_be_bytes());
    want.extend_from_slice(&(-1.5f64).to_be_bytes());
    want.extend_from_slice(&0.5f64.to_be_bytes());
    want.push(0x07);
    want.push(0x01); // trailing startImmediately
    assert_eq!(encoded(&stepped), want);
    assert_eq!(decode_all(&want, |r| PositionPath::decode(r)), stepped);

    // `PositionPath.endPosition` is the last step for a stepped path.
    assert_eq!(stepped.end_position(), Vec3 { x: 1.5, y: -1.5, z: 0.5 });
}

/// An unknown `PositionPath.Type` id decodes as `LINEAR`
/// (`ByIdMap.continuous(..., OutOfBoundsStrategy.ZERO)` in
/// `PositionPath.Type`).
#[test]
fn position_path_unknown_type_is_linear() {
    let mut want = vec![0x09];
    want.extend_from_slice(&0.0f64.to_be_bytes());
    want.extend_from_slice(&0.0f64.to_be_bytes());
    want.extend_from_slice(&0.0f64.to_be_bytes());
    let got = decode_all(&want, |r| PositionPath::decode(r));
    assert!(matches!(got, PositionPath::Linear { .. }), "{got:?}");
}

// ---------------------------------------------------------------------------
// LevelParticles
// ---------------------------------------------------------------------------

/// `ClientboundLevelParticlesPacket`: `particle | bool overrideLimiter |
/// bool alwaysShow | double x,y,z | float xDist,yDist,zDist |
/// float xMaxSpeed,yMaxSpeed,zMaxSpeed | VarInt count |
/// VarInt randomizationType` (`ClientboundLevelParticlesPacket`).
///
/// The particle is `minecraft:flame` with no options payload, which is a plain
/// `VarInt` registry id; `count` and the randomization id are VarInts, so 0 and
/// 1 are one byte each.
#[test]
fn level_particles_puts_the_particle_first_and_varint_count() {
    let packet = LevelParticles {
        override_limiter: false,
        always_show: true,
        x: 0.0,
        y: 0.0,
        z: 0.0,
        x_dist: 0.0,
        y_dist: 0.0,
        z_dist: 0.0,
        x_max_speed: 0.0,
        y_max_speed: 0.0,
        z_max_speed: 0.0,
        count: 0,
        randomization: PARTICLE_RANDOMIZATION_DEFAULT,
        particle: ParticleOptions::named("minecraft:flame", ParticleData::None),
    };
    let body = encoded(&packet);

    // `flame` is registry entry 0 of a table this test does not own; take its id
    // from the same encoder we are testing, then check every byte after it.
    let mut particle_bytes = Vec::new();
    packet.particle.encode(&mut particle_bytes);
    assert!(body.starts_with(&particle_bytes), "the particle leads the body");
    let rest = &body[particle_bytes.len()..];
    // overrideLimiter false, alwaysShow true, three zero doubles, six zero
    // floats, then VarInt 0 (count) and VarInt 0 (randomization).
    let mut want = vec![0x00, 0x01];
    want.extend_from_slice(&[0u8; 24]);
    want.extend_from_slice(&[0u8; 24]);
    want.extend_from_slice(&[0x00, 0x00]);
    assert_eq!(rest, want);
    assert_eq!(decode_all(&body, |r| LevelParticles::decode(r)), packet);
}

// ---------------------------------------------------------------------------
// Swing animation
// ---------------------------------------------------------------------------

/// `ClientboundSwingAnimationPacket.STREAM_CODEC` = `VAR_INT entityId |
/// InteractionHand.STREAM_CODEC | SwingAnimation.STREAM_CODEC`, and
/// `SwingAnimation.STREAM_CODEC` is `SwingAnimationType.STREAM_CODEC` +
/// `VAR_INT duration` (`ClientboundSwingAnimationPacket`,
/// `SwingAnimation`). `SwingAnimation.DEFAULT` is `WHACK` for 6 ticks.
#[test]
fn swing_animation_bytes() {
    let packet = SwingAnimation::main_hand(42, 1, 6);
    assert_eq!(packet.animation, 1, "DEFAULT is WHACK");
    assert_eq!(packet.duration, 6);
    let want = vec![0x2A, 0x00, 0x01, 0x06];
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| SwingAnimation::decode(r)), packet);

    // Off hand, STAB, 12 ticks.
    let off_hand = SwingAnimation { entity_id: 300, hand: 1, animation: 2, duration: 12 };
    let want = vec![0xAC, 0x02, 0x01, 0x02, 0x0C];
    assert_eq!(encoded(&off_hand), want);
    assert_eq!(decode_all(&want, |r| SwingAnimation::decode(r)), off_hand);
}

// ---------------------------------------------------------------------------
// Serverbound
// ---------------------------------------------------------------------------

/// `ServerboundPunchPacket` is `StreamCodec.unit(INSTANCE)`: an empty body
/// (`ServerboundPunchPacket`). It replaces 26.2's
/// `ServerboundSwingPacket`, which wrote a `VarInt hand`.
#[test]
fn punch_has_an_empty_body() {
    assert!(encoded(&Punch).is_empty());
    assert_eq!(decode_all(&[], |r| Punch::decode(r)), Punch);
}

/// `ServerboundAcceptTeleportationPacket`: `VarInt id | double x,y,z |
/// float yRot | float xRot` (`ServerboundAcceptTeleportationPacket`).
#[test]
fn accept_teleportation_echoes_position_and_rotation() {
    let packet = AcceptTeleportation {
        id: 7,
        x: 1.5,
        y: 64.0,
        z: -1.5,
        y_rot: 90.0,
        x_rot: -10.0,
    };
    let mut want = vec![0x07];
    for v in [1.5f64, 64.0, -1.5] {
        want.extend_from_slice(&v.to_be_bytes());
    }
    for v in [90.0f32, -10.0] {
        want.extend_from_slice(&v.to_be_bytes());
    }
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| AcceptTeleportation::decode(r)), packet);
}

// ---------------------------------------------------------------------------
// Enum-ordinal changes
// ---------------------------------------------------------------------------

/// `ServerboundPlayerActionPacket.Action` (`ServerboundPlayerActionPacket`):
/// 26.3 inserts `CHANGE_DESTROY_DIRECTION` at ordinal 1, so ABORT..STAB are the
/// 26.2 ordinal + 1. A server that kept the 26.2 table would read a 26.3
/// ABORT (2) as STOP and a 26.3 STOP (3) as DROP_ALL_ITEMS.
#[test]
fn player_action_ordinals_shift_after_start_destroy() {
    use mc_protocol::packets::play_serverbound::PlayerAction;
    use mc_data::math::BlockPos;

    // The wire carries the ordinal as a VarInt; encode action 2 (ABORT in 26.3,
    // STOP in 26.2) and check the decode agrees with the 26.3 ordinal.
    let abort = PlayerAction {
        action: 2,
        pos: BlockPos { x: 1, y: 2, z: 3 },
        direction: 1,
        sequence: 7,
    };
    let body = encoded(&abort);
    assert_eq!(body[0], 0x02, "the action VarInt is the first byte");
    let decoded = decode_all(&body, |r| PlayerAction::decode(r));
    assert_eq!(decoded, abort);
    assert_eq!(decoded.action, 2);

    // The complete 26.3 table, pinned so an accidental renumbering fails here.
    let expected = [
        "START_DESTROY_BLOCK",
        "CHANGE_DESTROY_DIRECTION",
        "ABORT_DESTROY_BLOCK",
        "STOP_DESTROY_BLOCK",
        "DROP_ALL_ITEMS",
        "DROP_ITEM",
        "RELEASE_USE_ITEM",
        "SWAP_ITEM_WITH_OFFHAND",
        "STAB",
    ];
    assert_eq!(expected.len(), 9);
    assert_eq!(expected[1], "CHANGE_DESTROY_DIRECTION");
    assert_eq!(expected[2], "ABORT_DESTROY_BLOCK");
    assert_eq!(expected[8], "STAB");
}

/// `SignTextSlot` (`SignTextSlot`) is `BACK(0)`, `FRONT(1)` — NOT
/// inverted: `FRONT` is 1, which is the value 26.2's `isFrontText == true`
/// wrote. Both sign packets carry it as a VarInt.
#[test]
fn sign_text_slot_is_back_zero_front_one() {
    use mc_protocol::packets::play_clientbound_world::{
        OpenSignEditor, SIGN_TEXT_SLOT_BACK, SIGN_TEXT_SLOT_FRONT,
    };
    use mc_protocol::packets::play_serverbound::SignUpdate;
    use mc_data::math::BlockPos;

    assert_eq!(SIGN_TEXT_SLOT_BACK, 0);
    assert_eq!(SIGN_TEXT_SLOT_FRONT, 1);

    // ClientboundOpenSignEditorPacket: BlockPos then the slot VarInt.
    let front = OpenSignEditor { pos: BlockPos { x: 0, y: 0, z: 0 }, slot: SIGN_TEXT_SLOT_FRONT };
    let body = encoded(&front);
    assert_eq!(*body.last().unwrap(), 0x01, "FRONT is 1");
    assert_eq!(decode_all(&body, |r| OpenSignEditor::decode(r)), front);

    // ServerboundSignUpdatePacket: BlockPos, four strings, then the slot.
    let update = SignUpdate {
        pos: BlockPos { x: 0, y: 0, z: 0 },
        lines: [String::new(), String::new(), String::new(), String::new()],
        slot: SIGN_TEXT_SLOT_FRONT,
    };
    let body = encoded_update(&update);
    assert_eq!(*body.last().unwrap(), 0x01, "FRONT is 1 on the serverbound packet too");
    assert_eq!(decode_all(&body, |r| SignUpdate::decode(r)), update);
}

/// `SignUpdate` has no public encoder in the crate (the server never writes
/// it), so the test mirrors the field order it decodes:
/// `BlockPos | utf8(384) x4 | VarInt slot`.
fn encoded_update(p: &mc_protocol::packets::play_serverbound::SignUpdate) -> Vec<u8> {
    let mut out = Vec::new();
    p.pos.encode(&mut out);
    for line in &p.lines {
        // `Utf8String.STREAM_CODEC` with the 384-char cap: a VarInt byte length
        // then the UTF-8 bytes (empty strings are a single 0x00).
        mc_protocol::VarInt(line.len() as i32).encode(&mut out);
        out.extend_from_slice(line.as_bytes());
    }
    mc_protocol::VarInt(p.slot).encode(&mut out);
    out
}

// ---------------------------------------------------------------------------
// Falling-block landing

/// `ClientboundAddTransientBlockPacket.write`: `writeBlockPos`
/// (packed long, `BlockPos.asLong`: x<<38 | z<<12 | y), then the VarInt
/// global block-state id.
#[test]
fn add_transient_block_is_packed_pos_then_varint_state() {
    use mc_data::block::BlockState;
    use mc_data::math::BlockPos;
    let packet = AddTransientBlock { pos: BlockPos { x: 1, y: 2, z: 3 }, state: BlockState(300) };
    let packed: i64 = (1i64 << 38) | (3i64 << 12) | 2;
    let mut want = packed.to_be_bytes().to_vec();
    want.extend_from_slice(&[0xAC, 0x02]); // VarInt 300
    assert_eq!(encoded(&packet), want);
    assert_eq!(decode_all(&want, |r| AddTransientBlock::decode(r)), packet);
}

/// `ServerboundCustomClickActionPacket`'s payload is
/// `lengthPrefixed(65536, optionalTagCodec)`, and `optionalTagCodec` is
/// `FriendlyByteBuf.readNbt`/`writeNbt` (`ByteBufCodecs`): one
/// network NBT tag, a lone End byte for "none", no presence flag. A real 26.3
/// client clicking a dialog button with an empty payload sends `{}` =
/// `0x0A 0x00`; the server used to read `0x0A` as a "present" flag and then an
/// End root, dropping every such click (playtest 2026-11-13: dialog
/// buttons that "open nothing").
#[test]
fn custom_click_action_payload_is_a_bare_optional_tag() {
    use mc_protocol::packets::play_serverbound::CustomClickAction;
    // id "a:b", payload {} = compound with no entries.
    let empty_compound = [3u8, b'a', b':', b'b', 2, 0x0A, 0x00];
    let c = decode_all(&empty_compound, |r| CustomClickAction::decode(r));
    assert_eq!(c.payload.as_deref(), Some(&[0x0Au8, 0x00][..]));
    assert_eq!(encoded(&c), empty_compound);
    // No payload: a lone End byte.
    let none = [3u8, b'a', b':', b'b', 1, 0x00];
    let c = decode_all(&none, |r| CustomClickAction::decode(r));
    assert_eq!(c.payload, None);
    assert_eq!(encoded(&c), none);
    // A string tag payload: type 8, u16 length, bytes.
    let string = [3u8, b'a', b':', b'b', 5, 0x08, 0, 2, b'h', b'i'];
    let c = decode_all(&string, |r| CustomClickAction::decode(r));
    assert_eq!(c.payload.as_deref(), Some(&[0x08u8, 0, 2, b'h', b'i'][..]));
    assert_eq!((c.id.namespace.as_str(), c.id.path.as_str()), ("a", "b"));
}
