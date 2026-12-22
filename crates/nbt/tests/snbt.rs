//! SNBT parser/formatter behavior vs the vanilla 26.1 grammar.

use mc_nbt::snbt::{parse, parse_compound, to_snbt};
use mc_nbt::{Compound, List, Tag};

#[test]
fn typed_numbers() {
    assert_eq!(parse("5b"), Ok(Tag::Byte(5)));
    assert_eq!(parse("5s"), Ok(Tag::Short(5)));
    assert_eq!(parse("5"), Ok(Tag::Int(5)));
    assert_eq!(parse("5i"), Ok(Tag::Int(5)));
    assert_eq!(parse("5l"), Ok(Tag::Long(5)));
    assert_eq!(parse("5L"), Ok(Tag::Long(5)));
    assert_eq!(parse("-12b"), Ok(Tag::Byte(-12)));
    assert_eq!(parse("+7"), Ok(Tag::Int(7)));
    // signed suffix marker
    assert_eq!(parse("5sb"), Ok(Tag::Byte(5)));
    // unsigned suffix marker / hex & binary wrap
    // NOTE: hex runs are greedy, so `0xFFb` lexes `FFb` as hex digits (b is a
    // hex digit!) → 0xFFB = 4091. A byte element must be written `0xFF` + sep.
    assert_eq!(parse("0xFFb"), Ok(Tag::Int(4091)));
    assert_eq!(parse("255ub"), Ok(Tag::Byte(-1))); // unsigned byte 255 wraps
    assert_eq!(parse("0xFFFFFFFF"), Ok(Tag::Int(-1))); // unsigned int wrap
    assert_eq!(parse("0xFFFFFFFFFFFFFFFFl"), Ok(Tag::Long(-1)));
    assert_eq!(parse("255ub"), Ok(Tag::Byte(-1)));
    assert_eq!(parse("65535us"), Ok(Tag::Short(-1)));
}

#[test]
fn number_errors_and_quirks() {
    assert!(parse("255b").is_err()); // decimal byte overflow
    assert!(parse("-0x10").is_err()); // unsigned hex + minus → error
    assert!(parse("05").is_err()); // leading zero
    assert!(parse("0x").is_err()); // cut: hex required
    assert_eq!(parse("0b"), Ok(Tag::Byte(0))); // binary fallback quirk
    assert!(parse("0b2").is_err()); // "0b" → Byte(0), trailing '2'
    assert!(parse("99999999999999999999").is_err()); // i64 overflow
    assert!(parse("18446744073709551615ul").is_err() == false); // u64 max wraps to -1
    assert_eq!(parse("18446744073709551615ul"), Ok(Tag::Long(-1)));
    assert!(parse("1_").is_err() || parse("[1_]").is_err()); // trailing underscore
    assert_eq!(parse("1__2"), Ok(Tag::Int(12))); // underscores stripped
}

#[test]
fn floats() {
    assert_eq!(parse("1.5"), Ok(Tag::Double(1.5)));
    assert_eq!(parse("1.5f"), Ok(Tag::Float(1.5)));
    assert_eq!(parse("1.5d"), Ok(Tag::Double(1.5)));
    assert_eq!(parse("5f"), Ok(Tag::Float(5.0)));
    assert_eq!(parse("5d"), Ok(Tag::Double(5.0)));
    assert_eq!(parse(".5"), Ok(Tag::Double(0.5)));
    assert_eq!(parse("5."), Ok(Tag::Double(5.0)));
    assert_eq!(parse("1e3"), Ok(Tag::Double(1000.0)));
    assert_eq!(parse("1.e3"), Ok(Tag::Double(1000.0)));
    assert_eq!(parse("1e-3"), Ok(Tag::Double(0.001)));
    assert_eq!(parse("-2.5e2f"), Ok(Tag::Float(-250.0)));
    assert!(parse("1e400").is_err()); // overflow → Infinity rejected
    assert!(parse(".e3").is_err()); // '.' requires digits
    // whitespace between number parts (packrat terminals skip ws)
    assert_eq!(parse("5 e3"), Ok(Tag::Double(5000.0)));
}

#[test]
fn strings_and_escapes() {
    assert_eq!(parse("'hi'"), Ok(Tag::String("hi".into())));
    assert_eq!(parse("\"hi\""), Ok(Tag::String("hi".into())));
    assert_eq!(parse("'a\\nb'"), Ok(Tag::String("a\nb".into())));
    assert_eq!(parse(r"'\x41'"), Ok(Tag::String("A".into())));
    assert_eq!(parse(r"'\u00e9'"), Ok(Tag::String("é".into())));
    assert_eq!(parse(r"'\U0001F600'"), Ok(Tag::String("\u{1F600}".into())));
    assert_eq!(parse("\"it's\""), Ok(Tag::String("it's".into())));
    assert_eq!(parse("'say \"hi\"'"), Ok(Tag::String("say \"hi\"".into())));
    assert_eq!(parse("hello"), Ok(Tag::String("hello".into())));
    assert_eq!(parse("a.b-c_d+e"), Ok(Tag::String("a.b-c_d+e".into())));
    // case-insensitive booleans → bytes
    assert_eq!(parse("true"), Ok(Tag::Byte(1)));
    assert_eq!(parse("FALSE"), Ok(Tag::Byte(0)));
    assert_eq!(parse("true_ish"), Ok(Tag::String("true_ish".into())));
}

#[test]
fn containers() {
    let tag = parse("{a:1, b:'two', c:[1b,2b]}").unwrap();
    let c = tag.as_compound().unwrap();
    assert_eq!(c.get_int("a"), Some(1));
    assert_eq!(c.get_str("b"), Some("two"));
    assert_eq!(c.get_list("c").unwrap().len(), 2);
    // trailing commas legal
    assert!(parse("{a:1,}").is_ok());
    assert!(parse("[1,2,]").is_ok());
    // duplicate keys: last wins
    let c = parse("{a:1,a:2}").unwrap().as_compound().unwrap().clone();
    assert_eq!(c.get_int("a"), Some(2));
    // empty key rejected
    assert!(parse("{\"\":1}").is_err());
    // heterogeneous list
    let l = parse("[1,'two',3.0]").unwrap();
    assert_eq!(l.as_list().unwrap().len(), 3);
}

#[test]
fn arrays() {
    assert_eq!(parse("[B;1,2]"), Ok(Tag::ByteArray(vec![1, 2])));
    assert_eq!(parse("[B;]"), Ok(Tag::ByteArray(vec![])));
    assert_eq!(parse("[I;1,0xFF,-5]"), Ok(Tag::IntArray(vec![1, 255, -5])));
    assert_eq!(parse("[L;5l,10]"), Ok(Tag::LongArray(vec![5, 10])));
    assert_eq!(parse("[I;1b,2s]"), Ok(Tag::IntArray(vec![1, 2])));
    assert!(parse("[B;300]").is_err()); // parsed AS byte → overflow error
    assert!(parse("[I;1l]").is_err()); // long not allowed in int array
    assert!(parse("[B;1s]").is_err()); // short not allowed in byte array
    // lowercase prefix is a plain compound-key-less list-shape error: "[b;]"
    // parses 'b' as a list element, then chokes on ';'
    assert!(parse("[b;]").is_err());
    // [B] without ';' → list ["B"]
    assert_eq!(parse("[B]"), Ok(Tag::List(List(vec![Tag::String("B".into())]))));
}

#[test]
fn builtins() {
    assert_eq!(parse("bool(1)"), Ok(Tag::Byte(1)));
    assert_eq!(parse("bool(0)"), Ok(Tag::Byte(0)));
    assert_eq!(parse("bool(0.5)"), Ok(Tag::Byte(1)));
    assert!(parse("bool('x')").is_err());
    let tag = parse(r#"uuid("00000000-0000-0000-0000-000000000001")"#).unwrap();
    assert_eq!(tag, Tag::IntArray(vec![0, 0, 0, 1]));
    assert!(parse("foo(1)").is_err()); // unknown builtin
}

#[test]
fn snbt_roundtrip() {
    let mut c = Compound::new();
    c.put_str("text", "héllo \"quoted\" \u{1F600}");
    c.put_int("n", -42);
    let mut inner = Compound::new();
    inner.put_long_array("blocks", vec![1, 2, 3]);
    inner.put_bool("ok", true);
    c.put_compound("inner", inner);
    let s = to_snbt(&Tag::Compound(c.clone()));
    let back = parse_compound(&s).unwrap();
    assert_eq!(back, c);
}

#[test]
fn formatter_matches_vanilla() {
    assert_eq!(to_snbt(&Tag::Byte(1)), "1b");
    assert_eq!(to_snbt(&Tag::Short(2)), "2s");
    assert_eq!(to_snbt(&Tag::Int(3)), "3");
    assert_eq!(to_snbt(&Tag::Long(4)), "4L");
    assert_eq!(to_snbt(&Tag::Float(0.1)), "0.1f");
    assert_eq!(to_snbt(&Tag::Double(0.1)), "0.1d");
    assert_eq!(to_snbt(&Tag::Double(1.0)), "1.0d");
    assert_eq!(to_snbt(&Tag::Double(1.0e7)), "1.0E7d");
    assert_eq!(to_snbt(&Tag::Double(1.0e-4)), "1.0E-4d");
    assert_eq!(to_snbt(&Tag::String("hi".into())), "\"hi\"");
    assert_eq!(to_snbt(&Tag::IntArray(vec![1, 2])), "[I;1,2]");
    assert_eq!(to_snbt(&Tag::End), "END");
    // compound keys sorted; reserved words quoted
    let mut c = Compound::new();
    c.put_int("z", 1);
    c.put_int("a", 2);
    assert_eq!(to_snbt(&Tag::Compound(c)), "{a:2,z:1}");
    let mut c2 = Compound::new();
    c2.put_int("true", 1);
    c2.put_int("with space", 2);
    assert_eq!(to_snbt(&Tag::Compound(c2)), "{\"true\":1,\"with space\":2}");
}
