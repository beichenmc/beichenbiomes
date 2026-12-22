//! Serverbound enum codecs must apply vanilla 26.3's per-enum bounds strategy.
use mc_data::math::BlockPos;
use mc_protocol::item::HashedStack;
use mc_protocol::packets::configuration::{ClientInformation, ServerboundResourcePack};
use mc_protocol::packets::handshake::Intention;
use mc_protocol::packets::play_serverbound::{
    ChangeDifficulty, ChangeGameMode, ClientCommand, ContainerClick, Interact, PlayerAction,
    PlayerCommand, RecipeBookChangeSettings, ResourcePack, SeenAdvancements, SetCommandBlock,
    SetStructureBlock, SetTestBlock, SignUpdate, TestInstanceBlockAction, UseItem, UseItemOn,
};
use mc_protocol::{BlockHitResult, Decode, DecodeError, Encode, VarInt};

fn block_hit_bytes(direction: i32) -> Vec<u8> {
    let mut bytes = Vec::new();
    BlockPos::ZERO.encode(&mut bytes);
    VarInt(direction).encode(&mut bytes);
    0.5f32.encode(&mut bytes);
    0.5f32.encode(&mut bytes);
    0.5f32.encode(&mut bytes);
    false.encode(&mut bytes);
    false.encode(&mut bytes);
    bytes
}

#[test]
fn block_hit_direction_wraps_like_direction_stream_codec() {
    // Direction.STREAM_CODEC = ByIdMap.WRAP (Direction).
    for (wire, expected) in [(6, 0), (7, 1), (-1, 5), (-7, 5), (i32::MAX, i32::MAX.rem_euclid(6) as u8)] {
        let bytes = block_hit_bytes(wire);
        let mut input = bytes.as_slice();
        assert_eq!(BlockHitResult::decode(&mut input).unwrap().direction, expected, "direction {wire}");
        assert!(input.is_empty());
    }
}

#[test]
fn player_action_direction_uses_vanilla_unsigned_byte_modulo() {
    // ServerboundPlayerActionPacket -> Direction.from3DDataValue.
    for wire in [0, 5, 6, 7, 255] {
        let mut bytes = Vec::new();
        VarInt(0).encode(&mut bytes);
        BlockPos::ZERO.encode(&mut bytes);
        bytes.push(wire);
        VarInt(0).encode(&mut bytes);
        let mut input = bytes.as_slice();
        assert_eq!(PlayerAction::decode(&mut input).unwrap().direction, wire % 6);
        assert!(input.is_empty());
    }
}

#[test]
fn wrapped_packet_enums_normalize_out_of_range_ids() {
    for (wire, expected) in [(4, 0), (6, 2), (-1, 3)] {
        let mut bytes = Vec::new();
        VarInt(wire).encode(&mut bytes);
        assert_eq!(ChangeDifficulty::decode(&mut bytes.as_slice()).unwrap().difficulty, expected);
    }
    for (wire, expected) in [(4, 0), (-1, 0), (i32::MAX, 0)] {
        let mut bytes = Vec::new();
        VarInt(wire).encode(&mut bytes);
        assert_eq!(ChangeGameMode::decode(&mut bytes.as_slice()).unwrap().game_type, expected);
    }
    for (wire, expected) in [(6, 0), (-1, 2), (i32::MIN, 1)] {
        let information = ClientInformation {
            language: "en_us".into(),
            view_distance: 8,
            chat_visibility: wire,
            chat_colors: false,
            model_customisation: 0,
            main_hand: wire,
            text_filtering_enabled: false,
            allows_listing: false,
            particle_status: wire,
        };
        let mut bytes = Vec::new();
        information.encode(&mut bytes);
        let decoded = ClientInformation::decode(&mut bytes.as_slice()).unwrap();
        assert_eq!(decoded.chat_visibility, expected);
        assert_eq!(decoded.main_hand, 0);
        assert_eq!(decoded.particle_status, expected);
    }
}

#[test]
fn zero_default_packet_enums_normalize_out_of_range_ids() {
    for wire in [-1, 7, 99, i32::MAX] {
        let mut bytes = Vec::new();
        UseItem { hand: wire, sequence: 0, y_rot: 0.0, x_rot: 0.0 }.encode(&mut bytes);
        assert_eq!(UseItem::decode(&mut bytes.as_slice()).unwrap().hand, 0);

        let mut full = vec![0];
        VarInt(wire).encode(&mut full);
        full.extend(block_hit_bytes(0));
        VarInt(0).encode(&mut full);
        assert_eq!(UseItemOn::decode(&mut full.as_slice()).unwrap().hand, 0);

        let mut bytes = Vec::new();
        ContainerClick {
            container_id: 0,
            state_id: 0,
            slot_num: 0,
            button_num: 0,
            container_input: wire,
            changed_slots: Vec::new(),
            carried_item: HashedStack::Empty,
        }.encode(&mut bytes);
        assert_eq!(ContainerClick::decode(&mut bytes.as_slice()).unwrap().container_input, 0);

        let mut bytes = Vec::new();
        Interact {
            entity_id: 0,
            hand: wire,
            location: mc_data::math::Vec3::ZERO,
            using_secondary_action: false,
        }.encode(&mut bytes);
        assert_eq!(Interact::decode(&mut bytes.as_slice()).unwrap().hand, 0);

        let mut bytes = Vec::new();
        BlockPos::ZERO.encode(&mut bytes);
        for _ in 0..4 { bytes.push(0); }
        VarInt(wire).encode(&mut bytes);
        assert_eq!(SignUpdate::decode(&mut bytes.as_slice()).unwrap().slot, 0);

        let mut bytes = Vec::new();
        BlockPos::ZERO.encode(&mut bytes);
        VarInt(wire).encode(&mut bytes);
        bytes.push(0);
        assert_eq!(SetTestBlock::decode(&mut bytes.as_slice()).unwrap().mode, 0);

        let mut bytes = Vec::new();
        BlockPos::ZERO.encode(&mut bytes);
        VarInt(wire).encode(&mut bytes);
        assert_eq!(TestInstanceBlockAction::decode(&mut bytes.as_slice()).unwrap().action, 0);
    }
}

#[test]
fn legacy_read_enum_packets_reject_out_of_range_ids() {
    let invalid = |id| {
        let mut bytes = Vec::new();
        VarInt(id).encode(&mut bytes);
        bytes
    };
    for id in [-1, 3, i32::MAX] {
        assert!(matches!(ClientCommand::decode(&mut invalid(id).as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [-1, 8, i32::MAX] {
        let mut bytes = vec![0; 16];
        VarInt(id).encode(&mut bytes);
        assert!(matches!(ResourcePack::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
        assert!(matches!(ServerboundResourcePack::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [-1, 4, i32::MAX] {
        let mut bytes = Vec::new();
        RecipeBookChangeSettings { book_type: id, is_open: false, is_filtering: false }.encode(&mut bytes);
        assert!(matches!(RecipeBookChangeSettings::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [-1, 2, i32::MAX] {
        let mut bytes = Vec::new();
        VarInt(id).encode(&mut bytes);
        assert!(matches!(SeenAdvancements::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [-1, 10, i32::MAX] {
        let mut bytes = Vec::new();
        VarInt(id).encode(&mut bytes);
        assert!(matches!(PlayerAction::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [-1, 7, i32::MAX] {
        let mut bytes = Vec::new();
        VarInt(0).encode(&mut bytes);
        VarInt(id).encode(&mut bytes);
        assert!(matches!(PlayerCommand::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [-1, 3, i32::MAX] {
        let mut bytes = Vec::new();
        BlockPos::ZERO.encode(&mut bytes);
        bytes.push(0);
        VarInt(id).encode(&mut bytes);
        assert!(matches!(SetCommandBlock::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
    for id in [0, 4, i32::MAX] {
        let mut bytes = Vec::new();
        VarInt(777).encode(&mut bytes);
        mc_protocol::write_utf8(&mut bytes, "localhost", 255);
        bytes.extend_from_slice(&25565u16.to_be_bytes());
        VarInt(id).encode(&mut bytes);
        assert!(matches!(Intention::decode(&mut bytes.as_slice()), Err(DecodeError::InvalidEnum { .. })));
    }
}

fn structure_bytes(update_type: i32, mode: i32, mirror: i32, rotation: i32) -> Vec<u8> {
    let mut bytes = Vec::new();
    BlockPos::ZERO.encode(&mut bytes);
    VarInt(update_type).encode(&mut bytes);
    VarInt(mode).encode(&mut bytes);
    bytes.push(0); // name
    bytes.extend_from_slice(&[0; 6]); // offset + size
    VarInt(mirror).encode(&mut bytes);
    VarInt(rotation).encode(&mut bytes);
    bytes.push(0); // data
    1.0f32.encode(&mut bytes);
    VarInt(0).encode(&mut bytes); // VarLong zero
    bytes.push(0); // flags
    bytes
}

#[test]
fn structure_enums_throw_or_wrap_exactly_like_vanilla() {
    for (field, invalid) in [(0, 4), (0, -1), (1, 4), (1, -1), (2, 3), (2, -1)] {
        let mut values = [0, 0, 0, 0];
        values[field] = invalid;
        let bytes = structure_bytes(values[0], values[1], values[2], values[3]);
        let result = SetStructureBlock::decode(&mut bytes.as_slice());
        assert!(matches!(result, Err(DecodeError::InvalidEnum { .. })), "field {field}, id {invalid}: {result:?}");
    }
    for (wire, expected) in [(4, 0), (6, 2), (-1, 3)] {
        let bytes = structure_bytes(0, 0, 0, wire);
        assert_eq!(SetStructureBlock::decode(&mut bytes.as_slice()).unwrap().rotation, expected);
    }
}
