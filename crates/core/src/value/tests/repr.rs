use super::*;


#[test]
fn number_display_exact_and_float_cases() {
    assert_eq!(Number::Int(i64::MAX).to_string(), "9223372036854775807");
    assert_eq!(Number::Int(i64::MIN).to_string(), "-9223372036854775808");
    assert_eq!(Number::Int(0).to_string(), "0");
    assert_eq!(Number::Float(0.0).to_string(), "0");
    assert_eq!(Number::Float(-0.0).to_string(), "0");
    assert_eq!(Number::Float(2.0).to_string(), "2");
    assert_eq!(Number::Float(-3.0).to_string(), "-3");
    assert_eq!(Number::Float(1.5).to_string(), "1.5");
    assert_eq!(Number::Float(1e20).to_string(), "100000000000000000000");
    assert_eq!(Number::Float(f64::INFINITY).to_string(), "inf");
    assert_eq!(Number::Float(f64::NEG_INFINITY).to_string(), "-inf");
    assert_eq!(Number::Float(f64::NAN).to_string(), "NaN");
}


#[test]
fn number_writers_match_display_byte_for_byte() {
    // Equivalence corpus: every entry pins the canonical decimal
    // spelling (Rust Display spellings: integral floats carry no
    // trailing .0, large/small magnitudes are full decimal digits,
    // never exponent form), and asserts the direct writers --
    // Number Display, Value Display, and write_number into an
    // existing String -- produce identical bytes with no
    // intermediate String.
    let cases: [(Number, &str); 22] = [
        (Number::Int(i64::MAX), "9223372036854775807"),
        (Number::Int(i64::MIN), "-9223372036854775808"),
        (Number::Int(0), "0"),
        (Number::Int(-1), "-1"),
        (Number::Int(1), "1"),
        (Number::Int(1234567), "1234567"),
        (Number::Float(0.0), "0"),
        (Number::Float(-0.0), "0"),
        (Number::Float(1.0), "1"),
        (Number::Float(2.0), "2"),
        (Number::Float(-3.0), "-3"),
        (Number::Float(1.5), "1.5"),
        (Number::Float(-1.5), "-1.5"),
        (Number::Float(0.1), "0.1"),
        (Number::Float(1e-6), "0.000001"),
        (Number::Float(1e-7), "0.0000001"),
        (Number::Float(1e20), "100000000000000000000"),
        (Number::Float(-1e20), "-100000000000000000000"),
        (Number::Float(1234567.0), "1234567"),
        (Number::Float(f64::INFINITY), "inf"),
        (Number::Float(f64::NEG_INFINITY), "-inf"),
        (Number::Float(f64::NAN), "NaN"),
    ];
    for (n, expected) in cases {
        assert_eq!(n.to_string(), expected, "Display for Number ({n:?})");
        assert_eq!(format!("{}", n), expected, "format! Number ({n:?})");
        assert_eq!(
            Value::Number(n).to_string(),
            expected,
            "Display for Value::Number ({n:?})"
        );
        let mut direct = String::from("x=");
        write_number(&mut direct, n).unwrap();
        direct.push(';');
        assert_eq!(direct, format!("x={expected};"), "write_number ({n:?})");
    }
}


#[test]
fn strval_metadata_inline_heap_cache_and_equality() {
    // is_ascii is cached at construction and char_len is cached on
    // first use, across the inline/heap boundary
    // (16 bytes) and for both storage forms.
    let inline_non_ascii = StrVal::from_borrowed("é".repeat(8).as_str()); // 16 bytes
    assert!(!inline_non_ascii.is_ascii());
    assert_eq!(inline_non_ascii.byte_len(), 16);
    assert_eq!(inline_non_ascii.char_len(), 8);
    assert_eq!(inline_non_ascii.char_len(), 8, "cached scalar count must be stable");
    let heap_non_ascii = StrVal::from_borrowed("é".repeat(9).as_str()); // 18 bytes
    assert!(!heap_non_ascii.is_ascii());
    assert_eq!(heap_non_ascii.char_len(), 9);
    assert_eq!(heap_non_ascii.char_len(), 9);
    let heap_ascii = StrVal::from_owned("a".repeat(100));
    assert!(heap_ascii.is_ascii());
    assert_eq!(heap_ascii.char_len(), 100);
    let empty = StrVal::from_borrowed("");
    assert!(empty.is_ascii());
    assert_eq!(empty.char_len(), 0);
    // Inline and heap forms of identical content compare/hash
    // equal, and Values built either way are equal with equal
    // value_equality_hash (map-key contract).
    let text = "héllo wörld, thïs is a longer string";
    let borrowed = Value::str(text);
    let owned = Value::str_owned(String::from(text));
    assert_eq!(borrowed, owned);
    assert_eq!(value_equality_hash(&borrowed), value_equality_hash(&owned));
    assert_eq!(StrVal::from_borrowed(text), StrVal::from_owned(String::from(text)));
    assert_eq!(format!("{}", borrowed), text);
    assert_eq!(borrowed.repr(), format!("{text:?}"));
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Value>(), 24, "Value size must stay 24 bytes under Rc<StrVal>");
    println!("size_of::<Value>()={} size_of::<StrVal>()={}", std::mem::size_of::<Value>(), std::mem::size_of::<StrVal>());
}

#[test]
fn char_str_caches_ascii_and_falls_back_for_non_ascii() {
    // Every ASCII scalar (including NUL and DEL) round-trips to
    // exactly that one-char string, and two calls for the same
    // ASCII char on this thread share the one cached payload
    // (Rc::ptr_eq), which is what makes warmed indexing /
    // iteration allocation-free per char. This test runs
    // on a single harness thread, so the thread-local cache it
    // observes is its own.
    for code in 0u8..=0x7f {
        let ch = code as char;
        let first = Value::char_str(ch);
        let second = Value::char_str(ch);
        assert_eq!(first, Value::str(&ch.to_string()), "char_str({code:?})");
        match (&first, &second) {
            (Value::Str(a), Value::Str(b)) => {
                assert!(Rc::ptr_eq(a, b), "ASCII char {code} must share its cached payload")
            }
            other => panic!("expected strings, got {other:?}"),
        }
    }
    // Distinct ASCII chars never share a payload (no aliasing of
    // different contents), and non-ASCII scalars are exact but
    // uncached: each call returns a fresh payload, so the cache
    // stays bounded at the 128 ASCII entries per thread.
    let a = Value::char_str('a');
    let b = Value::char_str('b');
    match (&a, &b) {
        (Value::Str(x), Value::Str(y)) => assert!(!Rc::ptr_eq(x, y)),
        other => panic!("expected strings, got {other:?}"),
    }
    for ch in ['\u{e9}', '\u{20ac}', '\u{1f600}', '\u{301}'] {
        let first = Value::char_str(ch);
        let second = Value::char_str(ch);
        assert_eq!(first, second);
        assert_eq!(first, Value::str(&ch.to_string()));
        match (&first, &second) {
            (Value::Str(x), Value::Str(y)) => {
                assert!(!Rc::ptr_eq(x, y), "non-ASCII {ch:?} must not be cached")
            }
            other => panic!("expected strings, got {other:?}"),
        }
    }
}


#[test]
fn repr_and_display_byte_for_byte_containers_and_leaves() {
    // Leaves: repr and Display agree except strings and errors,
    // whose nested (quoted) and top-level (raw) forms differ.
    assert_eq!(Value::None.repr(), "none");
    assert_eq!(format!("{}", Value::None), "none");
    assert_eq!(Value::Bool(true).repr(), "true");
    assert_eq!(Value::int(-3).repr(), "-3");
    assert_eq!(Value::float(1.5).repr(), "1.5");
    assert_eq!(Value::Builtin("print".to_string()).repr(), "<builtin print>");
    assert_eq!(format!("{}", Value::BuiltinRef("print")), "<builtin print>");
    let record_type = Value::RecordType(Rc::new(RecordTypeVal::new("Point", vec!["x".to_string()])));
    assert_eq!(record_type.repr(), "<record Point>");
    assert_eq!(format!("{}", record_type), "<record Point>");
    let enum_type = Value::EnumType(Rc::new(EnumTypeVal::new("Shape", vec![])));
    assert_eq!(format!("{}", enum_type), "<enum Shape>");
    let module = Value::Module(Rc::new(ModuleVal {
        id: 0,
        display: "foo".to_string(),
        identity: "foo".to_string(),
        interpreter_id: 0,
    }));
    assert_eq!(module.repr(), "<module foo>");

    // Strings: Display is raw; repr (and any nested rendering) is
    // the {:?}-quoted, escaped form.
    let text = "a\"b\\c\nd\te\u{1}€";
    let string = Value::str(text);
    assert_eq!(format!("{}", string), text);
    assert_eq!(string.repr(), "\"a\\\"b\\\\c\\nd\\te\\u{1}€\"");
    assert_eq!(
        Value::list(vec![string.clone()]).repr(),
        "[\"a\\\"b\\\\c\\nd\\te\\u{1}€\"]"
    );
    assert_eq!(format!("{}", Value::list(vec![string])), "[\"a\\\"b\\\\c\\nd\\te\\u{1}€\"]");

    // Empty containers.
    assert_eq!(Value::list(vec![]).repr(), "[]");
    assert_eq!(raw_map(vec![]).repr(), "{}");
    assert_eq!(record_value("Empty", &[], vec![]).repr(), "Empty {}");
    assert_eq!(enum_value("Shape", "None", vec![]).repr(), "Shape.None");
    assert_eq!(format!("{}", enum_value("Shape", "None", vec![])), "Shape.None");

    // Lists and maps: ", " between members, ": " in pairs, members
    // (map keys included) rendered in repr form, in stored order.
    let list = Value::list(vec![
        Value::int(1),
        Value::str("x"),
        Value::list(vec![Value::Bool(true), Value::None]),
        Value::cell(Value::int(9)),
    ]);
    assert_eq!(list.repr(), "[1, \"x\", [true, none], <cell>]");
    assert_eq!(format!("{}", list), "[1, \"x\", [true, none], <cell>]");
    let map = Value::map(vec![
        (Value::int(1), Value::str("b")),
        (Value::str("k"), Value::list(vec![Value::int(2)])),
        (Value::task(4), Value::channel(5)),
    ])
    .expect("valid map");
    assert_eq!(map.repr(), "{1: \"b\", \"k\": [2], <task>: <channel>}");
    assert_eq!(format!("{}", map), "{1: \"b\", \"k\": [2], <task>: <channel>}");

    // Records and enums: declaration field order, never sorted.
    let record = record_value("Point", &["y", "x"], vec![Value::int(2), Value::int(1)]);
    assert_eq!(record.repr(), "Point { y: 2, x: 1 }");
    assert_eq!(format!("{}", record), "Point { y: 2, x: 1 }");
    // Zip semantics pinned: the shorter of declared names and stored
    // values bounds the rendered fields.
    assert_eq!(record_value("R", &["a", "b", "c"], vec![Value::int(1)]).repr(), "R { a: 1 }");
    assert_eq!(
        record_value("R", &["a"], vec![Value::int(1), Value::int(2)]).repr(),
        "R { a: 1 }"
    );
    let enum_val = enum_value(
        "Shape",
        "Rect",
        vec![("h", Value::int(3)), ("w", Value::str("wide"))],
    );
    assert_eq!(enum_val.repr(), "Shape.Rect { h: 3, w: \"wide\" }");
    assert_eq!(format!("{}", enum_val), "Shape.Rect { h: 3, w: \"wide\" }");
    if let Value::EnumValue(ev) = &enum_val {
        assert_eq!(ev.render(), "Shape.Rect { h: 3, w: \"wide\" }");
    }
    let nested = Value::list(vec![enum_val, record_value("P", &["p"], vec![Value::task(1)])]);
    assert_eq!(nested.repr(), "[Shape.Rect { h: 3, w: \"wide\" }, P { p: <task> }]");
    assert_eq!(format!("{}", nested), "[Shape.Rect { h: 3, w: \"wide\" }, P { p: <task> }]");

    // Errors: repr quotes kind and message with {:?}; Display is
    // the raw message. Nested errors use the repr form.
    let error = Value::error("va\"l", "mes\nsage");
    assert_eq!(error.repr(), "error(\"va\\\"l\", \"mes\\nsage\")");
    assert_eq!(format!("{}", error), "mes\nsage");
    assert_eq!(
        Value::list(vec![error]).repr(),
        "[error(\"va\\\"l\", \"mes\\nsage\")]"
    );

    // Atomic cells/tasks/channels stay opaque in every container.
    let opaque = record_value(
        "Box",
        &["cell", "task", "channel"],
        vec![Value::cell(Value::int(1)), Value::task(2), Value::channel(3)],
    );
    assert_eq!(opaque.repr(), "Box { cell: <cell>, task: <task>, channel: <channel> }");
    assert_eq!(format!("{}", opaque), "Box { cell: <cell>, task: <task>, channel: <channel> }");
}


#[test]
fn bytes_repr_and_display_escape_exactly() {
    assert_eq!(bytes_repr(&[]), "b\"\"");
    assert_eq!(bytes_repr(b"hi ~"), "b\"hi ~\"");
    assert_eq!(bytes_repr(&[b'\n', b'\r', b'\t', 92, b'"']), "b\"\\n\\r\\t\\\\\\\"\"");
    assert_eq!(
        bytes_repr(&[0x00, 0x1f, 0x7f, 0x80, 0xff, 0x0b]),
        "b\"\\x00\\x1f\\x7f\\x80\\xff\\x0b\""
    );
    // Every byte: 5 two-char escapes, the other 93 printable bytes
    // verbatim, and the remaining 158 bytes as four-char \xNN
    // (lowercase hex).
    let all: Vec<u8> = (0u8..=255).collect();
    let text = bytes_repr(&all);
    assert_eq!(text.len(), 3 + 5 * 2 + 93 + 158 * 4);
    assert!(text.starts_with("b\"\\x00\\x01"));
    assert!(text.ends_with("\\xfe\\xff\""));
    // Value repr and Display are the identical bytes text, nested too.
    let value = Value::bytes(vec![0x00, b'a', b'\n']);
    assert_eq!(value.repr(), "b\"\\x00a\\n\"");
    assert_eq!(format!("{}", value), "b\"\\x00a\\n\"");
    assert_eq!(Value::list(vec![value]).repr(), "[b\"\\x00a\\n\"]");
    let mut sink = String::new();
    write_bytes_repr(&[0x00, b'a'], &mut sink).unwrap();
    assert_eq!(sink, "b\"\\x00a\"");
}


#[test]
fn deep_mixed_containers_repr_exact() {
    const DEPTH: usize = 600;
    let mut v = Value::int(7);
    let mut expected = "7".to_string();
    for i in 0..DEPTH {
        match i % 4 {
            0 => {
                v = Value::list(vec![v]);
                expected = format!("[{}]", expected);
            }
            1 => {
                v = raw_map(vec![(Value::str("k"), v)]);
                expected = format!("{{\"k\": {}}}", expected);
            }
            2 => {
                v = record_value("R", &["f"], vec![v]);
                expected = format!("R {{ f: {} }}", expected);
            }
            _ => {
                v = enum_value("E", "V", vec![("f", v)]);
                expected = format!("E.V {{ f: {} }}", expected);
            }
        }
    }
    assert_eq!(v.repr(), expected);
    assert_eq!(format!("{}", v), expected);
}


#[test]
fn deep_unary_nesting_repr_is_linear_exact_and_streaming() {
    const DEPTH: usize = 100_000;
    // The writer itself uses a heap worklist, so this thread's large
    // stack only serves the recursive drop of the deeply
    // nested Value at the end of the closure.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            let mut v = Value::int(1);
            for _ in 0..DEPTH {
                v = Value::list(vec![v]);
            }
            let expected = format!("{}1{}", "[".repeat(DEPTH), "]".repeat(DEPTH));
            let out = v.repr();
            assert_eq!(out, expected);
            assert_eq!(format!("{}", v), expected);
            // Deterministic linear-work evidence: a counting sink
            // receives each output byte exactly once, in O(DEPTH)
            // write calls, however deep the nesting.
            let mut counting = CountingWriter { bytes: 0, calls: 0 };
            write_repr(&v, &mut counting).unwrap();
            assert_eq!(counting.bytes, expected.len());
            assert!(
                counting.calls <= 4 * DEPTH + 16,
                "sink calls must be linear in depth, got {} for depth {DEPTH}",
                counting.calls
            );
            // Streaming: a capped sink aborts the walk after its
            // limit instead of receiving a fully materialized repr.
            let mut capped = CappedWriter { out: String::new(), chars: 0, limit: 41 };
            assert!(write_repr(&v, &mut capped).is_err());
            assert_eq!(capped.out, "[".repeat(41));
        })
        .expect("spawn deep-nesting thread")
        .join()
        .expect("deep-nesting thread panicked");
}
