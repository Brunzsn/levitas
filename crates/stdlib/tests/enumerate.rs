//! Exact-semantics tests for the `enumerate` builtin: pair contents and
//! order for every input kind, empty inputs, the exact wrong-type error,
//! and independence of the returned pair lists from the source and from
//! each other.

use levitas_core::value::pair_record;
use levitas_core::Value;
use levitas_stdlib::call_builtin;

fn enumerate(arg: &Value) -> Value {
    call_builtin("enumerate", &[arg.clone()], 1, &[]).expect("enumerate")
}

fn pair(i: i64, v: Value) -> Value {
    pair_record(Value::int(i), v)
}

/// Mutate the Pair record at `index` in place (its Rc must be unique: the
/// Pair records are fresh allocations owned only by the result) and return
/// nothing; callers assert the source and the other pairs are untouched.
fn mutate_pair(result: &mut Value, index: usize, mutate: impl FnOnce(&mut Vec<Value>)) {
    let Value::List(outer) = result else { panic!("result is not a list: {result:?}") };
    let outer = std::rc::Rc::get_mut(outer).expect("outer list Rc must be unique");
    let Value::Record(pair_rc) = &mut outer[index] else { panic!("pair {index} is not a Pair record") };
    assert_eq!(pair_rc.typ.name(), "Pair");
    let pair_vec = std::rc::Rc::get_mut(pair_rc).expect("pair record Rc must be unique");
    mutate(&mut pair_vec.fields);
}

#[test]
fn enumerate_list_exact_pairs_in_order() {
    let list = Value::list(vec![
        Value::int(10),
        Value::str("x"),
        Value::Bool(true),
        Value::list(vec![Value::int(1), Value::int(2)]),
    ]);
    let expected = Value::list(vec![
        pair(0, Value::int(10)),
        pair(1, Value::str("x")),
        pair(2, Value::Bool(true)),
        pair(3, Value::list(vec![Value::int(1), Value::int(2)])),
    ]);
    assert_eq!(enumerate(&list), expected);
}

#[test]
fn enumerate_string_chars_including_multibyte() {
    // 1-byte, 2-byte, 3-byte and 4-byte Unicode scalars, plus ASCII.
    let text = Value::str("a\u{e9}\u{20ac}\u{1f600}b");
    let expected = Value::list(vec![
        pair(0, Value::str("a")),
        pair(1, Value::str("\u{e9}")),
        pair(2, Value::str("\u{20ac}")),
        pair(3, Value::str("\u{1f600}")),
        pair(4, Value::str("b")),
    ]);
    let result = enumerate(&text);
    assert_eq!(result, expected);
    // Each element is exactly one Unicode scalar char, however many
    // UTF-8 bytes that char occupies in the source.
    let Value::List(pairs) = &result else { panic!("not a list") };
    for p in pairs.iter() {
        let Value::Record(pair) = p else { panic!("pair is not a Pair record: {p:?}") };
        let Value::Str(s) = &pair.fields[1] else { panic!("char is not a string: {p:?}") };
        assert_eq!(s.chars().count(), 1, "pair element {s:?} is not one char");
    }
    assert_eq!(
        enumerate(&Value::str("abcdefghij")).repr(),
        "[Pair { first: 0, second: \"a\" }, Pair { first: 1, second: \"b\" }, Pair { first: 2, second: \"c\" }, Pair { first: 3, second: \"d\" }, Pair { first: 4, second: \"e\" }, Pair { first: 5, second: \"f\" }, Pair { first: 6, second: \"g\" }, Pair { first: 7, second: \"h\" }, Pair { first: 8, second: \"i\" }, Pair { first: 9, second: \"j\" }]"
    );
}

#[test]
fn enumerate_bytes_as_ints() {
    let bytes = Value::bytes(vec![0, 97, 98, 255]);
    let expected = Value::list(vec![
        pair(0, Value::int(0)),
        pair(1, Value::int(97)),
        pair(2, Value::int(98)),
        pair(3, Value::int(255)),
    ]);
    assert_eq!(enumerate(&bytes), expected);
    assert!(enumerate(&Value::bytes(b"abcdefghijklmnopqrstuvwxyz012345".to_vec())).repr().starts_with("[Pair { first: 0, second: 97 }, Pair { first: 1, second: 98 }, Pair { first: 2, second: 99 },"));
}

#[test]
fn enumerate_map_yields_keys_only_in_insertion_order() {
    let map = Value::map(vec![
        (Value::str("b"), Value::int(1)),
        (Value::int(1), Value::str("one")),
        (Value::str("a"), Value::Bool(true)),
    ])
    .expect("map");
    // Values are ignored; keys keep insertion order.
    let expected = Value::list(vec![
        pair(0, Value::str("b")),
        pair(1, Value::int(1)),
        pair(2, Value::str("a")),
    ]);
    assert_eq!(enumerate(&map), expected);
}

#[test]
fn enumerate_empty_inputs_all_kinds() {
    let empty = Value::list(vec![]);
    assert_eq!(enumerate(&empty), empty);
    assert_eq!(enumerate(&Value::str("")), Value::list(vec![]));
    assert_eq!(enumerate(&Value::bytes(vec![])), Value::list(vec![]));
    assert_eq!(enumerate(&Value::map(vec![]).expect("empty map")), Value::list(vec![]));
}

#[test]
fn enumerate_wrong_type_and_arity_errors_are_exact() {
    let e = call_builtin("enumerate", &[Value::int(5)], 7, &[]).unwrap_err();
    assert_eq!(e.kind(), "type");
    assert_eq!(e.msg(), "enumerate() expects a list, string, map or bytes, got int");
    assert_eq!(e.line(), 7);

    let e = call_builtin("enumerate", &[Value::Bool(true)], 3, &[]).unwrap_err();
    assert_eq!((e.kind(), e.msg(), e.line()), ("type", "enumerate() expects a list, string, map or bytes, got bool", 3));

    let e = call_builtin("enumerate", &[], 4, &[]).unwrap_err();
    assert_eq!((e.kind(), e.msg(), e.line()), ("arity", "enumerate() expects 1 argument(s), got 0", 4));
}

#[test]
fn returned_pairs_are_independent_of_source_and_each_other() {
    // List source: rewriting and extending one pair changes neither the
    // source list nor the other pairs.
    let list = Value::list(vec![Value::int(10), Value::int(20), Value::str("x")]);
    let mut result = enumerate(&list);
    mutate_pair(&mut result, 0, |p| {
        p[0] = Value::int(99);
        p[1] = Value::str("changed");
    });
    assert_eq!(list, Value::list(vec![Value::int(10), Value::int(20), Value::str("x")]));
    let expected = Value::list(vec![
        pair(99, Value::str("changed")),
        pair(1, Value::int(20)),
        pair(2, Value::str("x")),
    ]);
    assert_eq!(result, expected);

    // String source: replacing one pair's char leaves the source and the
    // other pairs untouched.
    let text = Value::str("ab");
    let mut result = enumerate(&text);
    mutate_pair(&mut result, 1, |p| {
        p[1] = Value::str("z");
    });
    assert_eq!(text, Value::str("ab"));
    assert_eq!(result, Value::list(vec![pair(0, Value::str("a")), pair(1, Value::str("z"))]));

    // Bytes source: same independence for the pair slots.
    let bytes = Value::bytes(vec![97, 98]);
    let mut result = enumerate(&bytes);
    mutate_pair(&mut result, 0, |p| {
        p[1] = Value::int(0);
    });
    assert_eq!(bytes, Value::bytes(vec![97, 98]));
    assert_eq!(
        result,
        Value::list(vec![
            pair(0, Value::int(0)),
            pair(1, Value::int(98)),
        ])
    );

    // Map source: mutating a pair's key slot leaves the map's keys and
    // values untouched.
    let map = Value::map(vec![
        (Value::str("k1"), Value::int(1)),
        (Value::str("k2"), Value::int(2)),
    ])
    .expect("map");
    let mut result = enumerate(&map);
    mutate_pair(&mut result, 0, |p| {
        p[1] = Value::str("nope");
    });
    assert_eq!(
        map,
        Value::map(vec![
            (Value::str("k1"), Value::int(1)),
            (Value::str("k2"), Value::int(2)),
        ])
        .expect("map")
    );
    assert_eq!(
        result,
        Value::list(vec![
            pair(0, Value::str("nope")),
            pair(1, Value::str("k2")),
        ])
    );
}