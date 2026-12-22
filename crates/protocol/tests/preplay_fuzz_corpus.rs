//! Deterministic fuzz-seed replay & mutation smoke test for pre-play decoders.
//! Runs under plain `cargo test` (stable toolchain) so regressions in pre-play
//! packet decoders are caught in CI without requiring nightly `cargo-fuzz`.

use bytes::BytesMut;
use mc_protocol::packets::{configuration, handshake, login, status};
use mc_protocol::{Decode, FrameDecoder, VarInt};

fn exercise_pre_play(data: &[u8]) {
    if let Some((&sel, rest)) = data.split_first() {
        let state = sel & 0x03;
        let id = i32::from((sel >> 2) & 0x0f);
        match state {
            0 => {
                let _ = handshake::ServerboundHandshake::decode(id, rest);
            }
            1 => {
                let _ = status::ServerboundStatus::decode(id, rest);
            }
            2 => {
                let _ = login::ServerboundLogin::decode(id, rest);
            }
            _ => {
                let _ = configuration::ServerboundConfiguration::decode(id, rest);
            }
        }
    }

    let mut r = data;
    if let Ok(id) = VarInt::decode(&mut r) {
        let _ = handshake::ServerboundHandshake::decode(id.0, r);
        let _ = status::ServerboundStatus::decode(id.0, r);
        let _ = login::ServerboundLogin::decode(id.0, r);
        let _ = configuration::ServerboundConfiguration::decode(id.0, r);
    }

    let mut dec = FrameDecoder::new();
    dec.set_max_frame_length(64 * 1024);
    let mut buf = BytesMut::from(data);
    let _ = dec.decode(&mut buf);
}

#[test]
fn pre_play_decoders_survive_adversarial_byte_corpus() {
    // Deterministic xorshift64* stream covering lengths 0..=256 and edge byte patterns.
    let mut state: u64 = 0xB31C_4E4E_F022_0001;
    let mut next_u8 = || -> u8 {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8
    };

    let fixed: &[&[u8]] = &[
        b"",
        b"\x00",
        b"\xff\xff\xff\xff\x7f",
        b"\x80\x80\x80\x80\x80\x80",
        b"\x00\xff\xff\xff\xff\x0f\xff\xff",
        b"\x02\x00\xff\xff\xff\x7f",
        b"\x03\x02\x01\x00\xff\xff\x7f",
    ];
    for input in fixed {
        exercise_pre_play(input);
    }

    for len in 0..=256 {
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            *b = next_u8();
        }
        exercise_pre_play(&buf);
    }
}
