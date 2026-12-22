//! `json_to_nbt` — JsonOps→NbtOps conversion semantics.

use mc_nbt::{json_to_nbt, Tag};

fn conv(src: &str) -> Tag {
    let v: serde_json::Value = serde_json::from_str(src).unwrap();
    json_to_nbt(&v)
}

#[test]
fn number_smallest_fit() {
    assert_eq!(conv("0"), Tag::Byte(0));
    assert_eq!(conv("127"), Tag::Byte(127));
    assert_eq!(conv("128"), Tag::Short(128));
    assert_eq!(conv("32767"), Tag::Short(32767));
    assert_eq!(conv("32768"), Tag::Int(32768));
    assert_eq!(conv("2147483647"), Tag::Int(i32::MAX));
    // integral decimals collapse (BigDecimal.longValueExact)
    assert_eq!(conv("500.0"), Tag::Short(500));
    assert_eq!(conv("5e2"), Tag::Short(500));
    assert_eq!(conv("1.55e2"), Tag::Short(155));
    assert_eq!(conv("0.5"), Tag::Float(0.5)); // exact in f32
    assert_eq!(conv("0.1"), Tag::Double(0.1)); // not exact in f32
    assert_eq!(conv("1e40"), Tag::Double(1e40)); // out of i64 range
    assert_eq!(conv("1.5"), Tag::Float(1.5));
}

#[test]
fn scalars() {
    assert_eq!(conv("true"), Tag::Byte(1));
    assert_eq!(conv("false"), Tag::Byte(0));
    assert_eq!(conv("null"), Tag::End);
    assert_eq!(conv("\"x\""), Tag::String("x".into()));
}

#[test]
fn structures() {
    let Tag::Compound(c) = conv(r#"{"b":2,"a":1}"#) else { panic!() };
    assert_eq!(c.get("a"), Some(&Tag::Byte(1)));
    // key order preserved (preserve_order feature)
    let keys: Vec<&String> = c.keys().collect();
    assert_eq!(keys, ["b", "a"]);

    let Tag::List(l) = conv(r#"[1,"two",{"k":3}]"#) else { panic!() };
    assert_eq!(l.len(), 3);
    assert_eq!(l[0], Tag::Byte(1));
    assert_eq!(l[1], Tag::String("two".into()));
    assert!(matches!(l[2], Tag::Compound(_)));
}

#[test]
fn text_component_like() {
    let tag = conv(
        r#"{"text":"hello","color":"red","bold":true,"extra":[{"text":"!"}],"big":9223372036854775807}"#,
    );
    let Tag::Compound(c) = tag else { panic!() };
    assert_eq!(c.get_bool("bold"), Some(true));
    assert_eq!(c.get_long("big"), Some(i64::MAX));
}
