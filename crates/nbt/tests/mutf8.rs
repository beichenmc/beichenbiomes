//! MUTF-8 edge cases: NUL as C0 80, surrogate pairs, length limits.

use mc_nbt::mutf8;
use mc_nbt::{read_named, write_named, Compound};

#[test]
fn nul_encodes_as_c0_80() {
    let mut c = Compound::new();
    c.put_str("k", "a\u{0}b");
    let mut out = Vec::new();
    write_named("", &c, &mut out).unwrap();
    // find the C0 80 sequence in the payload
    let pos = out.windows(2).position(|w| w == [0xC0, 0x80]).expect("NUL must encode as C0 80");
    assert!(pos > 0);
    let (_n, back) = read_named(&out).unwrap();
    assert_eq!(back.get_str("k"), Some("a\u{0}b"));
}

#[test]
fn supplementary_chars_roundtrip() {
    // U+1F600 emoji → surrogate pair D83D DE00 → 6 bytes in MUTF-8.
    let mut c = Compound::new();
    c.put_str("emo", "\u{1F600}");
    let mut out = Vec::new();
    write_named("", &c, &mut out).unwrap();
    let (_n, back) = read_named(&out).unwrap();
    assert_eq!(back.get_str("emo"), Some("\u{1F600}"));
    // encoded length: ED A0 BD ED B8 80
    assert!(out.windows(6).any(|w| w == [0xED, 0xA0, 0xBD, 0xED, 0xB8, 0x80]));
}

#[test]
fn ascii_fast_path_and_bmp() {
    for s in ["", "hello", "héllo", "日本語", "€uro"] {
        let mut c = Compound::new();
        c.put_str("s", s);
        let mut out = Vec::new();
        write_named("", &c, &mut out).unwrap();
        let (_n, back) = read_named(&out).unwrap();
        assert_eq!(back.get_str("s"), Some(s), "round-trip {s:?}");
    }
}

#[test]
fn mutf8_decode_rejects_raw_nul_and_bad_cont() {
    assert!(mutf8::decode(&[0x00]).is_err());
    assert!(mutf8::decode(&[0xC0, 0x20]).is_err()); // bad continuation
    assert!(mutf8::decode(&[0x80]).is_err()); // lone continuation
    assert!(mutf8::decode(&[0xF0, 0x80, 0x80, 0x80]).is_err()); // 4-byte form rejected
    assert!(mutf8::decode(&[0xE0, 0x80]).is_err()); // truncated 3-byte
    // C0 80 → NUL is legal on read
    assert_eq!(mutf8::decode(&[0xC0, 0x80]).unwrap(), "\u{0}");
}

#[test]
fn overlong_string_rejected() {
    // 65536 encoded bytes > u16 limit → writeUTF fails (UTFDataFormatException)
    let long = "x".repeat(70_000);
    assert_eq!(mutf8::encoded_len(&long), None);
    let mut c = Compound::new();
    c.put_str("big", &long);
    let mut out = Vec::new();
    assert!(write_named("", &c, &mut out).is_err());
}

#[test]
fn lone_surrogate_decodes_to_replacement() {
    // Java StringTag with a lone surrogate: ED A0 80 = U+D800.
    // Rust can't hold lone surrogates; we map to U+FFFD (documented lossy edge).
    let mut bytes = vec![10u8]; // compound root
    bytes.extend_from_slice(&[0, 0]); // empty name
    bytes.push(8); // TAG_String
    bytes.extend_from_slice(&[0, 1]); // name "s"
    bytes.extend_from_slice(b"s");
    bytes.extend_from_slice(&[0, 3, 0xED, 0xA0, 0x80]); // value: lone surrogate
    bytes.push(0); // end
    let (_n, c) = read_named(&bytes).unwrap();
    assert_eq!(c.get_str("s"), Some("\u{FFFD}"));
}

#[test]
fn plain_mutf8_fast_path_matches_slow_paths() {
    for s in ["", "xPos", "北辰", "a\u{0}b", "\u{1F600}abc\u{0}北"] {
        let mut via_write_utf = Vec::new();
        mutf8::write_utf(&mut via_write_utf, s).unwrap();
        let len = mutf8::encoded_len(s).unwrap();
        assert_eq!(via_write_utf.len(), 2 + len);
        assert_eq!(u16::from_be_bytes([via_write_utf[0], via_write_utf[1]]) as usize, len);
        let mut via_encode_into = Vec::new();
        mutf8::encode_into(s, &mut via_encode_into);
        assert_eq!(&via_write_utf[2..], &via_encode_into[..]);
        assert_eq!(mutf8::decode(&via_encode_into).unwrap(), s);
    }
    // Overlong BMP string: UTF-8 bytes > 65535 while UTF-16 units < 65535.
    let overlong_bmp = "北".repeat(22_000);
    assert_eq!(mutf8::encoded_len(&overlong_bmp), None);
    let mut out = Vec::new();
    let err = mutf8::write_utf(&mut out, &overlong_bmp).unwrap_err();
    assert!(matches!(err, mc_nbt::Error::StringTooLong { utf16_len: 22_000 }));
}
