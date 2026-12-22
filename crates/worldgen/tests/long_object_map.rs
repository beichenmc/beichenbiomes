//! `LongObjectMap` reproduces fastutil 8.5.18's `Long2ObjectOpenHashMap` iteration order.
//!
//! The fixture is produced by the real jar (`tools/worldgen-probe/blending/fastutil/gen_fixture.py`):
//! each line is the keys in put order, then the order `forEach` visits them.

use mc_worldgen::long_object_map::LongObjectMap;

const FIXTURE: &str = include_str!("fixtures/fastutil-long-order.txt");

#[test]
fn for_each_order_matches_fastutil_8_5_18() {
    let mut cases = 0;
    for line in FIXTURE.lines().filter(|l| !l.trim().is_empty()) {
        let (keys_text, order_text) = line.split_once(" | ").expect("case separator");
        let keys: Vec<i64> = keys_text.split_whitespace().map(|k| k.parse().unwrap()).collect();
        let want: Vec<i64> = order_text.split_whitespace().map(|k| k.parse().unwrap()).collect();

        let mut map = LongObjectMap::new();
        for (i, &k) in keys.iter().enumerate() {
            map.put(k, i);
        }
        let mut got = Vec::with_capacity(want.len());
        map.for_each(|k, _| got.push(k));
        assert_eq!(got, want, "case {cases}: keys {keys:?}");
        let distinct: std::collections::HashSet<i64> = keys.iter().copied().collect();
        assert_eq!(map.len(), distinct.len(), "put replaces duplicate keys");
        cases += 1;
    }
    assert_eq!(cases, 60, "fixture has 60 cases");
}

#[test]
fn put_replaces_and_get_finds_keys() {
    let mut map = LongObjectMap::new();
    for k in [0i64, -1, 1 << 40, -(1 << 40)] {
        map.put(k, k);
    }
    map.put(-1, 7);
    assert_eq!(map.len(), 4);
    assert_eq!(map.get(-1), Some(&7));
    assert_eq!(map.get(0), Some(&0));
    assert_eq!(map.get(2), None);
}

const SET_FIXTURE: &str = include_str!("fixtures/fastutil-long-set-order.txt");

/// `LongOpenHashSet.add` in order, then `iterator()`, checked against the real fastutil 8.5.18 jar (60 cases).
#[test]
fn set_iterator_order_matches_fastutil_8_5_18() {
    let mut cases = 0;
    for line in SET_FIXTURE.lines().filter(|l| !l.trim().is_empty()) {
        let (keys_text, order_text) = line.split_once(" | ").expect("case separator");
        let keys: Vec<i64> = keys_text.split_whitespace().map(|k| k.parse().unwrap()).collect();
        let want: Vec<i64> = order_text.split_whitespace().map(|k| k.parse().unwrap()).collect();
        let got = mc_worldgen::long_object_map::long_open_hash_set_order(&keys);
        assert_eq!(got, want, "case {cases}: keys {keys:?}");
        cases += 1;
    }
    assert_eq!(cases, 60, "fixture has 60 cases");
}

/// The reference NBT list of a chunk with three mineshaft starts (`-798863916991`, `-790273982401`, `-807453851579`)
/// reproduces under the real set order, in scan insertion order.
#[test]
fn reference_nbt_reference_list_reproduces() {
    let keys = [-798863916991i64, -790273982401, -807453851579];
    let got = mc_worldgen::long_object_map::long_open_hash_set_order(&keys);
    assert_eq!(got, keys.to_vec());
}
