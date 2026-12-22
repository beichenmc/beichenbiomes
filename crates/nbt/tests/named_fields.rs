use mc_nbt::binary::read_named_fields;
use mc_nbt::{read_named, write_named, Accounter, Compound, Error, List, Tag};

#[test]
fn projection_matches_dom_and_only_selects_root_fields() {
    let mut root = Compound::new();
    root.put_int("DataVersion", 5023);
    let mut section = Compound::new();
    section.put_int("DataVersion", -1);
    section.put_str("blending_data", "not a root field");
    section.put_byte_array("SkyLight", vec![0; 2048]);
    section.put_long_array("Heightmaps", vec![42; 37]);
    section.insert("ints", Tag::IntArray(vec![3; 128]));
    section.insert("list", Tag::List(List(vec![Tag::Float(1.0), Tag::Float(-2.0)])));
    section.put_str("𐐀", "modified\0UTF-8");
    root.insert("sections", Tag::List(List(vec![Tag::Compound(section)])));
    root.put_str("ὄνομα", "name");
    let mut bytes = Vec::new();
    write_named("世界", &root, &mut bytes).unwrap();
    // Append a duplicate root key: last value wins, as with read_named.
    bytes.pop();
    bytes.extend_from_slice(b"\x03\x00\x0bDataVersion\x00\x00\x00\x2a\x00");
    let (_, dom) = read_named(&bytes).unwrap();
    let keys = ["blending_data", "DataVersion", "ὄνομα"];
    assert_eq!(read_named_fields(&bytes, keys).unwrap(), keys.map(|k| dom.get(k).cloned()));
    assert_eq!(dom.get_int("DataVersion"), Some(42));
    for i in 0..bytes.len() {
        assert!(read_named_fields(&bytes[..i], keys).is_err(), "accepted truncated data at {i}");
    }
}

#[test]
fn invalid_skipped_payloads_are_errors() {
    let cases: &[&[u8]] = &[
        b"\x0a\x00\x00\x07\x00\x01a\xff\xff\xff\xff\x00", // negative array size
        b"\x0a\x00\x00\x09\x00\x01a\x01\xff\xff\xff\xff\x00", // negative list size
        b"\x0a\x00\x00\x09\x00\x01a\x00\x00\x00\x00\x01\x00", // missing list type
        b"\x0a\x00\x00\x09\x00\x01a\x0d\x00\x00\x00\x01\x00", // invalid list type
        b"\x0a\x00\x00\x0c\x00\x01a\x7f\xff\xff\xff\x00", // oversized array
        b"\x0a\x00\x00\x0a\x00\x01a\x08\x00\x01b\x00\x01\xc3\x00\x00", // malformed nested MUTF-8
    ];
    for &bytes in cases {
        assert!(read_named(bytes).is_err());
        assert!(read_named_fields(bytes, ["DataVersion"]).is_err());
    }
    let mut nested = vec![10, 0, 0];
    for _ in 0..Accounter::MAX_DEPTH {
        nested.extend_from_slice(&[10, 0, 0]);
    }
    nested.resize(nested.len() + Accounter::MAX_DEPTH as usize + 1, 0);
    assert!(matches!(read_named_fields(&nested, ["DataVersion"]), Err(Error::DepthExceeded(_))));
}
