//! Unknown ids are decoder faults in every pre-play state, as in vanilla's IdDispatchCodec.
use mc_protocol::DecodeError;
use mc_protocol::packets::{
    configuration::ServerboundConfiguration, handshake::ServerboundHandshake,
    login::ServerboundLogin, status::ServerboundStatus,
};

#[test]
fn unknown_pre_play_packet_ids_are_decode_errors() {
    assert!(matches!(
        ServerboundStatus::decode(127, &[]),
        Err(DecodeError::UnknownPacket(127, "status"))
    ));
    assert!(matches!(
        ServerboundHandshake::decode(127, &[]),
        Err(DecodeError::UnknownPacket(127, "handshake"))
    ));
    assert!(matches!(
        ServerboundLogin::decode(127, &[]),
        Err(DecodeError::UnknownPacket(127, "login"))
    ));
    assert!(matches!(
        ServerboundConfiguration::decode(127, &[]),
        Err(DecodeError::UnknownPacket(127, "configuration"))
    ));
}
