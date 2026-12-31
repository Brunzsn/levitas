use super::*;


#[test]
fn contains_nan_deep() {
    assert!(contains_nan(&Value::float(f64::NAN)));
    assert!(contains_nan(&Value::list(vec![Value::int(1), Value::float(f64::NAN)])));
    assert!(contains_nan(&raw_map(vec![(Value::str("k"), Value::list(vec![Value::float(f64::NAN)]))])));
    assert!(!contains_nan(&Value::list(vec![Value::int(1), Value::float(1.5)])));
}


#[test]
fn map_keys_are_distinct_across_int_and_float() {
    let mut pairs: Vec<(Value, Value)> = Vec::new();
    map_insert(&mut pairs, Value::int(1), Value::str("a"));
    map_insert(&mut pairs, Value::float(1.0), Value::str("b"));
    assert_eq!(pairs.len(), 2);
    assert_eq!(map_get(&pairs, &Value::int(1)), Some(&Value::str("a")));
    assert_eq!(map_get(&pairs, &Value::float(1.0)), Some(&Value::str("b")));
    let mut big: Vec<(Value, Value)> = Vec::new();
    map_insert(&mut big, Value::int(9007199254740993), Value::str("a"));
    assert_eq!(map_get(&big, &Value::float(9007199254740992.0)), None);
}


#[test]
fn borrowed_str_keys_match_only_string_keys_by_content() {
    // Raw pairs (not `Value::map`): duplicate string keys and
    // non-string keys coexist, so first-match and cross-variant
    // rules are exercised exactly as `map_get` sees them.
    let pairs: Vec<(Value, Value)> = vec![
        (Value::int(1), Value::str("one")),
        (Value::str("x"), Value::int(10)),
        (Value::Bool(true), Value::str("yes")),
        (Value::bytes(b"x".to_vec()), Value::str("bytes-x")),
        (Value::str("1"), Value::int(11)),
        (Value::str("x"), Value::int(99)), // duplicate: first match wins
        (Value::None, Value::str("nil")),
    ];
    // Borrowed lookup is identical to allocating a temporary
    // `Value::str(name)` key for every candidate name.
    for name in ["x", "1", "true", "", "y", "one"] {
        let temp = Value::str(name);
        assert_eq!(map_get_str(&pairs, name), map_get(&pairs, &temp), "get {name:?}");
        assert_eq!(map_position_str(&pairs, name), map_position(&pairs, &temp), "pos {name:?}");
    }
    // Numeric/bool/bytes keys whose text looks like a name never match it.
    assert_eq!(map_get_str(&pairs, "x"), Some(&Value::int(10)));
    assert_eq!(map_position_str(&pairs, "x"), Some(1));
    assert_eq!(map_get_str(&pairs, "true"), None);
    assert_eq!(map_get_str(&pairs, "one"), None);
}


#[test]
fn map_insert_str_updates_in_place_and_appends_new_keys() {
    let mut pairs: Vec<(Value, Value)> = vec![
        (Value::int(1), Value::str("one")),
        (Value::str("x"), Value::int(10)),
        (Value::Bool(true), Value::str("yes")),
    ];
    let key_ptr = |pairs: &[(Value, Value)], pos: usize| -> usize {
        match &pairs[pos].0 {
            Value::Str(s) => Rc::as_ptr(s) as *const u8 as usize,
            other => panic!("expected string key at {pos}, got {}", other.repr()),
        }
    };
    // Existing string key: only the value is replaced — the key
    // object, length, order, and non-string keys are untouched.
    let before = key_ptr(&pairs, 1);
    map_insert_str(&mut pairs, "x", Value::int(20));
    assert_eq!(pairs.len(), 3);
    assert_eq!(key_ptr(&pairs, 1), before);
    assert_eq!(pairs[1].1, Value::int(20));
    assert_eq!(pairs[0], (Value::int(1), Value::str("one")));
    assert_eq!(pairs[2], (Value::Bool(true), Value::str("yes")));
    // "1" is a new string key even though int 1 exists: appended last.
    map_insert_str(&mut pairs, "1", Value::int(11));
    assert_eq!(pairs.len(), 4);
    assert_eq!(pairs[3], (Value::str("1"), Value::int(11)));
    // Duplicate string keys: first entry updated (map_insert's
    // first-match rule), later duplicate untouched.
    let mut dup: Vec<(Value, Value)> = vec![
        (Value::str("x"), Value::int(1)),
        (Value::str("x"), Value::int(99)),
    ];
    map_insert_str(&mut dup, "x", Value::int(7));
    assert_eq!(
        dup,
        vec![(Value::str("x"), Value::int(7)), (Value::str("x"), Value::int(99))]
    );
}


#[test]
fn contains_nan_scans_lists_and_maps_deeply() {
    assert!(contains_nan(&nan()));
    assert!(contains_nan(&Value::list(vec![Value::float(1.0), Value::list(vec![nan()])])));
    // NaN as a map value inside the key, and as a map key inside the key.
    assert!(contains_nan(&raw_map(vec![(Value::str("a"), nan())])));
    assert!(contains_nan(&raw_map(vec![(nan(), Value::float(1.0))])));
    assert!(contains_nan(&Value::list(vec![raw_map(vec![(Value::str("a"), Value::list(vec![nan()]))])])));
    // Safe values.
    assert!(!contains_nan(&Value::None));
    assert!(!contains_nan(&Value::Bool(true)));
    assert!(!contains_nan(&Value::str("NaN")));
    assert!(!contains_nan(&Value::float(1.5)));
    assert!(!contains_nan(&Value::list(vec![Value::float(1.0), raw_map(vec![(Value::str("a"), Value::float(2.0))])])));
    assert!(!contains_nan(&Value::Builtin("print".to_string())));
    assert!(!contains_nan(&Value::error("value", "x")));
}


#[test]
fn contains_nan_shared_container_terminates() {
    let shared = Value::list(vec![Value::float(1.0)]);
    let key = Value::list(vec![shared.clone(), shared]);
    assert!(!contains_nan(&key));
}


#[test]
fn map_constructor_is_checked_and_folds_keys() {
    let e = Value::map(vec![(Value::float(f64::NAN), Value::int(1))]).unwrap_err();
    assert_eq!(e.kind(), "value");
    assert_eq!(e.message(), NAN_MAP_KEY_MESSAGE);
    let e = Value::map(vec![(Value::list(vec![Value::float(f64::NAN)]), Value::int(1))])
        .unwrap_err();
    assert_eq!(e.kind(), "value");
    assert_eq!(e.message(), NAN_MAP_KEY_MESSAGE);
    // Split numeric runtime types are distinct keys; equal same-type
    // keys fold with first-key retention and last-value replacement.
    let m = Value::map(vec![
        (Value::int(1), Value::str("a")),
        (Value::float(1.0), Value::str("b")),
        (Value::int(2), Value::str("first")),
        (Value::str("middle"), Value::int(0)),
        (Value::int(2), Value::str("last")),
    ])
    .expect("valid map");
    assert_eq!(m.repr(), "{1: \"a\", 1: \"b\", 2: \"last\", \"middle\": 0}");
    let built = m.map_pairs().expect("map");
    assert_eq!(built.len(), 4);
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::str("a")));
    assert_eq!(m.map_get(&Value::float(1.0)), Some(&Value::str("b")));
    assert_eq!(m.map_get(&Value::int(2)), Some(&Value::str("last")));
    assert_eq!(built[2].0, Value::int(2));
    assert_eq!(built[3].0, Value::str("middle"));

    // A duplicate composite key object folds structurally while retaining
    // the first key object (Rc identity) at its original position.
    let first_key = Value::list(vec![Value::str("k")]);
    let equal_key = Value::list(vec![Value::str("k")]);
    let m = Value::map(vec![
        (Value::str("before"), Value::int(0)),
        (first_key.clone(), Value::str("first")),
        (Value::str("between"), Value::int(1)),
        (equal_key, Value::str("second")),
    ])
    .expect("valid map");
    let built = m.map_pairs().expect("map");
    assert_eq!(built.len(), 3);
    assert_eq!(built[0].0, Value::str("before"));
    assert!(
        matches!(&built[1].0, Value::List(rc) if matches!(&first_key, Value::List(first) if Rc::ptr_eq(rc, first))),
        "first composite key object must be retained"
    );
    assert_eq!(built[1].1, Value::str("second"));
    assert_eq!(built[2].0, Value::str("between"));
    assert_eq!(m.map_get(&first_key), Some(&Value::str("second")));
}


#[test]
fn map_construction_large_indexed_fold_matches_linear_semantics() {
    // More than MAP_CONSTRUCTION_LINEAR_THRESHOLD pairs, with equal
    // same-type duplicate keys and distinct split numeric/composite keys:
    // the indexed fold must match map_insert exactly (first key object
    // retained, last value wins, first-occurrence order).
    let first_list = Value::list(vec![Value::int(1)]);
    let mut pairs: Vec<(Value, Value)> = vec![
        (Value::int(1), Value::str("a")),
        (Value::str("x"), Value::int(10)),
        (Value::float(1.0), Value::str("b")),
        (first_list.clone(), Value::str("l1")),
        (Value::str("y"), Value::int(20)),
        (Value::list(vec![Value::float(1.0)]), Value::str("l2")),
        // Same-type duplicates: int 1 duplicates the first key, and a
        // distinct equal list object duplicates first_list.
        (Value::int(1), Value::str("a-updated")),
        (Value::list(vec![Value::int(1)]), Value::str("l-updated")),
    ];
    for i in 0..24 {
        pairs.push((Value::str_owned(format!("pad{i}")), Value::int(i)));
    }
    let indexed = map_fold_indexed(pairs.clone()).expect("all keys indexable above threshold");
    let m = Value::map(pairs).expect("valid map");
    assert_eq!(m.map_pairs().expect("map"), &indexed);
    let built = m.map_pairs().expect("map");
    // Duplicates compact away, while int 1 / float 1.0 keys and
    // [1] / [1.0] list keys all stay distinct.
    assert_eq!(built.len(), 30);
    assert!(matches!(&built[0].0, Value::Number(Number::Int(1))));
    assert_eq!(built[0].1, Value::str("a-updated"));
    assert_eq!(built[1].0, Value::str("x"));
    assert!(matches!(&built[2].0, Value::Number(Number::Float(f)) if *f == 1.0));
    assert_eq!(built[2].1, Value::str("b"));
    assert!(
        matches!(&built[3].0, Value::List(rc) if matches!(&first_list, Value::List(first_rc) if Rc::ptr_eq(rc, first_rc))),
        "first list key object retained"
    );
    assert_eq!(built[3].1, Value::str("l-updated"));
    assert_eq!(built[4].0, Value::str("y"));
    assert!(matches!(&built[5].0, Value::List(rc) if rc.len() == 1 && rc[0] == Value::float(1.0)));
    assert_eq!(built[5].1, Value::str("l2"));
    assert_eq!(built[6].0, Value::str("pad0"));
    assert_eq!(built[29].0, Value::str("pad23"));
    assert_eq!(built[29].1, Value::int(23));

    // Reversed numeric order keeps both float 2.0 and int 2 keys.
    let mut rev: Vec<(Value, Value)> = vec![(Value::float(2.0), Value::str("first"))];
    rev.push((Value::int(2), Value::str("second")));
    for i in 0..24 {
        rev.push((Value::str_owned(format!("pad{i}")), Value::int(i)));
    }
    let m2 = Value::map(rev).expect("valid map");
    let built2 = m2.map_pairs().expect("map");
    assert!(matches!(&built2[0].0, Value::Number(Number::Float(f)) if *f == 2.0));
    assert_eq!(built2[0].1, Value::str("first"));
    assert!(matches!(&built2[1].0, Value::Number(Number::Int(2))));
    assert_eq!(built2[1].1, Value::str("second"));
    assert_eq!(built2.len(), 26);

    // The exact-integer near miss (9007199254740993 vs the float
    // 9007199254740992.0) stays distinct at scale.
    let mut big_pairs: Vec<(Value, Value)> = (0..20)
        .map(|i| (Value::str_owned(format!("pad{i}")), Value::int(i)))
        .collect();
    big_pairs.push((Value::int(9007199254740993), Value::str("a")));
    big_pairs.push((Value::float(9007199254740992.0), Value::str("b")));
    let m3 = Value::map(big_pairs).expect("valid map");
    let built3 = m3.map_pairs().expect("map");
    assert_eq!(built3.len(), 22);
    assert_eq!(map_get(built3, &Value::int(9007199254740993)), Some(&Value::str("a")));
    assert_eq!(map_get(built3, &Value::float(9007199254740992.0)), Some(&Value::str("b")));
}


#[test]
fn map_construction_large_nan_keys_rejected() {
    let pads = |n: i64| {
        (0..n)
            .map(|i| (Value::str_owned(format!("pad{i}")), Value::int(i)))
            .collect::<Vec<(Value, Value)>>()
    };
    // Every bad key sits above the linear threshold, so the
    // indexed path's up-front NaN validation is what runs.
    for bad in [
        nan(),
        Value::list(vec![Value::int(1), nan()]),
        Value::list(vec![Value::list(vec![nan()])]),
        raw_map(vec![(Value::str("a"), nan())]),
        raw_map(vec![(nan(), Value::int(1))]),
        Value::list(vec![raw_map(vec![(Value::str("a"), Value::list(vec![nan()]))])]),
    ] {
        let mut pairs = pads(20);
        pairs.push((bad, Value::int(1)));
        let e = Value::map(pairs).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), NAN_MAP_KEY_MESSAGE);
    }
    // A valid duplicate before the bad key changes nothing.
    let mut pairs = pads(20);
    pairs.insert(0, (Value::str("pad0"), Value::int(999)));
    pairs.push((nan(), Value::int(1)));
    let e = Value::map(pairs).unwrap_err();
    assert_eq!(e.kind(), "value");
    assert_eq!(e.message(), NAN_MAP_KEY_MESSAGE);

    // NaN as a value (not a key) is fine at scale.
    let mut pairs = pads(20);
    pairs.push((Value::str("k"), nan()));
    let m = Value::map(pairs).expect("NaN as a value is fine");
    assert_eq!(m.map_pairs().expect("map").len(), 21);

    // A cell holding NaN is a safe opaque key at scale, folds by
    // identity, and a distinct cell holding NaN is a distinct key.
    let nan_cell = Value::cell(nan());
    let mut pairs = pads(20);
    pairs.push((nan_cell.clone(), Value::str("a")));
    pairs.push((nan_cell.clone(), Value::str("b")));
    pairs.push((Value::cell(nan()), Value::str("c")));
    let m = Value::map(pairs).expect("cell keys are opaque");
    let built = m.map_pairs().expect("map");
    assert_eq!(built.len(), 22);
    assert_eq!(map_get(built, &nan_cell), Some(&Value::str("b")));
}


#[test]
fn map_construction_large_nonindexable_keys_fall_back_to_linear() {
    use crate::host::HostType;

    struct EqBox {
        v: i64,
    }
    fn eq_box_eq(a: &EqBox, b: &EqBox) -> bool {
        a.v == b.v
    }
    fn eq_box_hash(b: &EqBox) -> u64 {
        b.v as u64
    }
    let descriptor = HostType::<EqBox>::new("eqbox")
        .value_equality(eq_box_eq, eq_box_hash)
        .build()
        .expect("eqbox descriptor");
    let a_host = descriptor.wrap(EqBox { v: 3 }).expect("wrap a");
    let b_host = descriptor.wrap(EqBox { v: 3 }).expect("wrap b");
    let c_host = descriptor.wrap(EqBox { v: 4 }).expect("wrap c");

    let mut pairs: Vec<(Value, Value)> = (0..20)
        .map(|i| (Value::str_owned(format!("pad{i}")), Value::int(i)))
        .collect();
    pairs.push((a_host.clone(), Value::str("x")));
    pairs.push((b_host.clone(), Value::str("y")));
    pairs.push((c_host.clone(), Value::str("z")));
    // Deterministic fallback trigger: host keys never index, so
    // Value::map runs the linear fold over the untouched input
    // (descriptor equality still folds a_host/b_host).
    assert!(matches!(map_fold_indexed(pairs.clone()), Err(_)));
    let m = Value::map(pairs).expect("host keys via linear fold");
    let built = m.map_pairs().expect("map");
    assert_eq!(built.len(), 22);
    assert_eq!(map_get(built, &a_host), Some(&Value::str("y")));
    assert_eq!(map_get(built, &b_host), Some(&Value::str("y")));
    assert_eq!(map_get(built, &c_host), Some(&Value::str("z")));
    assert!(matches!(&built[20].0, Value::Host(rc) if matches!(&a_host, Value::Host(a_rc) if Rc::ptr_eq(rc, a_rc))));

    // Duplicate-key inner maps: raw equality is asymmetric
    // (dup_a == wide_b but wide_b != dup_a, first-match semantics),
    // their hash is None, and the linear fallback must preserve
    // the direction-sensitive fold in both orders.
    let dup_a = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::int(1), Value::str("a")),
    ]);
    let wide_b = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::int(2), Value::str("b")),
    ]);
    assert_eq!(dup_a, wide_b);
    assert_ne!(wide_b, dup_a);
    assert_eq!(value_equality_hash(&dup_a), None);
    let build = |first: Value, second: Value| {
        let mut pairs: Vec<(Value, Value)> = (0..20)
            .map(|i| (Value::str_owned(format!("pad{i}")), Value::int(i)))
            .collect();
        pairs.push((first, Value::int(1)));
        pairs.push((second, Value::int(2)));
        pairs
    };
    assert!(matches!(map_fold_indexed(build(dup_a.clone(), wide_b.clone())), Err(_)));
    let m = Value::map(build(dup_a.clone(), wide_b.clone())).expect("valid map");
    assert_eq!(m.map_pairs().expect("map").len(), 21);
    assert_eq!(m.map_pairs().expect("map")[20].1, Value::int(2));
    let m = Value::map(build(wide_b, dup_a)).expect("valid map");
    assert_eq!(m.map_pairs().expect("map").len(), 22);
    assert_eq!(m.map_pairs().expect("map")[20].1, Value::int(1));
    assert_eq!(m.map_pairs().expect("map")[21].1, Value::int(2));
}


#[test]
fn map_construction_at_scale_uses_indexed_fold() {
    const LARGE: usize = 4096;
    let build_pairs = |n: usize| {
        (0..n)
            .map(|i| (Value::str_owned(format!("key{i}")), Value::int(i as i64)))
            .collect::<Vec<(Value, Value)>>()
    };
    // Structural checks at scale, and deterministic evidence that
    // the indexed fold (not the fallback) handles distinct
    // string keys: map_fold_indexed consumes the same pairs
    // Value::map would and returns the identical built list.
    let large_pairs = build_pairs(LARGE);
    let indexed = map_fold_indexed(large_pairs.clone()).expect("distinct string keys are indexable");
    assert_eq!(indexed.len(), LARGE);
    let m = Value::map(large_pairs).expect("build large map");
    assert_eq!(m.map_pairs().expect("map"), &indexed);
    assert_eq!(indexed.first().expect("first").0, Value::str("key0"));
    assert_eq!(indexed.last().expect("last").0, Value::str_owned(format!("key{}", LARGE - 1)));
    assert_eq!(indexed.last().expect("last").1, Value::int((LARGE - 1) as i64));
}


#[test]
fn map_index_builds_lazily_above_threshold_only() {
    // At the threshold the linear scan always wins and no index
    // is ever retained.
    let at = int_map(MAP_INDEX_THRESHOLD as i64);
    assert_eq!(at.map_get(&Value::int(3)), Some(&Value::int(30)));
    assert_eq!(ready_stats(&at), None, "threshold-size map must not build");
    // One past it, the first indexed search builds exactly one
    // entry per distinct key hash and no side list.
    let over = int_map(MAP_INDEX_THRESHOLD as i64 + 1);
    assert_eq!(ready_stats(&over), None, "no search yet, no index");
    assert_eq!(over.map_get(&Value::int(16)), Some(&Value::int(160)));
    let (entries, _capacity, extra) = ready_stats(&over).expect("built");
    assert_eq!(entries, MAP_INDEX_THRESHOLD + 1);
    assert_eq!(extra, 0);
    // Absent keys and repeat searches reuse the same index.
    assert_eq!(over.map_get(&Value::int(999)), None);
    assert_eq!(over.map_position(&Value::int(0)), Some(0));
    assert_eq!(ready_stats(&over).expect("ready").0, entries);
}


#[test]
fn map_index_retained_counts_at_scale() {
    // Measured retained-memory evidence for the MapVal docs:
    // distinct keys produce one first-table entry each and no
    // overflow side list; the table capacity stays within a
    // small constant factor of the entry count.
    for n in [64i64, 256, 1024] {
        let m = int_map(n);
        assert_eq!(m.map_get(&Value::int(n - 1)), Some(&Value::int((n - 1) * 10)));
        let (entries, capacity, extra) = ready_stats(&m).expect("ready");
        eprintln!("map_index n={n} entries={entries} capacity={capacity} extra={extra}");
        assert_eq!(entries as i64, n);
        assert_eq!(extra, 0, "distinct int keys must not collide into extra");
        assert!(capacity >= entries && capacity <= entries * 4, "capacity {capacity} for {entries} entries");
    }
    // String keys at scale (dot-access shape): same bound.
    let m = Value::map(
        (0..256)
            .map(|i| (Value::str_owned(format!("key{i}")), Value::int(i)))
            .collect(),
    )
    .expect("string keys");
    assert_eq!(m.map_get_str("key255"), Some(&Value::int(255)));
    let (entries, capacity, extra) = ready_stats(&m).expect("ready");
    eprintln!("map_index strings n=256 entries={entries} capacity={capacity} extra={extra}");
    assert_eq!((entries, extra), (256, 0));
}


#[test]
fn map_index_duplicates_first_match_and_first_key_retained() {
    // Raw map (bypassing the folding constructor) with duplicate
    // same-type int keys above the threshold; float 1.0 is a distinct key.
    let mut pairs: Vec<(Value, Value)> = (0..20)
        .map(|i| (Value::str_owned(format!("pad{i}")), Value::int(i)))
        .collect();
    pairs.push((Value::int(1), Value::str("first")));
    pairs.push((Value::str("mid"), Value::int(0)));
    pairs.push((Value::int(1), Value::str("second")));
    let mut m = raw_map(pairs);
    // First entry wins for get and position; float 1.0 is a distinct key.
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::str("first")));
    assert_eq!(m.map_get(&Value::float(1.0)), None);
    assert_eq!(m.map_position(&Value::int(1)), Some(20));
    assert_eq!(m.map_position_str("mid"), Some(21));
    // Replace: value at the first position, first key object retained,
    // length and order unchanged.
    m.map_insert(Value::int(1), Value::str("replaced")).unwrap();
    let built = m.map_pairs().expect("map");
    assert_eq!(built.len(), 23);
    assert!(matches!(built[20].0, Value::Number(Number::Int(1))));
    assert_eq!(built[20].1, Value::str("replaced"));
    assert_eq!(built[22].1, Value::str("second"), "shadowed duplicate untouched");
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::str("replaced")));
    assert_eq!(m.map_get(&Value::float(1.0)), None);
}


#[test]
fn map_index_mixed_key_types_match_linear_scan() {
    let mut pairs: Vec<(Value, Value)> = vec![
        (Value::int(1), Value::str("int-one")),
        (Value::Bool(true), Value::str("bool-true")),
        (Value::str("1"), Value::str("str-one")),
        (Value::float(-0.0), Value::str("neg-zero")),
        (Value::list(vec![Value::int(1), Value::str("x")]), Value::str("list")),
        (Value::None, Value::str("none")),
        (Value::bytes(b"1".to_vec()), Value::str("bytes")),
    ];
    for i in 0..30 {
        pairs.push((Value::str_owned(format!("pad{i}")), Value::int(i)));
    }
    let m = raw_map(pairs);
    let linear = m.map_pairs().expect("map").clone();
    // int 1 and float 1.0 are distinct keys; bool true, "1" and
    // b"1" are different keys from both and from each other.
    for (key, expected) in [
        (Value::int(1), Some("int-one")),
        (Value::float(1.0), None),
        (Value::Bool(true), Some("bool-true")),
        (Value::str("1"), Some("str-one")),
        (Value::int(0), None),
        (Value::float(0.0), Some("neg-zero")),
        (Value::list(vec![Value::float(1.0), Value::str("x")]), None),
        (Value::list(vec![Value::int(1), Value::str("x")]), Some("list")),
        (Value::None, Some("none")),
        (Value::bytes(b"1".to_vec()), Some("bytes")),
    ] {
        assert_eq!(m.map_get(&key).map(|v| v.clone()), expected.map(Value::str), "key {}", key.repr());
        assert_eq!(m.map_get(&key), map_get(&linear, &key), "linear parity for {}", key.repr());
        assert_eq!(m.map_position(&key), map_position(&linear, &key), "position parity for {}", key.repr());
    }
    assert_eq!(m.map_get(&Value::int(2)), None);
    assert_eq!(m.map_get(&Value::str("true")), None);
}


#[test]
fn map_index_maintained_insert_remove_clear() {
    let mut m = int_map(64);
    assert!(m.map_get(&Value::int(63)).is_some());
    let (entries, _, _) = ready_stats(&m).expect("ready");
    assert_eq!(entries, 64);
    // Append maintains the Ready index in place (no rebuild:
    // the entry count grows by exactly one).
    m.map_insert(Value::int(1000), Value::str("new")).unwrap();
    assert_eq!(ready_stats(&m).expect("ready").0, entries + 1);
    assert_eq!(m.map_get(&Value::int(1000)), Some(&Value::str("new")));
    assert_eq!(m.map_position(&Value::int(1000)), Some(64));
    // Replace keeps the entry count and the position.
    m.map_insert(Value::int(1000), Value::str("newer")).unwrap();
    assert_eq!(ready_stats(&m).expect("ready").0, entries + 1);
    assert_eq!(m.map_get(&Value::int(1000)), Some(&Value::str("newer")));
    // Remove returns the value and keeps the Ready index current
    // as later positions shift down.
    assert_eq!(m.map_remove(&Value::int(0)).unwrap(), Some(Value::int(0)));
    assert_eq!(ready_stats(&m).expect("maintained").0, 64);
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::int(10)));
    assert_eq!(m.map_position(&Value::int(1)), Some(0), "shifted after removal");
    assert_eq!(ready_stats(&m).expect("still ready").0, 64);
    assert_eq!(m.map_remove(&Value::int(424242)).unwrap(), None);
    // Clear discards everything; the map stays usable.
    m.map_clear().unwrap();
    assert_eq!(m.map_pairs().expect("map").len(), 0);
    assert_eq!(ready_stats(&m), None);
    m.map_insert(Value::str("again"), Value::int(1)).unwrap();
    assert_eq!(m.map_get_str("again"), Some(&Value::int(1)));
}


#[test]
fn map_index_removal_maintains_collision_buckets() {
    // Raw map above the threshold with two equal same-type int keys
    // (int 1 duplicated; they share one hash bucket), so removing the
    // first entry must promote the colliding later entry and shift it down.
    let mut pairs: Vec<(Value, Value)> = (0..20)
        .map(|i| (Value::int(i + 2), Value::int(i)))
        .collect();
    pairs.push((Value::int(1), Value::str("first")));
    pairs.push((Value::str("pad"), Value::int(0)));
    pairs.push((Value::int(1), Value::str("second")));
    let mut m = raw_map(pairs);
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::str("first")));
    let (entries, _, extra) = ready_stats(&m).expect("ready");
    assert_eq!((entries, extra), (22, 1), "duplicate key shares its hash bucket");
    assert_eq!(m.map_position(&Value::str("pad")), Some(21));
    assert_eq!(m.map_pairs().unwrap()[22].1, Value::str("second"));
    assert_eq!(m.map_remove(&Value::int(1)).unwrap(), Some(Value::str("first")));
    let (entries, _, extra) = ready_stats(&m).expect("maintained");
    assert_eq!((entries, extra), (22, 0), "promoted duplicate leaves extra bucket");
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::str("second")));
    assert_eq!(m.map_get(&Value::float(1.0)), None);
    assert_eq!(m.map_position(&Value::int(1)), Some(21));
    assert_eq!(m.map_position(&Value::str("pad")), Some(20));
    assert_eq!(m.map_position(&Value::int(20)), Some(18));
    assert_eq!(m.map_remove(&Value::int(1)).unwrap(), Some(Value::str("second")));
    assert_eq!(m.map_get(&Value::int(1)), None);
    assert_eq!(ready_stats(&m).expect("maintained").0, 21);
    assert_eq!(m.map_position(&Value::str("pad")), Some(20));
    let linear = m.map_pairs().expect("map").clone();
    for key in [Value::int(1), Value::int(2), Value::int(20), Value::str("pad"), Value::int(999)] {
        assert_eq!(m.map_get(&key), map_get(&linear, &key), "lookup parity for {}", key.repr());
        assert_eq!(m.map_position(&key), map_position(&linear, &key), "position parity for {}", key.repr());
    }
}


#[test]
fn map_index_cow_alias_isolation_and_escape_hatch() {
    let mut base = int_map(64);
    assert!(base.map_get(&Value::int(63)).is_some(), "build base index");
    let mut alias = base.clone();
    // Mutating the alias (COW) must not disturb the base pairs,
    // order, or values -- and the alias stays correct through
    // its own lazy rebuild.
    alias.map_insert(Value::int(63), Value::str("alias")).unwrap();
    alias.map_insert(Value::int(5000), Value::int(1)).unwrap();
    assert_eq!(alias.map_remove(&Value::int(0)).unwrap(), Some(Value::int(0)));
    assert_eq!(base.map_get(&Value::int(63)), Some(&Value::int(630)));
    assert_eq!(base.map_get(&Value::int(5000)), None);
    assert_eq!(base.map_position(&Value::int(0)), Some(0));
    assert_eq!(base.map_pairs().expect("map").len(), 64);
    assert_eq!(alias.map_get(&Value::int(63)), Some(&Value::str("alias")));
    assert_eq!(alias.map_get(&Value::int(0)), None);
    assert_eq!(alias.map_position(&Value::int(1)), Some(0));
    // The raw make_map_mut escape hatch discards the index
    // before handing out the Vec, so direct mutation through it
    // (push/remove/assign) can never stale the index.
    {
        let pairs = base.make_map_mut().unwrap();
        pairs.push((Value::int(777), Value::str("raw")));
        pairs.remove(0);
        pairs[0].1 = Value::str("raw-assigned");
    }
    assert_eq!(ready_stats(&base), None, "escape hatch must discard");
    assert_eq!(base.map_get(&Value::int(777)), Some(&Value::str("raw")));
    assert_eq!(base.map_get(&Value::int(1)), Some(&Value::str("raw-assigned")));
    assert_eq!(base.map_get(&Value::int(0)), None);
}


#[test]
fn map_index_nonindexable_keys_fall_back_to_linear() {
    use crate::host::HostType;

    struct EqBox {
        v: i64,
    }
    let descriptor = HostType::<EqBox>::new("eqbox")
        .value_equality(|a: &EqBox, b: &EqBox| a.v == b.v, |b: &EqBox| b.v as u64)
        .build()
        .expect("eqbox descriptor");
    let a_host = descriptor.wrap(EqBox { v: 3 }).expect("wrap a");
    let b_host = descriptor.wrap(EqBox { v: 3 }).expect("wrap b");
    let mut pairs: Vec<(Value, Value)> = (0..20)
        .map(|i| (Value::int(i), Value::int(i * 2)))
        .collect();
    pairs.push((a_host.clone(), Value::str("x")));
    let m = raw_map(pairs);
    // Host keys are not indexable: the map records Unsupported
    // and every search (host or int) takes the linear path with
    // descriptor equality intact.
    assert_eq!(m.map_get(&a_host), Some(&Value::str("x")));
    // A host search key is itself non-indexable, so it takes
    // the linear path without building; an int-key search
    // builds and records Unsupported.
    assert_eq!(m.map_get(&Value::int(0)), Some(&Value::int(0)));
    assert!(map_index_unsupported(&m));
    assert_eq!(m.map_get(&b_host), Some(&Value::str("x")), "descriptor-equal distinct handle");
    assert_eq!(m.map_get(&Value::int(19)), Some(&Value::int(38)));
    assert_eq!(m.map_get(&Value::int(99)), None);
    // Appending a host key to a Ready map demotes it, and the
    // host entry stays findable linearly.
    let mut m2 = int_map(64);
    assert!(m2.map_get(&Value::int(1)).is_some());
    assert!(!map_index_unsupported(&m2));
    m2.map_insert(a_host.clone(), Value::str("hosted")).unwrap();
    assert!(map_index_unsupported(&m2));
    assert_eq!(m2.map_get(&a_host), Some(&Value::str("hosted")));
    assert_eq!(m2.map_get(&Value::int(63)), Some(&Value::int(630)));
    // NaN keys in a raw map: hash is None, search never matches
    // (NaN != NaN) and other entries still resolve linearly.
    let mut pairs: Vec<(Value, Value)> = (0..20)
        .map(|i| (Value::int(i), Value::int(i)))
        .collect();
    pairs.push((Value::float(f64::NAN), Value::int(1)));
    let raw_nan = raw_map(pairs);
    assert_eq!(raw_nan.map_get(&Value::float(f64::NAN)), None);
    assert_eq!(raw_nan.map_get(&Value::int(20)), None);
    assert_eq!(raw_nan.map_get(&Value::int(5)), Some(&Value::int(5)));
    assert!(map_index_unsupported(&raw_nan));
}


#[test]
fn map_index_shared_mutation_search_does_not_build() {
    // A maintained mutation on a shared payload must not build
    // an index on the shared original: the COW clone would drop
    // it, and the allocation would be charged to the clone
    // (cow_capacity_allocations counts shared set-new-key as
    // exactly buffer + Rc box). The search falls back to linear
    // (or an existing index); a later read builds lazily.
    let base = int_map(64);
    let mut alias = base.clone();
    alias.map_insert(Value::int(999), Value::int(1)).unwrap();
    assert_eq!(ready_stats(&base), None, "shared set must not build on the base");
    assert_eq!(ready_stats(&alias), None, "clone starts with no index");
    assert_eq!(alias.map_get(&Value::int(999)), Some(&Value::int(1)));
    assert!(ready_stats(&alias).is_some(), "read on the unique clone builds");
    assert_eq!(ready_stats(&base), None, "base still untouched");
    assert_eq!(alias.map_remove(&Value::int(999)).unwrap(), Some(Value::int(1)));
    assert_eq!(ready_stats(&alias).expect("maintained").0, 64);
    assert_eq!(ready_stats(&base), None);
}


#[test]
fn map_index_large_equality_unchanged() {
    // Permuted large maps are equal; a changed value or key is
    // not; the side-index build on lookup must not perturb
    // equality (it is not consulted by PartialEq).
    let a = int_map(300);
    let mut reversed: Vec<(Value, Value)> =
        a.map_pairs().expect("map").iter().rev().cloned().collect();
    let b = Value::map(reversed.clone()).expect("valid");
    assert_eq!(a, b);
    assert!(a.map_get(&Value::int(299)).is_some());
    assert_eq!(a, b, "equality after index build");
    reversed[0].1 = Value::str("changed");
    let c = Value::map(reversed).expect("valid");
    assert_ne!(a, c);
}


#[test]
fn validate_map_key_error_message_and_line() {
    let err = validate_map_key(&Value::list(vec![nan()]), 7).unwrap_err();
    assert_eq!(err.msg(), "cannot use NaN as a map key");
    assert_eq!(err.kind(), "value");
    assert_eq!(err.line(), 7);
    assert!(validate_map_key(&Value::str("a"), 7).is_ok());
    assert!(validate_map_key(&raw_map(vec![(Value::str("a"), nan())]), 1).is_err());
}


#[test]
fn cell_identity_display_and_nan_safety() {
    let c = Value::cell(Value::int(1));
    let same = c.clone();
    let other = Value::cell(Value::int(1));
    assert_eq!(c.type_name(), "cell");
    assert!(c.truthy());
    assert_eq!(format!("{}", c), "<cell>");
    assert_eq!(c.repr(), "<cell>");
    assert_eq!(c, same);
    assert_ne!(c, other);
    // Self-referential cells: display, Debug, equality, and NaN scans
    // must terminate without descending into the interior.
    if let Value::Cell(cell) = &c {
        cell.set(Value::list(vec![c.clone()]));
    }
    assert_eq!(format!("{}", c), "<cell>");
    assert!(format!("{:?}", c).contains("<cell>"));
    assert_eq!(c, same);
    assert!(validate_map_key(&c, 1).is_ok());
    // A cell holding NaN is still a safe key by identity.
    let nan_cell = Value::cell(nan());
    assert!(!contains_nan(&nan_cell));
    assert!(validate_map_key(&nan_cell, 1).is_ok());
    assert!(!contains_nan(&Value::list(vec![nan_cell])));
}


#[test]
fn type_name_borrowed_and_interned_value_for_every_variant() {
    use crate::host::{Arity, HostContext, HostType, NativeResult};

    fn dummy_native(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
        Ok(Value::None)
    }

    let vm_function = Value::VmFunction(Rc::new(VmFunctionVal {
        name: None,
        proto_id: 0,
        captures: Captures::Empty,
        module_id: 0,
        module_identity: None,
        interpreter_id: 0,
    }));
    let native_function = Value::NativeFunction(Rc::new(NativeFnVal::new_sync(
        "m",
        "f",
        Arity::exact(0),
        dummy_native,
        0,
    )));
    let host = HostType::<i64>::new("thing").wrap(7).expect("host value");
    let record_type = Rc::new(RecordTypeVal::new("Point", vec!["x".to_string()]));
    let enum_type = Rc::new(EnumTypeVal::new(
        "Color",
        vec![EnumVariantVal::new("Red", vec![])],
    ));

    let cases: Vec<(Value, &str)> = vec![
        (Value::None, "none"),
        (Value::Bool(true), "bool"),
        (Value::int(1), "int"),
        (Value::float(1.5), "float"),
        (Value::str("x"), "string"),
        (Value::bytes(vec![1, 2]), "bytes"),
        (Value::list(vec![Value::int(1)]), "list"),
        (raw_map(vec![(Value::int(1), Value::int(2))]), "map"),
        (vm_function, "function"),
        (native_function, "function"),
        (Value::Builtin("print".to_string()), "function"),
        (Value::BuiltinRef("print"), "function"),
        (host, "host"),
        (Value::cell(Value::int(1)), "cell"),
        (Value::task(1), "task"),
        (Value::channel(1), "channel"),
        (
            Value::Module(Rc::new(ModuleVal {
                id: 0,
                display: "m".to_string(),
                identity: "file:m".to_string(),
                interpreter_id: 0,
            })),
            "module",
        ),
        (Value::error("kind", "msg"), "error"),
        (Value::EnumType(enum_type.clone()), "type"),
        (Value::RecordType(record_type.clone()), "type"),
        (record_value("Point", &["x"], vec![Value::int(1)]), "Point"),
        (
            Value::EnumValue(Rc::new(EnumVal::new(enum_type, "Red", vec![]))),
            "Color",
        ),
    ];
    for (value, expected) in &cases {
        assert_eq!(value.type_name(), *expected, "type_name for {value:?}");
        assert_eq!(
            value.type_name_value(),
            Value::str(*expected),
            "type_name_value for {value:?}"
        );
    }

    // Static labels share one interned payload per label: two
    // distinct values with the same static type name return the
    // identical Rc<StrVal> allocation; int and float are distinct
    // labels; a dynamic name equal to a static label is not interned
    // and returns a fresh payload.
    let int_a = Value::int(1).type_name_value();
    let int_b = Value::int(2).type_name_value();
    match (&int_a, &int_b) {
        (Value::Str(a), Value::Str(b)) => assert!(Rc::ptr_eq(a, b)),
        other => panic!("expected interned strings, got {other:?}"),
    }
    let float_a = Value::float(2.5).type_name_value();
    match (&int_a, &float_a) {
        (Value::Str(a), Value::Str(b)) => assert!(!Rc::ptr_eq(a, b)),
        other => panic!("expected distinct payloads, got {other:?}"),
    }
    let dynamic_int = record_value("int", &[], vec![]).type_name_value();
    assert_eq!(dynamic_int, Value::str("int"));
    match (&dynamic_int, &int_a) {
        (Value::Str(a), Value::Str(b)) => assert!(!Rc::ptr_eq(a, b)),
        other => panic!("expected distinct payloads, got {other:?}"),
    }
    let dynamic_float = record_value("float", &[], vec![]).type_name_value();
    assert_eq!(dynamic_float, Value::str("float"));
    match (&dynamic_float, &float_a) {
        (Value::Str(a), Value::Str(b)) => assert!(!Rc::ptr_eq(a, b)),
        other => panic!("expected distinct payloads, got {other:?}"),
    }
}


#[test]
fn enum_cross_representation_eq_hash_repr_and_map_key() {
    let enum_type = Rc::new(EnumTypeVal::new("AB", vec![
        EnumVariantVal::new("V", vec!["a".to_string(), "b".to_string()]),
        EnumVariantVal::new("U", vec![]),
    ]));
    // Declared via the hot-path constructor and via host ::new
    // with a declared-matching sequence (both classify Declared).
    let declared = EnumVal::new_declared(enum_type.clone(), 0, vec![Value::int(1), Value::int(2)]);
    let host_declared = EnumVal::new(enum_type.clone(), "V", vec![("a".to_string(), Value::int(1)), ("b".to_string(), Value::int(2))]);
    assert!(declared.is_declared() && host_declared.is_declared());
    assert_eq!(declared.variant_index(), Some(0));
    assert_eq!(host_declared.variant_index(), Some(0));
    // Custom storage with the identical normalized sequence.
    // Public ::new classifies matching sequences as Declared, so
    // this representation is built directly here; normalization
    // must still make it equal/hash-equal to Declared.
    let custom = EnumVal {
        enum_type: enum_type.clone(),
        storage: EnumStorage::Custom {
            variant: Rc::from("V"),
            fields: vec![("a".to_string(), Value::int(1)), ("b".to_string(), Value::int(2))],
        },
    };
    assert!(!custom.is_declared());
    assert_eq!(custom.variant_index(), None);
    assert_eq!(custom.variant(), "V");
    let dv = Value::EnumValue(Rc::new(declared));
    let hv = Value::EnumValue(Rc::new(host_declared));
    let cv = Value::EnumValue(Rc::new(custom));
    assert_eq!(dv, cv);
    assert_eq!(cv, dv);
    assert_eq!(dv, hv);
    assert_eq!(value_equality_hash(&dv), value_equality_hash(&cv));
    assert_eq!(value_equality_hash(&dv), value_equality_hash(&hv));
    // Map-key interchangeability across representations.
    let map = Value::map(vec![(dv.clone(), Value::str("hit"))]).expect("map");
    match &map {
        Value::Map(pairs) => {
            assert_eq!(map_get(pairs, &cv), Some(&Value::str("hit")));
            assert_eq!(map_get(pairs, &hv), Some(&Value::str("hit")));
        }
        other => panic!("expected map, got {}", other.repr()),
    }
    // Repr/Display/render byte-identical across representations.
    assert_eq!(dv.repr(), "AB.V { a: 1, b: 2 }");
    assert_eq!(cv.repr(), dv.repr());
    assert_eq!(hv.repr(), dv.repr());
    assert_eq!(format!("{}", cv), dv.repr());
    if let Value::EnumValue(ev) = &cv {
        assert_eq!(ev.render(), dv.repr());
        assert_eq!(ev.field_value("a"), Some(&Value::int(1)));
        assert_eq!(ev.field_value("b"), Some(&Value::int(2)));
        assert_eq!(ev.field_count(), 2);
        assert_eq!(ev.field_at(1), Some(("b", &Value::int(2))));
        let names: Vec<&str> = ev.iter_fields().map(|(n, _)| n).collect();
        assert_eq!(names, vec!["a", "b"]);
    } else { panic!("expected enum value"); }
    // A deviating Custom order is a different normalized sequence.
    let reordered = EnumVal::new(enum_type.clone(), "V", vec![("b".to_string(), Value::int(2)), ("a".to_string(), Value::int(1))]);
    assert!(!reordered.is_declared());
    assert_ne!(Value::EnumValue(Rc::new(reordered)), dv);
    // Nullary Declared vs Custom with an empty normalized sequence.
    let null_declared = Value::EnumValue(Rc::new(EnumVal::new_declared(enum_type.clone(), 1, Vec::new())));
    let null_custom = Value::EnumValue(Rc::new(EnumVal {
        enum_type: enum_type.clone(),
        storage: EnumStorage::Custom { variant: Rc::from("U"), fields: vec![] },
    }));
    assert_eq!(null_declared, null_custom);
    assert_eq!(value_equality_hash(&null_declared), value_equality_hash(&null_custom));
    assert_eq!(null_declared.repr(), "AB.U");
    assert_eq!(null_custom.repr(), "AB.U");
    // Duplicate variant slots with the same name/fields normalize
    // equal (name-based semantics), unlike raw indices.
    let dup_type = Rc::new(EnumTypeVal::new("D", vec![
        EnumVariantVal::new("V", vec!["x".to_string()]),
        EnumVariantVal::new("V", vec!["x".to_string()]),
    ]));
    let slot0 = Value::EnumValue(Rc::new(EnumVal::new_declared(dup_type.clone(), 0, vec![Value::int(7)])));
    let slot1 = Value::EnumValue(Rc::new(EnumVal::new_declared(dup_type, 1, vec![Value::int(7)])));
    assert_eq!(slot0, slot1);
    assert_eq!(value_equality_hash(&slot0), value_equality_hash(&slot1));
    assert_eq!(slot0.repr(), slot1.repr());
    // EnumVal stays compact (variant index + values, no name Strings).
    assert!(std::mem::size_of::<EnumVal>() < 64, "EnumVal size {} must be < 64", std::mem::size_of::<EnumVal>());
}


#[test]
fn map_equality_order_insensitive_length_and_value_mismatch() {
    // Small (linear-path) maps: equality ignores pair order, but each
    // map keeps its own stored order for repr and iteration.
    let a = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::str("k"), Value::int(2)),
    ]);
    let b = raw_map(vec![
        (Value::str("k"), Value::int(2)),
        (Value::int(1), Value::str("a")),
    ]);
    assert_eq!(a, b);
    assert_eq!(b, a);
    assert_eq!(a.repr(), "{1: \"a\", \"k\": 2}");
    assert_eq!(b.repr(), "{\"k\": 2, 1: \"a\"}");
    let a_keys: Vec<Value> = a
        .map_pairs()
        .unwrap()
        .iter()
        .map(|(k, _)| k.clone())
        .collect();
    assert_eq!(a_keys, vec![Value::int(1), Value::str("k")]);

    // Indexed-path maps, permuted on one side.
    let forward: Vec<(Value, Value)> = (0..32)
        .map(|i| (Value::int(i), Value::int(i * 10)))
        .collect();
    let mut reversed = forward.clone();
    reversed.reverse();
    let (fa, fb) = (raw_map(forward), raw_map(reversed));
    assert_eq!(fa, fb);
    assert_eq!(fb, fa);
    assert_eq!(
        maps_equal_indexed(fa.map_pairs().unwrap(), fb.map_pairs().unwrap()),
        Some(true)
    );

    // Length mismatch, differing value, and missing key all fail in
    // both directions.
    let shorter = raw_map((0..24).map(|i| (Value::int(i), Value::int(i))).collect());
    let longer = raw_map((0..25).map(|i| (Value::int(i), Value::int(i))).collect());
    assert_ne!(shorter, longer);
    assert_ne!(longer, shorter);

    let mut differing = padded_pairs(vec![(Value::str("special"), Value::int(1))]);
    differing[3].1 = Value::int(-1);
    let differing = raw_map(differing);
    let plain = padded_map(vec![(Value::str("special"), Value::int(1))]);
    assert_ne!(plain, differing);
    assert_ne!(differing, plain);

    let mut missing = padded_pairs(vec![(Value::str("special"), Value::int(1))]);
    missing[3].0 = Value::str("absent-instead");
    let missing = raw_map(missing);
    assert_ne!(plain, missing);
    assert_ne!(missing, plain);
}


#[test]
fn map_equality_mixed_numeric_keys_and_values() {
    let a = padded_map(vec![
        (Value::int(1), Value::str("one")),
        (Value::int(2), Value::float(2.0)),
        (Value::float(-0.0), Value::str("zero")),
        (Value::int(i64::MIN), Value::str("min")),
        (Value::float(1.5), Value::str("half")),
        (Value::float(f64::INFINITY), Value::str("inf")),
        (Value::float(f64::NEG_INFINITY), Value::str("-inf")),
    ]);
    // Same key and value types compare equal (including -0.0 == 0.0).
    let b_same = padded_map(vec![
        (Value::float(0.0), Value::str("zero")),
        (Value::float(f64::NEG_INFINITY), Value::str("-inf")),
        (Value::float(f64::INFINITY), Value::str("inf")),
        (Value::float(1.5), Value::str("half")),
        (Value::int(i64::MIN), Value::str("min")),
        (Value::int(2), Value::float(2.0)),
        (Value::int(1), Value::str("one")),
    ]);
    assert_eq!(a, b_same);
    assert_eq!(b_same, a);
    assert_eq!(
        maps_equal_indexed(a.map_pairs().unwrap(), b_same.map_pairs().unwrap()),
        Some(true)
    );
    // Mixed int/float keys and values are never equal (SPEC 4.4).
    let b_mixed = padded_map(vec![
        (Value::float(1.0), Value::str("one")),
        (Value::float(2.0), Value::int(2)),
        (Value::int(0), Value::str("zero")),
        (Value::float(-9223372036854775808.0), Value::str("min")),
        (Value::float(1.5), Value::str("half")),
        (Value::float(f64::INFINITY), Value::str("inf")),
        (Value::float(f64::NEG_INFINITY), Value::str("-inf")),
    ]);
    assert_ne!(a, b_mixed);
    assert_ne!(b_mixed, a);

    // Exact mixed comparison: 9007199254740993 (int) is not
    // 9007199254740992.0 (float), i64::MAX is not 9223372036854775808.0,
    // and 1 is not 1.0 or 1.5 — as keys and as values.
    for (x, y) in [
        (
            Value::int(9007199254740993),
            Value::float(9007199254740992.0),
        ),
        (Value::int(i64::MAX), Value::float(9223372036854775808.0)),
        (Value::int(1), Value::float(1.0)),
        (Value::int(1), Value::float(1.5)),
    ] {
        let ka = padded_map(vec![(x.clone(), Value::str("v"))]);
        let kb = padded_map(vec![(y.clone(), Value::str("v"))]);
        assert_ne!(ka, kb, "keys must differ");
        assert_ne!(kb, ka);
        let va = padded_map(vec![(Value::str("k"), x)]);
        let vb = padded_map(vec![(Value::str("k"), y)]);
        assert_ne!(va, vb, "values must differ");
        assert_ne!(vb, va);
    }
}


#[test]
fn map_equality_nan_never_matches_but_cell_interior_is_opaque() {
    // NaN keys (raw maps; checked construction rejects them) match
    // nothing, not even an identical NaN key or the map itself.
    let a = padded_map(vec![(nan(), Value::str("v"))]);
    let b = padded_map(vec![(nan(), Value::str("v"))]);
    assert_ne!(a, b);
    assert_ne!(b, a);
    assert_ne!(a, a.clone());
    assert_eq!(
        maps_equal_indexed(a.map_pairs().unwrap(), b.map_pairs().unwrap()),
        None
    );

    // NaN values are unequal to NaN and to numbers alike.
    let a = padded_map(vec![(Value::str("k"), nan())]);
    let b = padded_map(vec![(Value::str("k"), nan())]);
    let c = padded_map(vec![(Value::str("k"), Value::float(1.0))]);
    assert_ne!(a, b);
    assert_ne!(a, c);

    // A list key containing NaN never matches, even itself cloned.
    let key_a = Value::list(vec![Value::int(1), nan()]);
    let key_b = Value::list(vec![Value::int(1), nan()]);
    let a = padded_map(vec![(key_a.clone(), Value::str("v"))]);
    let b = padded_map(vec![(key_b, Value::str("v"))]);
    assert_ne!(a, b);
    assert_ne!(a, padded_map(vec![(key_a, Value::str("v"))]));

    // A cell holding NaN is safe by identity (never descended into):
    // the same cell matches, a fresh cell does not.
    let cell = Value::cell(nan());
    let a = padded_map(vec![(cell.clone(), Value::str("v"))]);
    let b = padded_map(vec![(cell.clone(), Value::str("v"))]);
    let other = padded_map(vec![(Value::cell(nan()), Value::str("v"))]);
    assert_eq!(a, b);
    assert_ne!(a, other);
}


#[test]
fn map_equality_duplicate_keys_use_first_match_only() {
    // Both maps have 20 entries (> threshold, indexed path), with a
    // duplicated key 1 whose second values differ. In a == b every
    // a-entry matches b's FIRST entry for key 1, so the differing
    // shadowed b-entry is never consulted; b == a instead compares
    // b's (1, "second") against a's first (1, "first") and fails.
    let fillers: Vec<(Value, Value)> = (0..18)
        .map(|i| (Value::str_owned(format!("pad{i}")), Value::int(i)))
        .collect();
    let mut a_pairs = vec![
        (Value::int(1), Value::str("first")),
        (Value::int(1), Value::str("first")),
    ];
    a_pairs.extend(fillers.clone());
    let mut b_pairs = vec![
        (Value::int(1), Value::str("first")),
        (Value::int(1), Value::str("second")),
    ];
    b_pairs.extend(fillers.clone());
    let a = raw_map(a_pairs);
    let b = raw_map(b_pairs);
    assert_eq!(
        map_get(b.map_pairs().unwrap(), &Value::int(1)),
        Some(&Value::str("first"))
    );
    assert_eq!(a, b, "a entries only ever see b's first entry for key 1");
    assert_ne!(
        b, a,
        "b's second entry must compare against a's first entry for key 1"
    );
    assert_eq!(
        maps_equal_indexed(a.map_pairs().unwrap(), b.map_pairs().unwrap()),
        Some(true)
    );
    assert_eq!(
        maps_equal_indexed(b.map_pairs().unwrap(), a.map_pairs().unwrap()),
        Some(false)
    );

    // When the first entry itself differs, both directions fail.
    let mut c_pairs = vec![
        (Value::int(1), Value::str("second")),
        (Value::int(1), Value::str("first")),
    ];
    c_pairs.extend(fillers);
    let c = raw_map(c_pairs);
    assert_ne!(b, c);
    assert_ne!(c, b);
}


#[test]
fn map_equality_record_enum_list_bytes_and_scalar_keys() {
    // Records: equality needs the same type allocation (Rc identity),
    // then field-wise equality (mixed numeric fields included).
    let point_typ = Rc::new(RecordTypeVal::new("Point", vec!["x".to_string(), "y".to_string()]));
    let record = |typ: &Rc<RecordTypeVal>, x: Value, y: Value| {
        Value::Record(Rc::new(RecordVal {
            typ: typ.clone(),
            fields: vec![x, y],
        }))
    };
    let r1 = record(&point_typ, Value::int(1), Value::float(2.0));
    let r2 = record(&point_typ, Value::int(1), Value::float(2.0));
    assert_eq!(
        padded_map(vec![(r1.clone(), Value::str("p"))]),
        padded_map(vec![(r2, Value::str("p"))])
    );
    let r_mixed = record(&point_typ, Value::float(1.0), Value::int(2));
    assert_ne!(
        padded_map(vec![(r1.clone(), Value::str("p"))]),
        padded_map(vec![(r_mixed, Value::str("p"))])
    );
    let other_typ = Rc::new(RecordTypeVal::new("Point", vec!["x".to_string(), "y".to_string()]));
    let r_other = record(&other_typ, Value::int(1), Value::float(2.0));
    assert_ne!(
        padded_map(vec![(r1.clone(), Value::str("p"))]),
        padded_map(vec![(r_other, Value::str("p"))]),
        "same name/fields but a different type allocation must differ"
    );
    let r_diff = record(&point_typ, Value::int(1), Value::float(3.0));
    assert_ne!(
        padded_map(vec![(r1.clone(), Value::str("p"))]),
        padded_map(vec![(r_diff, Value::str("p"))])
    );

    // Enums: same enum-type allocation, variant, and named fields.
    let shape_typ = Rc::new(EnumTypeVal::new("Shape", vec![EnumVariantVal::new("Rect", vec!["w".to_string(), "h".to_string()])]));
    let enum_val = |typ: &Rc<EnumTypeVal>, variant: &str, w: Value, h: Value| {
        Value::EnumValue(Rc::new(EnumVal::new(typ.clone(), variant, vec![("w".to_string(), w), ("h".to_string(), h)])))
    };
    let e1 = enum_val(&shape_typ, "Rect", Value::int(1), Value::float(2.0));
    let e2 = enum_val(&shape_typ, "Rect", Value::int(1), Value::float(2.0));
    assert_eq!(
        padded_map(vec![(e1.clone(), Value::int(9))]),
        padded_map(vec![(e2, Value::int(9))])
    );
    let e_mixed = enum_val(&shape_typ, "Rect", Value::float(1.0), Value::int(2));
    assert_ne!(
        padded_map(vec![(e1.clone(), Value::int(9))]),
        padded_map(vec![(e_mixed, Value::int(9))])
    );
    let e_variant = enum_val(&shape_typ, "Circle", Value::int(1), Value::float(2.0));
    assert_ne!(
        padded_map(vec![(e1.clone(), Value::int(9))]),
        padded_map(vec![(e_variant, Value::int(9))])
    );
    let shape_typ2 = Rc::new(EnumTypeVal::new("Shape", vec![EnumVariantVal::new("Rect", vec!["w".to_string(), "h".to_string()])]));
    let e_other_typ = enum_val(&shape_typ2, "Rect", Value::int(1), Value::float(2.0));
    assert_ne!(
        padded_map(vec![(e1, Value::int(9))]),
        padded_map(vec![(e_other_typ, Value::int(9))])
    );

    // Lists as keys: element-wise with split numeric equality.
    let list_key = |second: Value| {
        Value::list(vec![
            Value::int(1),
            second,
            Value::list(vec![Value::int(3)]),
        ])
    };
    assert_eq!(
        padded_map(vec![(list_key(Value::str("a")), Value::None)]),
        padded_map(vec![(
            Value::list(vec![
                Value::int(1),
                Value::str("a"),
                Value::list(vec![Value::int(3)])
            ]),
            Value::None
        )])
    );
    assert_ne!(
        padded_map(vec![(list_key(Value::str("a")), Value::None)]),
        padded_map(vec![(
            Value::list(vec![
                Value::float(1.0),
                Value::str("a"),
                Value::list(vec![Value::float(3.0)])
            ]),
            Value::None
        )])
    );
    assert_ne!(
        padded_map(vec![(list_key(Value::str("a")), Value::None)]),
        padded_map(vec![(list_key(Value::str("b")), Value::None)])
    );
    assert_ne!(
        padded_map(vec![(list_key(Value::str("a")), Value::None)]),
        padded_map(vec![(
            Value::list(vec![Value::int(1), Value::str("a")]),
            Value::None
        )])
    );

    // Bytes by content; bytes never equal the same bytes as a string.
    assert_eq!(
        padded_map(vec![(Value::bytes(vec![1, 2, 255]), Value::int(1))]),
        padded_map(vec![(Value::bytes(vec![1, 2, 255]), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::bytes(vec![1, 2, 255]), Value::int(1))]),
        padded_map(vec![(Value::bytes(vec![1, 2, 254]), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::bytes(vec![97]), Value::int(1))]),
        padded_map(vec![(Value::str("a"), Value::int(1))])
    );

    // Bool/none keys are their own variants: true != 1, none != false.
    assert_eq!(
        padded_map(vec![
            (Value::Bool(true), Value::int(1)),
            (Value::None, Value::int(2))
        ]),
        padded_map(vec![
            (Value::None, Value::int(2)),
            (Value::Bool(true), Value::int(1))
        ])
    );
    assert_ne!(
        padded_map(vec![(Value::Bool(true), Value::int(1))]),
        padded_map(vec![(Value::int(1), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::None, Value::int(1))]),
        padded_map(vec![(Value::Bool(false), Value::int(1))])
    );
}


#[test]
fn map_equality_identity_cross_variant_and_module_keys() {
    // Builtin vs BuiltinRef compare by name across variants.
    assert_eq!(
        padded_map(vec![(Value::Builtin("print".to_string()), Value::int(1))]),
        padded_map(vec![(Value::BuiltinRef("print"), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::BuiltinRef("print"), Value::int(1))]),
        padded_map(vec![(Value::BuiltinRef("println"), Value::int(1))])
    );

    // Errors by kind+message content.
    assert_eq!(
        padded_map(vec![(Value::error("value", "boom"), Value::int(1))]),
        padded_map(vec![(Value::error("value", "boom"), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::error("value", "boom"), Value::int(1))]),
        padded_map(vec![(Value::error("value", "other"), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::error("value", "boom"), Value::int(1))]),
        padded_map(vec![(Value::error("io", "boom"), Value::int(1))])
    );

    // Modules by (interpreter_id, identity) only: id/display differ freely.
    let module = |id: usize, display: &str, identity: &str, interp: u64| {
        Value::Module(Rc::new(ModuleVal {
            id,
            display: display.to_string(),
            identity: identity.to_string(),
            interpreter_id: interp,
        }))
    };
    assert_eq!(
        padded_map(vec![(module(1, "alpha", "mod.alpha", 7), Value::int(1))]),
        padded_map(vec![(module(99, "renamed", "mod.alpha", 7), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(module(1, "alpha", "mod.alpha", 7), Value::int(1))]),
        padded_map(vec![(module(1, "alpha", "mod.alpha", 8), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(module(1, "alpha", "mod.alpha", 7), Value::int(1))]),
        padded_map(vec![(module(1, "alpha", "mod.beta", 7), Value::int(1))])
    );

    // Type values by allocation identity, not by name.
    let record_type = || {
        Value::RecordType(Rc::new(RecordTypeVal::new("Point", vec!["x".to_string()])))
    };
    let shared_type = record_type();
    assert_eq!(
        padded_map(vec![(shared_type.clone(), Value::int(1))]),
        padded_map(vec![(shared_type, Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(record_type(), Value::int(1))]),
        padded_map(vec![(record_type(), Value::int(1))])
    );

    // Functions by allocation identity, even with identical contents.
    let vm_function = || {
        Value::VmFunction(Rc::new(VmFunctionVal {
            name: Some(Rc::from("f")),
            proto_id: 0,
            captures: Captures::Empty,
            module_id: 0,
            module_identity: None,
            interpreter_id: 0,
        }))
    };
    let shared_fn = vm_function();
    assert_eq!(
        padded_map(vec![(shared_fn.clone(), Value::int(1))]),
        padded_map(vec![(shared_fn, Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(vm_function(), Value::int(1))]),
        padded_map(vec![(vm_function(), Value::int(1))])
    );

    // Cells and tasks by allocation, never by interior or id label.
    let cell = Value::cell(Value::int(1));
    assert_eq!(
        padded_map(vec![(cell.clone(), Value::int(1))]),
        padded_map(vec![(cell, Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::cell(Value::int(1)), Value::int(1))]),
        padded_map(vec![(Value::cell(Value::int(1)), Value::int(1))])
    );
    let task = Value::task(7);
    assert_eq!(
        padded_map(vec![(task.clone(), Value::int(1))]),
        padded_map(vec![(task, Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::task(7), Value::int(1))]),
        padded_map(vec![(Value::task(7), Value::int(1))])
    );
    assert_ne!(
        padded_map(vec![(Value::task(7), Value::int(1))]),
        padded_map(vec![(Value::channel(7), Value::int(1))])
    );

    // Channels by shared-core identity: a rematerialized handle (new
    // Rc wrapper, same Arc) matches; a fresh channel with the same
    // id does not.
    let channel = Value::channel(7);
    let rematerialized =
        Value::channel_with_shared(channel.as_channel_shared().expect("channel core"));
    assert_eq!(
        padded_map(vec![(channel.clone(), Value::str("q"))]),
        padded_map(vec![(rematerialized, Value::str("q"))])
    );
    assert_eq!(
        value_equality_hash(&channel),
        value_equality_hash(&Value::channel_with_shared(
            channel.as_channel_shared().unwrap()
        ))
    );
    assert_ne!(
        padded_map(vec![(channel, Value::str("q"))]),
        padded_map(vec![(Value::channel(7), Value::str("q"))])
    );
}


#[test]
fn map_equality_nested_maps_and_duplicate_inner_maps() {
    let inner_a = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::str("k"), Value::float(2.0)),
    ]);
    let inner_b = raw_map(vec![
        (Value::str("k"), Value::float(2.0)),
        (Value::int(1), Value::str("a")),
    ]);
    assert_eq!(inner_a, inner_b);
    let inner_mixed = raw_map(vec![
        (Value::str("k"), Value::int(2)),
        (Value::float(1.0), Value::str("a")),
    ]);
    assert_ne!(inner_a, inner_mixed);

    // Normalized nested maps as keys hash order-insensitively.
    let outer_a = padded_map(vec![(inner_a.clone(), Value::int(1))]);
    let outer_b = padded_map(vec![(inner_b.clone(), Value::int(1))]);
    assert_eq!(outer_a, outer_b);
    assert_eq!(
        maps_equal_indexed(outer_a.map_pairs().unwrap(), outer_b.map_pairs().unwrap()),
        Some(true)
    );

    // Nested maps inside list/record values compare by the same rules.
    assert_eq!(
        padded_map(vec![(Value::str("k"), Value::list(vec![inner_a.clone()]))]),
        padded_map(vec![(Value::str("k"), Value::list(vec![inner_b.clone()]))])
    );
    let box_typ = Rc::new(RecordTypeVal::new("Box", vec!["m".to_string()]));
    let record_with = |inner: Value| {
        Value::Record(Rc::new(RecordVal {
            typ: box_typ.clone(),
            fields: vec![inner],
        }))
    };
    assert_eq!(
        padded_map(vec![(Value::str("k"), record_with(inner_a.clone()))]),
        padded_map(vec![(Value::str("k"), record_with(inner_b.clone()))])
    );

    // Duplicate-key inner maps: equality is asymmetric (see the
    // hash contract). [(1,a),(1,a)] == [(1,a),(2,b)] because every
    // left entry matches the right map's first entry for key 1, but
    // the converse fails on the unmatched key 2. As outer KEYS the
    // lookup direction is b_key == a_key, preserving the asymmetry;
    // these keys are not indexable, so the exact linear scan decides.
    let inner_dup = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::int(1), Value::str("a")),
    ]);
    let inner_wide = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::int(2), Value::str("b")),
    ]);
    assert_eq!(inner_dup, inner_wide);
    assert_ne!(inner_wide, inner_dup);
    let outer_wide_key = padded_map(vec![(inner_wide.clone(), Value::int(1))]);
    let outer_dup_key = padded_map(vec![(inner_dup.clone(), Value::int(1))]);
    assert_eq!(outer_wide_key, outer_dup_key);
    assert_ne!(outer_dup_key, outer_wide_key);
    assert_eq!(
        maps_equal_indexed(
            outer_wide_key.map_pairs().unwrap(),
            outer_dup_key.map_pairs().unwrap()
        ),
        None,
        "duplicate inner map keys must fall back to the linear scan"
    );

    // A shadowed NaN entry: the clean map equals the shadow map, not
    // vice versa, again preserved through outer-key lookup direction.
    let inner_shadow_nan = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::int(1), nan()),
    ]);
    let inner_clean = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::int(1), Value::str("a")),
    ]);
    assert_eq!(inner_clean, inner_shadow_nan);
    assert_ne!(inner_shadow_nan, inner_clean);
    let outer_shadow = padded_map(vec![(inner_shadow_nan, Value::int(1))]);
    let outer_clean = padded_map(vec![(inner_clean, Value::int(1))]);
    assert_eq!(outer_shadow, outer_clean);
    assert_ne!(outer_clean, outer_shadow);

    // As map VALUES the comparison is also right == left: the
    // matched other-side value must equal this side's value.
    assert_eq!(
        padded_map(vec![(Value::str("k"), inner_wide.clone())]),
        padded_map(vec![(Value::str("k"), inner_dup.clone())])
    );
    assert_ne!(
        padded_map(vec![(Value::str("k"), inner_dup)]),
        padded_map(vec![(Value::str("k"), inner_wide)])
    );
}


#[test]
fn map_equality_host_keys_use_descriptor_equality() {
    use crate::host::HostType;

    struct EqBox {
        v: i64,
    }
    fn eq_box_eq(a: &EqBox, b: &EqBox) -> bool {
        a.v == b.v
    }
    fn eq_box_hash(b: &EqBox) -> u64 {
        b.v as u64
    }

    let descriptor = HostType::<EqBox>::new("eqbox")
        .value_equality(eq_box_eq, eq_box_hash)
        .build()
        .expect("eqbox descriptor");
    let a_host = descriptor.wrap(EqBox { v: 3 }).expect("wrap a");
    let b_host = descriptor.wrap(EqBox { v: 3 }).expect("wrap b");
    let c_host = descriptor.wrap(EqBox { v: 4 }).expect("wrap c");
    assert_eq!(a_host, b_host);
    assert_ne!(a_host, c_host);
    // Host keys are never indexed (descriptor eq / shared-resource
    // identity cannot be hashed provably); padded maps above the
    // threshold still compare exactly via the linear fallback.
    assert_eq!(value_equality_hash(&a_host), None);
    let map_a = padded_map(vec![(a_host.clone(), Value::str("x"))]);
    let map_b = padded_map(vec![(b_host, Value::str("x"))]);
    let map_c = padded_map(vec![(c_host, Value::str("x"))]);
    assert_eq!(map_a, map_b);
    assert_eq!(map_b, map_a);
    assert_ne!(map_a, map_c);
    assert_eq!(
        maps_equal_indexed(map_a.map_pairs().unwrap(), map_b.map_pairs().unwrap()),
        None
    );
    assert_ne!(map_a, padded_map(vec![(Value::str("x"), Value::str("x"))]));

    // Shared-resource identity without any declared value equality:
    // two handles to the same shared resource are equal keys, a
    // distinct resource is not.
    struct SharedBox {
        _v: i64,
    }
    let shared_descriptor = HostType::<SharedBox>::new("sharedbox")
        .shared()
        .build()
        .expect("shared descriptor");
    let handle = shared_descriptor
        .make_shared_handle(SharedBox { _v: 1 })
        .expect("shared handle");
    let h1 = handle.to_value();
    let h2 = handle.clone().to_value();
    assert_eq!(h1, h2);
    let other_handle = shared_descriptor
        .make_shared_handle(SharedBox { _v: 1 })
        .expect("other shared handle");
    let map_h1 = padded_map(vec![(h1, Value::int(5))]);
    let map_h2 = padded_map(vec![(h2, Value::int(5))]);
    let map_other = padded_map(vec![(other_handle.to_value(), Value::int(5))]);
    assert_eq!(map_h1, map_h2);
    assert_ne!(map_h1, map_other);
}


#[test]
fn map_equality_at_scale_uses_indexed_path() {
    const SMALL: usize = 512;
    const LARGE: usize = 4096;
    // Distinct string keys, reversed on one side, exercising the
    // indexed equality path rather than O(N^2) linear lookups.
    let build = |n: usize| {
        let a = raw_map(
            (0..n)
                .map(|i| (Value::str_owned(format!("key{i}")), Value::int(i as i64)))
                .collect(),
        );
        let mut b_pairs: Vec<(Value, Value)> = (0..n)
            .map(|i| (Value::str_owned(format!("key{i}")), Value::int(i as i64)))
            .collect();
        b_pairs.reverse();
        (a, raw_map(b_pairs))
    };
    let (small_a, small_b) = build(SMALL);
    let (large_a, large_b) = build(LARGE);
    assert_eq!(small_a, small_b);
    assert_eq!(large_a, large_b);
    // The indexed path is what runs here (not the linear fallback).
    assert_eq!(
        maps_equal_indexed(large_a.map_pairs().unwrap(), large_b.map_pairs().unwrap()),
        Some(true)
    );
}
