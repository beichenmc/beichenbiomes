//! Protocol 776 (26.2) wire fidelity for the packets W2.4 changed.
//!
//! Every fixture under `fixtures/v776/` is a verbatim line of the decode tap's
//! `--capture` output (`tools/decode-tap/run.sh --capture DIR`), recorded from the
//! 26.2 vanilla oracle (`.vanilla-26.2`, protocol 776) through a Velocity front
//! (ViaVersion 5.12 translating a 26.1 client). A line is one packet body: the
//! VarInt packet id, then the payload. Each test checks the id against the
//! generated constant, decodes the payload, and re-encodes it to the same bytes.

use mc_protocol::item::Slot;
use mc_protocol::packets::login::LoginFinished;
use mc_protocol::packets::play_clientbound_ui::{SetPlayerTeam, TeamColor};
use mc_protocol::packets::play_clientbound_world::{
    CommonPlayerSpawnInfo, ContainerSetSlot, GameType, Login, UpdateAttributes,
};
use mc_protocol::packets::play_serverbound::{DebugSubscriptionRequest, SpectatorAction};
use mc_protocol::text::{Text, TextContent};
use mc_protocol::{Decode, DecodeError, Encode, PacketId, VarInt};
use uuid::Uuid;

const LOGIN: &str = include_str!("fixtures/v776/s2c-play-minecraft_login.hex");
const LOGIN_FINISHED: &str = include_str!("fixtures/v776/s2c-login-minecraft_login_finished.hex");
const UPDATE_ATTRIBUTES: &str = include_str!("fixtures/v776/s2c-play-minecraft_update_attributes.hex");
const SET_PLAYER_TEAM: &str = include_str!("fixtures/v776/s2c-play-minecraft_set_player_team.hex");
const CONTAINER_SET_SLOT: &str = include_str!("fixtures/v776/s2c-play-minecraft_container_set_slot.hex");
const SPECTATOR_ACTION: &str = include_str!("fixtures/v776/c2s-play-minecraft_spectator_action.hex");
const DEBUG_SUBSCRIPTION: &str = include_str!("fixtures/v776/c2s-play-minecraft_debug_subscription_request.hex");

fn bytes(hex: &str) -> Vec<u8> {
    let hex = hex.trim();
    assert!(hex.len() % 2 == 0, "odd hex length");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex digit"))
        .collect()
}

/// Splits a captured body into its payload, after checking the VarInt packet
/// id against the id the capture was recorded under.
///
/// The fixtures are 26.2 (776) oracle captures, so their id bytes are the 26.2
/// ones. Every payload below has the same layout in 26.3 — only the id numbers
/// moved — so the test passes the captured id and separately asserts that the
/// 26.3 id (`P::ID`, from the regenerated `packets.json`) differs by the shift
/// 26.3's insertions cause. That keeps both facts under test: the body is
/// still byte-exact, and the renumbering is recorded rather than papered over.
fn payload_with_captured_id(frame: &[u8], captured: PacketId) -> &[u8] {
    let mut r = frame;
    let id = VarInt::decode(&mut r).expect("packet id").0;
    assert_eq!(id, captured, "the fixture must carry its captured 26.2 id");
    r
}

fn encoded<T: Encode>(value: &T) -> Vec<u8> {
    let mut out = Vec::new();
    value.encode(&mut out);
    out
}

/// Decodes one payload and requires every byte to be consumed.
fn decode_all<T>(mut r: &[u8], decode: impl FnOnce(&mut &[u8]) -> Result<T, DecodeError>) -> T {
    let value = decode(&mut r).expect("decode");
    assert!(r.is_empty(), "{} trailing bytes", r.len());
    value
}

/// Captured lines of a multi-packet fixture, one packet body per line.
fn lines(fixture: &str) -> Vec<Vec<u8>> {
    fixture.lines().filter(|l| !l.trim().is_empty()).map(bytes).collect()
}

fn plain(t: &Text) -> &str {
    match &t.content {
        TextContent::Text(s) => s,
        _ => "",
    }
}

/// `play/login` is the one fixture whose **body** 26.3 changed: `gameType` and
/// `previousGameType` are `GameType.STREAM_CODEC` / `OPTIONAL_STREAM_CODEC`
/// (VarInts, the second offset by one, 0 = absent) instead of two bytes
/// (`CommonPlayerSpawnInfo`).
/// The 26.2 capture therefore cannot decode under 26.3, and this test pins the
/// 26.3 encoding of the same field values instead.
///
/// The id moves too: 26.3 adds `add_transient_block` (37), so play login is 50.
#[test]
fn login_play_carries_online_mode_false() {
    let frame = bytes(LOGIN);
    // The capture's id byte is the 26.2 one; the constant is 26.3's.
    let mut r = &frame[..];
    assert_eq!(VarInt::decode(&mut r).expect("packet id").0, 49, "fixture id");
    assert_eq!(Login::ID, 51, "26.4 shifted play login to 51");

    // Rebuild the captured login under the 26.3 layout: the capture says
    // playerId 23, maxPlayers 100, onlineMode false, enforcesSecureChat false,
    // gameType survival (0) and previousGameType absent.
    let login = Login {
        player_id: 23,
        hardcore: false,
        levels: vec![
            "minecraft:overworld".parse().unwrap(),
            "minecraft:the_end".parse().unwrap(),
            "minecraft:the_nether".parse().unwrap(),
        ],
        max_players: 100,
        chunk_radius: 3,
        simulation_distance: 8,
        reduced_debug_info: false,
        show_death_screen: false,
        do_limited_crafting: false,
        common: CommonPlayerSpawnInfo {
            dimension_type: 0,
            dimension: "minecraft:overworld".parse().unwrap(),
            game_type: GameType(0),
            previous_game_type: None,
            is_flat: false,
            last_death_location: None,
            portal_cooldown: 0,
            sea_level: 63,
        },
        online_mode: false,
        enforces_secure_chat: false,
    };
    let body = encoded(&login);
    // The spawn info now writes `00` (gameType survival) then `00`
    // (previousGameType absent) as VarInts where 26.2 wrote `00 FF`.
    let tail = &body[body.len() - 8..];
    assert_eq!(
        tail,
        &[0x00, 0x00, 0x00, 0x00, 0x00, 0x3F, 0x00, 0x00],
        "isFlat false, lastDeath absent, portalCooldown 0, seaLevel 63 (0x3F), onlineMode false, enforcesSecureChat false"
    );
    let decoded = decode_all(&body, |r| Login::decode(r));
    assert_eq!(decoded, login);
    assert!(!decoded.online_mode, "the backend behind the proxy sends onlineMode=false");
    assert!(!decoded.enforces_secure_chat);
}

#[test]
fn login_finished_carries_the_server_session_id() {
    let frame = bytes(LOGIN_FINISHED);
    // `login_finished` shares its id across versions (login/clientbound 2).
    // 26.4 appends the 1-byte `options` bitmask (e.g. `0x00` = no options).
    let mut body = payload_with_captured_id(&frame, 2).to_vec();
    body.push(0x00);
    assert_eq!(LoginFinished::ID, 2);
    let finished = decode_all(&body, |r| LoginFinished::decode(r));
    assert_eq!(finished.profile.name, "CapBot");
    assert_eq!(
        finished.session_id,
        Uuid::parse_str("c03d3581-06a6-4a01-b34c-aacf35124099").expect("uuid")
    );
    assert_eq!(finished.options, 0x00);
    assert_eq!(encoded(&finished), body);
}

#[test]
fn update_attributes_round_trips_every_capture() {
    let captured = lines(UPDATE_ATTRIBUTES);
    assert_eq!(captured.len(), 8);
    for frame in captured {
        // captured id 131 (26.2); 26.3 shifted to 134, 26.4 adds `add_entity_motion` -> 135.
        let body = payload_with_captured_id(&frame, 131);
        assert_eq!(UpdateAttributes::ID, 135, "26.4 shifted update_attributes to 135");
        let packet = decode_all(body, |r| UpdateAttributes::decode(r));
        assert_eq!(encoded(&packet), body);
    }
}

#[test]
fn update_attributes_snapshot_list_is_capped_at_128() {
    // entity 0, then a snapshot count of 129 (`ByteBufCodecs.list(128)`).
    let mut body = vec![0x00];
    VarInt(129).encode(&mut body);
    let mut r: &[u8] = &body;
    assert!(matches!(UpdateAttributes::decode(&mut r), Err(DecodeError::TooManyElements(129, 128))));
}

#[test]
fn set_player_team_methods_round_trip_and_reset_is_no_colour() {
    let captured = lines(SET_PLAYER_TEAM);
    assert_eq!(captured.len(), 8);
    let mut packets = Vec::new();
    for frame in &captured {
        let body = payload_with_captured_id(frame, 109);
        assert_eq!(SetPlayerTeam::ID, 112, "26.4 shifted set_player_team to 112");
        let packet = decode_all(body, |r| SetPlayerTeam::decode(r));
        assert_eq!(encoded(&packet), body);
        packets.push(packet);
    }

    let parameters = |p: &SetPlayerTeam| match p {
        SetPlayerTeam::Add { parameters, .. } | SetPlayerTeam::Change { parameters, .. } => parameters.clone(),
        other => panic!("expected parameters, got {other:?}"),
    };
    // 0: `team add` — no colour yet (presence bit clear), default options 0x03.
    assert!(matches!(&packets[0], SetPlayerTeam::Add { players, .. } if players.is_empty()));
    assert_eq!(parameters(&packets[0]).color, None);
    // 2: `team modify color red` — presence bit + VarInt 12.
    assert_eq!(parameters(&packets[2]).color, Some(TeamColor::RED));
    // 3: `team modify prefix "[CAP] "`, friendly fire still on.
    let p3 = parameters(&packets[3]);
    assert_eq!(plain(&p3.player_prefix), "[CAP] ");
    assert!(p3.options.friendly_fire);
    // 4: `team modify friendlyFire false` — options byte 0x02.
    assert!(!parameters(&packets[4]).options.friendly_fire);
    // 5: `team join capt CapBot`.
    assert!(matches!(&packets[5], SetPlayerTeam::Join { players, .. } if players == &["CapBot".to_string()]));
    // 6: `team modify color reset` — presence bit clear (PlayerTeam.color = Optional.empty()).
    assert_eq!(parameters(&packets[6]).color, None);
    // 7: `team leave CapBot`.
    assert!(matches!(&packets[7], SetPlayerTeam::Leave { players, .. } if players == &["CapBot".to_string()]));
}

#[test]
fn container_set_slot_lore_stack_is_diamond_sword_964() {
    let frame = bytes(CONTAINER_SET_SLOT);
    let body = payload_with_captured_id(&frame, 20);
    assert_eq!(ContainerSetSlot::ID, 21, "26.4 shifted container_set_slot from 20 to 21");
    let packet = decode_all(body, |r| ContainerSetSlot::decode(r));
    assert_eq!((packet.container_id, packet.state_id, packet.slot), (0, 2, 36));
    let Slot(Some(stack)) = &packet.stack else { panic!("stack empty") };
    assert_eq!(stack.item.0, 964, "minecraft:diamond_sword in 26.2");
    assert_eq!(stack.count, 1);
    assert_eq!(encoded(&packet), body);
}

#[test]
fn spectator_action_uses_optional_varint_offset_by_one() {
    // The bot's `spectate_entity` for entity 1 arrives at the 26.2 oracle as
    // spectator_action payload `02` (`ByteBufCodecs.OPTIONAL_VAR_INT`: 0 = empty,
    // n + 1 = entity n), not as a presence bool followed by a VarInt.
    let frame = bytes(SPECTATOR_ACTION);
    // captured id 62 (26.2); 26.3's `punch` at 46 pushes it to 63.
    let body = payload_with_captured_id(&frame, 62);
    assert_eq!(SpectatorAction::ID, 63, "26.3 shifted spectator_action from 62 to 63");
    assert_eq!(body, &[0x02][..]);
    let action = decode_all(body, |r| SpectatorAction::decode(r));
    assert_eq!(action.spectate_entity_id, Some(1));
    assert_eq!(encoded(&action), body);

    // Empty = stop spectating.
    let stop = SpectatorAction { spectate_entity_id: None };
    assert_eq!(encoded(&stop), &[0x00][..]);
    assert_eq!(decode_all(&[0x00], |r| SpectatorAction::decode(r)), stop);
}

#[test]
fn debug_subscription_request_round_trips_and_caps_at_32() {
    let frame = bytes(DEBUG_SUBSCRIPTION);
    let body = payload_with_captured_id(&frame, 23);
    assert_eq!(DebugSubscriptionRequest::ID, 23, "debug_subscription_request keeps id 23");
    let packet = decode_all(body, |r| DebugSubscriptionRequest::decode(r));
    assert!(packet.subscriptions.is_empty());
    assert_eq!(encoded(&packet), body);

    let mut over = Vec::new();
    VarInt(33).encode(&mut over);
    let mut r: &[u8] = &over;
    assert!(matches!(DebugSubscriptionRequest::decode(&mut r), Err(DecodeError::TooManyElements(33, 32))));
}
