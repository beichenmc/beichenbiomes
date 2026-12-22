//! Binary codec round-trips: every tag type through the file form and the
//! network form, plus accounter limits and the heterogeneous-list wrapper.

use mc_nbt::{json_to_nbt, read_gzip_named, read_named, read_network, read_zlib_named,
             write_gzip_named, write_named, write_network, write_zlib_named,
             Accounter, Compound, Error, List, Tag};

fn sample() -> Compound {
    let mut root = Compound::new();
    root.put_byte("b", -5);
    root.put_short("s", 1234);
    root.put_int("i", -70000);
    root.put_long("l", i64::MAX);
    root.put_float("f", 0.5);
    root.put_double("d", -0.1);
    root.put_byte_array("ba", vec![-1, 0, 127]);
    root.put_str("str", "héllo wörld");
    root.put_int_array("ia", vec![1, -2, i32::MAX]);
    root.put_long_array("la", vec![1, i64::MIN]);
    let mut list = List::new();
    list.push(Tag::Int(1));
    list.push(Tag::Int(2));
    root.put_list("il", list);
    let mut inner = Compound::new();
    inner.put_str("deep", "v");
    inner.put_bool("flag", true);
    root.put_compound("inner", inner);
    root
}

#[test]
fn named_roundtrip_all_types() {
    let mut out = Vec::new();
    write_named("root", &sample(), &mut out).unwrap();
    assert_eq!(out[0], 10, "root id must be TAG_Compound");
    let (name, back) = read_named(&out).unwrap();
    assert_eq!(name, "root");
    assert_eq!(back, sample());
}

#[test]
fn network_roundtrip_all_types() {
    let mut out = Vec::new();
    write_network(&Tag::Compound(sample()), &mut out).unwrap();
    let mut slice = out.as_slice();
    let back = read_network(&mut slice).unwrap();
    assert!(slice.is_empty());
    assert_eq!(back, Tag::Compound(sample()));
}

#[test]
fn network_end_tag() {
    // vanilla: null NBT on the wire is a lone 0 byte
    let mut out = Vec::new();
    write_network(&Tag::End, &mut out).unwrap();
    assert_eq!(out, vec![0]);
    let mut slice = out.as_slice();
    assert_eq!(read_network(&mut slice).unwrap(), Tag::End);
}

#[test]
fn named_form_writes_empty_name_for_vanilla_parity() {
    let mut c = Compound::new();
    c.put_int("x", 1);
    let mut out = Vec::new();
    write_named("", &c, &mut out).unwrap();
    assert_eq!(out[..3], [10, 0, 0]); // compound id + empty u16 name
}

#[test]
fn noncompound_root_rejected() {
    // file root id 3 (Int) with empty name + payload 5:
    // read_named must reject with RootNotCompound (vanilla: "Root tag must
    // be a named compound tag").
    let raw = [3u8, 0, 0, 0, 0, 0, 5];
    assert!(matches!(read_named(&raw), Err(Error::RootNotCompound)));
}

#[test]
fn heterogeneous_list_wrapper_encoding() {
    // Vanilla writes mixed-id lists as element-type 10 with {"":v} wrappers
    // (ListTag.wrapIfNeeded); readers must unwrap (tryUnwrap).
    let mut list = List::new();
    list.push(Tag::Int(1));
    list.push(Tag::String("two".into()));
    let tag = Tag::List(list);
    let mut out = Vec::new();
    write_network(&tag, &mut out).unwrap();
    assert_eq!(out[1], 10, "heterogeneous list must declare element type COMPOUND");
    let mut slice = out.as_slice();
    assert_eq!(read_network(&mut slice).unwrap(), tag);
}

#[test]
fn compound_list_passthrough() {
    let mut inner = Compound::new();
    inner.put_int("a", 1);
    let list = List(vec![Tag::Compound(inner), Tag::Compound(Compound::new())]);
    let tag = Tag::List(list);
    let mut out = Vec::new();
    write_network(&tag, &mut out).unwrap();
    let mut slice = out.as_slice();
    assert_eq!(read_network(&mut slice).unwrap(), tag);
}

#[test]
fn depth_limit_enforced() {
    // Same code path as the 512-deep vanilla cap, but with a small custom
    // max-depth so the test needs no deep Rust recursion (debug builds have
    // small test-thread stacks). 20 nested one-element lists vs max depth 8.
    let mut cur = vec![10u8, 0, 0, 0, 1, 0]; // innermost payload: list<compound>[{}]
    for _ in 0..20 {
        let mut next = vec![9u8, 0, 0, 0, 1];
        next.extend_from_slice(&cur);
        cur = next;
    }
    let mut full = vec![9u8]; // outer network tag id
    full.extend_from_slice(&cur);
    let mut slice = full.as_slice();
    let mut acc = Accounter::with_depth(Accounter::DEFAULT_QUOTA, 8);
    assert!(matches!(
        mc_nbt::read_network_limited(&mut slice, &mut acc),
        Err(Error::DepthExceeded(8))
    ));
}

#[test]
fn quota_enforced() {
    let mut big = Compound::new();
    big.put_byte_array("fat", vec![0; 100_000]);
    let mut out = Vec::new();
    write_network(&Tag::Compound(big), &mut out).unwrap();
    let mut acc = Accounter::new(1_000);
    let mut slice = out.as_slice();
    assert!(matches!(
        mc_nbt::read_network_limited(&mut slice, &mut acc),
        Err(Error::QuotaExceeded { .. })
    ));
}

#[test]
fn negative_lengths_rejected() {
    // list: outer id 9, element id 3, count -1
    let bad = [9u8, 3, 0xFF, 0xFF, 0xFF, 0xFF];
    let mut slice = bad.as_slice();
    assert!(matches!(
        read_network(&mut slice),
        Err(Error::NegativeListLength(-1))
    ));
    // byte array with count -1
    let bad = [7u8, 0xFF, 0xFF, 0xFF, 0xFF];
    let mut slice = bad.as_slice();
    assert!(matches!(
        read_network(&mut slice),
        Err(Error::NegativeArrayLength(-1))
    ));
}

#[test]
fn invalid_type_id_rejected() {
    let bad = [13u8, 0];
    let mut slice = bad.as_slice();
    assert!(matches!(
        read_network(&mut slice),
        Err(Error::InvalidTagId(13))
    ));
}

#[test]
fn gzip_zlib_roundtrip() {
    let c = sample();
    let gz_bytes = write_gzip_named("gz", &c).unwrap();
    let (gz_name, gz_back) = read_gzip_named(&gz_bytes).unwrap();
    assert_eq!(gz_name, "gz");
    assert_eq!(gz_back, c);
    let zl_bytes = write_zlib_named("zl", &c).unwrap();
    let (zl_name, zl_back) = read_zlib_named(&zl_bytes).unwrap();
    assert_eq!(zl_name, "zl");
    assert_eq!(zl_back, c);
}

#[test]
fn level_dat_from_oracle_world() {
    // Real vanilla-produced file: gzip named root.
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.vanilla/oracle/world/level.dat"
    );
    let Ok(bytes) = std::fs::read(path) else {
        eprintln!("skipping: {path} missing");
        return;
    };
    let (_name, root) = read_gzip_named(&bytes).expect("level.dat must decode");
    // Vanilla level.dat: {Data: {…}, DataVersion, …} — root is a compound with Data.
    let data = root.get_compound("Data").expect("level.dat must contain Data compound");
    assert!(data.get_int("DataVersion").is_some() || root.get_int("DataVersion").is_some());
    // re-encode → re-decode must be stable
    let mut out = Vec::new();
    write_named("", &root, &mut out).unwrap();
    let (_n2, root2) = read_named(&out).unwrap();
    assert_eq!(root, root2);
}

#[test]
fn json_conversion_smoke() {
    let v: serde_json::Value =
        serde_json::from_str(r#"{"text":"hi","extra":[{"a":1},2.5,true,null]}"#).unwrap();
    let tag = json_to_nbt(&v);
    let Tag::Compound(c) = tag else { panic!("object must be compound") };
    assert_eq!(c.get_str("text"), Some("hi"));
    let l = c.get_list("extra").unwrap();
    assert!(matches!(l[0], Tag::Compound(_)));
    assert_eq!(l[1], Tag::Float(2.5)); // 2.5 exactly representable in f32
    assert_eq!(l[2], Tag::Byte(1));
    assert_eq!(l[3], Tag::End);
}

#[test]
fn array_bulk_encode_decode_roundtrip() {
    use mc_nbt::Cursor;

    let mut c = Compound::new();
    c.put_byte_array("empty_b", vec![]);
    c.put_int_array("empty_i", vec![]);
    c.put_long_array("empty_l", vec![]);
    let bs: Vec<i8> = (-128..=127).collect();
    let is: Vec<i32> = (0..37).map(|k| (k * 0x1234_567) ^ i32::MIN).collect();
    let ls: Vec<i64> = (0..129).map(|k| (k as i64).wrapping_mul(0x0123_4567_89AB_CDEF_i64)).collect();
    c.put_byte_array("bs", bs.clone());
    c.put_int_array("is", is.clone());
    c.put_long_array("ls", ls.clone());

    let mut out = Vec::new();
    write_named("", &c, &mut out).unwrap();
    let (_name, back) = read_named(&out).unwrap();
    assert_eq!(back, c);

    // Also verify Cursor bulk array decoders.
    let mut cur = Cursor::new(&out);
    cur.begin_root().unwrap();
    while let Some((id, key)) = cur.next_key().unwrap() {
        match (key, id) {
            (b"empty_b", 7) => assert!(cur.byte_array().unwrap().is_empty()),
            (b"empty_i", 11) => assert!(cur.int_array().unwrap().is_empty()),
            (b"empty_l", 12) => assert!(cur.long_array().unwrap().is_empty()),
            (b"bs", 7) => {
                let raw = cur.byte_array().unwrap();
                let got: Vec<i8> = raw.iter().map(|&b| b as i8).collect();
                assert_eq!(got, bs);
            }
            (b"is", 11) => assert_eq!(cur.int_array().unwrap(), is),
            (b"ls", 12) => assert_eq!(cur.long_array().unwrap(), ls),
            _ => cur.skip(id).unwrap(),
        }
    }
    cur.compound_end();
}
