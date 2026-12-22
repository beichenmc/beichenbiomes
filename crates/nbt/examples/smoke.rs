//! Smoke run: `cargo run -p mc-nbt --example smoke` exercises every codec path
//! end-to-end (mirrors the unit tests, runnable without `cargo test`).

use mc_nbt::snbt;
use mc_nbt::{
    json_to_nbt, read_gzip_named, read_named, read_network, write_named, write_network, Accounter,
    Compound, Error, List, Tag,
};

fn check(name: &str, cond: bool) {
    if cond {
        println!("  ok  {name}");
    } else {
        panic!("FAIL {name}");
    }
}

fn main() {
    // ---- binary: named + network round-trips for every tag type ----
    let mut root = Compound::new();
    root.put_byte("b", -5);
    root.put_short("s", 1234);
    root.put_int("i", -70000);
    root.put_long("l", i64::MAX);
    root.put_float("f", 0.5);
    root.put_double("d", -0.1);
    root.put_byte_array("ba", vec![-1, 0, 127]);
    root.put_str("str", "héllo\u{0}\u{1F600}");
    root.put_int_array("ia", vec![1, -2, i32::MAX]);
    root.put_long_array("la", vec![1, i64::MIN]);
    let mut l = List::new();
    l.push(Tag::Int(1));
    l.push(Tag::Int(2));
    root.put_list("il", l);
    let mut inner = Compound::new();
    inner.put_str("deep", "v");
    root.put_compound("inner", inner);

    let mut out = Vec::new();
    write_named("root", &root, &mut out).unwrap();
    let (n, back) = read_named(&out).unwrap();
    check("named roundtrip", n == "root" && back == root);

    let mut out = Vec::new();
    write_network(&Tag::Compound(root.clone()), &mut out).unwrap();
    let mut sl = out.as_slice();
    check("network roundtrip", read_network(&mut sl).unwrap() == Tag::Compound(root.clone()));
    check("network consumed all", sl.is_empty());

    // heterogeneous list wrapper
    let mixed = Tag::List(List(vec![Tag::Int(1), Tag::String("x".into())]));
    let mut out = Vec::new();
    write_network(&mixed, &mut out).unwrap();
    // depth cap (small custom max-depth exercises the same code path as the
    // vanilla 512 cap without deep recursion)
    let mut cur = vec![10u8, 0, 0, 0, 1, 0];
    for _ in 0..20 {
        let mut next = vec![9u8, 0, 0, 0, 1];
        next.extend_from_slice(&cur);
        cur = next;
    }
    let mut full = vec![9u8];
    full.extend_from_slice(&cur);
    let mut sl = full.as_slice();
    let mut acc = Accounter::with_depth(Accounter::DEFAULT_QUOTA, 8);
    check(
        "depth cap enforced",
        matches!(
            mc_nbt::read_network_limited(&mut sl, &mut acc),
            Err(Error::DepthExceeded(8))
        ),
    );
    let mut acc = Accounter::new(1000);
    let mut fat = Compound::new();
    fat.put_byte_array("x", vec![0; 10_000]);
    let mut out = Vec::new();
    write_network(&Tag::Compound(fat), &mut out).unwrap();
    let mut sl = out.as_slice();
    check(
        "quota enforced",
        matches!(mc_nbt::read_network_limited(&mut sl, &mut acc), Err(Error::QuotaExceeded { .. })),
    );

    // ---- SNBT ----
    check("snbt int suffixes", snbt::parse("5b") == Ok(Tag::Byte(5)) && snbt::parse("5l") == Ok(Tag::Long(5)));
    check("snbt hex greed", snbt::parse("0xFFb") == Ok(Tag::Int(4091))); // b is a hex digit
    check("snbt 0b quirk", snbt::parse("0b") == Ok(Tag::Byte(0)));
    check("snbt 05 err", snbt::parse("05").is_err());
    check("snbt float", snbt::parse("1.5f") == Ok(Tag::Float(1.5)));
    check("snbt exp", snbt::parse("1e3") == Ok(Tag::Double(1000.0)));
    check("snbt inf err", snbt::parse("1e400").is_err());
    check("snbt bool", snbt::parse("TRUE") == Ok(Tag::Byte(1)));
    check("snbt compound", {
        let c = snbt::parse_compound("{a:1,b:'x',c:[I;1,2]}").unwrap();
        c.get_int("a") == Some(1) && c.get_str("b") == Some("x")
    });
    check("snbt escapes", snbt::parse(r"'\u00e9\n'") == Ok(Tag::String("é\n".into())));
    check("snbt array range", snbt::parse("[B;300]").is_err());
    check("snbt uuid", snbt::parse(r#"uuid("00000000-0000-0000-0000-000000000001")"#) == Ok(Tag::IntArray(vec![0, 0, 0, 1])));
    check("snbt roundtrip", {
        let s = snbt::to_snbt(&Tag::Compound(root.clone()));
        snbt::parse_compound(&s).unwrap() == root
    });
    check("snbt java float fmt", snbt::to_snbt(&Tag::Double(1.0e7)) == "1.0E7d" && snbt::to_snbt(&Tag::Double(0.001)) == "0.001d");

    // ---- json ----
    let v: serde_json::Value = serde_json::from_str(r#"{"n":127,"big":2147483648,"f":0.5,"g":0.1,"e":5e2,"a":[1,"x"]}"#).unwrap();
    let Tag::Compound(c) = json_to_nbt(&v) else { panic!() };
    check("json smallest-fit byte", c.get("n") == Some(&Tag::Byte(127)));
    check("json long", c.get("big") == Some(&Tag::Long(2147483648)));
    check("json float-exact", c.get("f") == Some(&Tag::Float(0.5)));
    check("json double", c.get("g") == Some(&Tag::Double(0.1)));
    check("json exp-int", c.get("e") == Some(&Tag::Short(500)));
    check("json hetero list", c.get_list("a").unwrap().len() == 2);

    // ---- real vanilla file ----
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.vanilla/oracle/world/level.dat");
    match std::fs::read(path) {
        Ok(bytes) => {
            let (name, dat) = read_gzip_named(&bytes).expect("level.dat decode");
            println!("  ok  level.dat decoded: root name {:?}, {} keys", name, dat.len());
            let mut out = Vec::new();
            write_named("", &dat, &mut out).unwrap();
            let (_n, dat2) = read_named(&out).unwrap();
            check("level.dat re-encode identical", dat == dat2);
        }
        Err(_) => println!("  --  level.dat not found (skipped): {path}"),
    }

    println!("all smoke checks passed");
}
