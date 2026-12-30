use super::*;


#[test]
fn exact_mixed_equality() {
    let big = Number::Int(9007199254740993);
    let big_f = Number::Float(9007199254740992.0);
    assert!(!numbers_eq(big, big_f));
    assert!(numbers_eq(big, big));
    assert!(numbers_eq(Number::Int(1), Number::Float(1.0)));
    assert!(numbers_eq(Number::Float(1.0), Number::Int(1)));
    assert!(numbers_eq(Number::Float(-0.0), Number::Int(0)));
    assert!(numbers_eq(Number::Float(-0.0), Number::Float(0.0)));
    assert!(!numbers_eq(Number::Float(f64::NAN), Number::Float(f64::NAN)));
    assert!(!numbers_eq(Number::Int(i64::MAX), Number::Float(9223372036854775808.0)));
    assert!(numbers_eq(Number::Int(i64::MIN), Number::Float(-9223372036854775808.0)));
    assert!(!numbers_eq(Number::Int(1), Number::Float(1.5)));
    assert!(!numbers_eq(Number::Int(1), Number::Float(f64::INFINITY)));
}


#[test]
fn exact_mixed_ordering() {
    let big = Number::Int(9007199254740993);
    let big_f = Number::Float(9007199254740992.0);
    assert_eq!(numbers_cmp(big, big_f), Some(Ordering::Greater));
    assert_eq!(numbers_cmp(big_f, big), Some(Ordering::Less));
    assert_eq!(numbers_cmp(Number::Int(1), Number::Float(1.5)), Some(Ordering::Less));
    assert_eq!(numbers_cmp(Number::Int(-1), Number::Float(-1.5)), Some(Ordering::Greater));
    assert_eq!(numbers_cmp(Number::Float(-1.5), Number::Int(-1)), Some(Ordering::Less));
    assert_eq!(numbers_cmp(Number::Int(1), Number::Float(1.0)), Some(Ordering::Equal));
    assert_eq!(numbers_cmp(Number::Int(i64::MAX), Number::Float(9223372036854775808.0)), Some(Ordering::Less));
    assert_eq!(numbers_cmp(Number::Int(i64::MIN), Number::Float(-9223372036854775808.0)), Some(Ordering::Equal));
    assert_eq!(numbers_cmp(Number::Int(i64::MAX), Number::Float(f64::INFINITY)), Some(Ordering::Less));
    assert_eq!(numbers_cmp(Number::Float(f64::NEG_INFINITY), Number::Int(i64::MIN)), Some(Ordering::Less));
    assert_eq!(numbers_cmp(Number::Int(0), Number::Float(f64::NAN)), None);
    assert_eq!(numbers_cmp(Number::Float(f64::NAN), Number::Float(1.0)), None);
}


#[test]
fn float_to_i64_bounds() {
    assert_eq!(float_to_i64(-9223372036854775808.0), Some(i64::MIN));
    assert_eq!(float_to_i64(9223372036854775808.0), None);
    assert_eq!(float_to_i64(1.5), None);
    assert_eq!(float_to_i64(f64::INFINITY), None);
    assert_eq!(float_to_i64(f64::NAN), None);
    assert_eq!(float_to_i64(-0.0), Some(0));
    assert_eq!(Number::Int(i64::MIN).to_i64(), Some(i64::MIN));
}


#[test]
fn task_handle_semantics() {
    let t = Value::task(7);
    let same = t.clone();
    let other = Value::task(7);
    assert_eq!(t.type_name(), "task");
    assert!(t.truthy());
    assert_eq!(format!("{}", t), "<task>");
    assert_eq!(t.repr(), "<task>");
    assert_eq!(format!("{:?}", TaskVal::new(7)), "<task>");
    assert!(format!("{:?}", t).contains("<task>"));
    assert_eq!(t, same);
    assert_ne!(t, other);
    assert_ne!(t, Value::channel(7));
    assert_eq!(Value::list(vec![t.clone()]).repr(), "[<task>]");
    let xs = Value::list(vec![t.clone()]);
    let ys = xs.clone();
    if let (Value::List(a), Value::List(b)) = (&xs, &ys) {
        assert!(matches!(&a[0], Value::Task(rc) if matches!(&b[0], Value::Task(rc2) if Rc::ptr_eq(rc, rc2))));
    } else {
        panic!("expected lists");
    }
    assert!(!contains_nan(&t));
    assert!(!contains_nan(&Value::list(vec![t.clone(), Value::channel(1)])));
    assert!(contains_nan(&Value::list(vec![t.clone(), nan()])));
    assert!(validate_map_key(&t, 1).is_ok());
    let m = Value::map(vec![(t.clone(), Value::int(1)), (Value::channel(7), Value::int(2))])
        .expect("task/channel are valid map keys");
    assert_eq!(m.repr(), "{<task>: 1, <channel>: 2}");
    let pairs = m.map_pairs().expect("map");
    assert_eq!(map_get(pairs, &same), Some(&Value::int(1)));
    assert_eq!(map_get(pairs, &other), None);
    assert_eq!(map_get(pairs, &Value::channel(7)), None);
    if let Value::Task(rc) = &t {
        assert_eq!(rc.id, 7);
    } else {
        panic!("expected task");
    }
}


#[test]
fn channel_handle_semantics() {
    let ch = Value::channel(3);
    let same = ch.clone();
    let other = Value::channel(3);
    assert_eq!(ch.type_name(), "channel");
    assert!(ch.truthy());
    assert_eq!(format!("{}", ch), "<channel>");
    assert_eq!(ch.repr(), "<channel>");
    assert_eq!(format!("{:?}", ChannelVal::new(3)), "<channel>");
    assert!(format!("{:?}", ch).contains("<channel>"));
    assert_eq!(ch, same);
    assert_ne!(ch, other);
    // Independently materialized handles wrapping the same shared core
    // are the same channel (identity is the Arc, not the Rc wrapper or id).
    let rematerialized = Value::channel_with_shared(ch.as_channel_shared().expect("channel shared core"));
    assert_eq!(ch, rematerialized);
    assert_ne!(rematerialized, other);
    if let (Value::Channel(a), Value::Channel(b)) = (&ch, &rematerialized) {
        assert!(std::sync::Arc::ptr_eq(a.shared(), b.shared()));
        assert!(!Rc::ptr_eq(a, b));
    } else { panic!("expected channels"); }
    assert_ne!(ch, Value::task(3));
    assert_eq!(Value::list(vec![ch.clone()]).repr(), "[<channel>]");
    assert!(!contains_nan(&ch));
    assert!(validate_map_key(&ch, 1).is_ok());
    let m = Value::map(vec![(ch.clone(), Value::str("q"))]).expect("channel is a valid map key");
    let pairs = m.map_pairs().expect("map");
    assert_eq!(map_get(pairs, &same), Some(&Value::str("q")));
    assert_eq!(map_get(pairs, &other), None);
    if let Value::Channel(rc) = &ch {
        assert_eq!(rc.id, 3);
    } else {
        panic!("expected channel");
    }
}


#[test]
fn record_field_lookup_linear_and_hashed_paths() {
    // Sizes straddling RECORD_LINEAR_FIELD_LIMIT (4): 0..=4 take
    // the linear scan, 5+ take the fast-hash index. Every
    // declared name resolves to its declaration index and
    // undeclared names (incl. empty and near-miss) miss.
    for n in [0usize, 1, 2, 4, 5, 8, 16, 64] {
        let fields: Vec<String> = (0..n).map(|i| format!("f{i}")).collect();
        let typ = RecordTypeVal::new("T", fields.clone());
        for (i, f) in fields.iter().enumerate() {
            assert_eq!(typ.field_position(f), Some(i), "n={n} field={f}");
        }
        assert_eq!(typ.field_position("nope"), None, "n={n}");
        assert_eq!(typ.field_position(""), None, "n={n}");
        assert_eq!(typ.field_position("f"), None, "n={n}");
        assert_eq!(typ.field_position("f9999"), None, "n={n}");
    }
    // Repeated declarations: first wins on BOTH paths.
    let dup_small = RecordTypeVal::new("D", vec!["x".into(), "x".into(), "y".into()]);
    assert_eq!(dup_small.field_position("x"), Some(0));
    assert_eq!(dup_small.field_position("y"), Some(2));
    let dup_large = RecordTypeVal::new(
        "D",
        vec!["x".into(), "a".into(), "b".into(), "c".into(), "x".into(), "y".into()],
    );
    assert_eq!(dup_large.field_position("x"), Some(0));
    assert_eq!(dup_large.field_position("y"), Some(5));
    assert_eq!(dup_large.field_position("z"), None);
    // Unicode and empty declared names resolve on both paths
    // (script identifiers are ASCII; host-built types may carry
    // any name, and the hasher mixes raw UTF-8 bytes).
    let uni_small = RecordTypeVal::new("U", vec!["café".into(), "π".into(), "".into()]);
    assert_eq!(uni_small.field_position("café"), Some(0));
    assert_eq!(uni_small.field_position("π"), Some(1));
    assert_eq!(uni_small.field_position(""), Some(2));
    let uni_large = RecordTypeVal::new(
        "U",
        vec![
            "a".into(),
            "café".into(),
            "naïve_α".into(),
            "フィールド".into(),
            "tail".into(),
            "".into(),
        ],
    );
    assert_eq!(uni_large.field_position("café"), Some(1));
    assert_eq!(uni_large.field_position("naïve_α"), Some(2));
    assert_eq!(uni_large.field_position("フィールド"), Some(3));
    assert_eq!(uni_large.field_position(""), Some(5));
    assert_eq!(uni_large.field_position("cafe"), None);
    // Nominal identity: two allocations with the same name and
    // fields are distinct types whose lookups agree.
    let a = Rc::new(RecordTypeVal::new("P", vec!["x".into()]));
    let b = Rc::new(RecordTypeVal::new("P", vec!["x".into()]));
    assert!(!Rc::ptr_eq(&a, &b));
    assert_eq!(a.field_position("x"), b.field_position("x"));
    let rec = Value::Record(Rc::new(RecordVal {
        typ: Rc::new(RecordTypeVal::new(
            "W",
            (0..8).map(|i| format!("f{i}")).collect(),
        )),
        fields: (0..8).map(|i| Value::int(i)).collect(),
    }));
    assert_eq!(rec.record_field_position("f7"), Some(7));
    assert_eq!(rec.record_field_position("f8"), None);
}


#[test]
fn descriptor_indexes_first_wins_and_enum_field_fallback() {
    // Record descriptor: first declaration wins for a repeated name.
    let typ = RecordTypeVal::new("R", vec!["x".to_string(), "x".to_string(), "y".to_string()]);
    assert_eq!(typ.field_position("x"), Some(0));
    assert_eq!(typ.field_position("y"), Some(2));
    assert_eq!(typ.field_position("z"), None);
    let wide_fields: Vec<String> = (0..64).map(|i| format!("f{i}")).collect();
    let wide_typ = RecordTypeVal::new("W", wide_fields.clone());
    for (index, name) in wide_fields.iter().enumerate() {
        assert_eq!(wide_typ.field_position(name), Some(index));
    }
    let rec = Value::Record(Rc::new(RecordVal {
        typ: Rc::new(RecordTypeVal::new("R", vec!["x".to_string(), "x".to_string(), "y".to_string()])),
        fields: vec![Value::int(1), Value::int(2), Value::int(3)],
    }));
    assert_eq!(rec.record_field_position("y"), Some(2));
    assert_eq!(rec.record_field_position("z"), None);
    assert_eq!(Value::int(1).record_field_position("x"), None);

    // Enum descriptors: first variant/field declaration wins.
    let decl = EnumTypeVal::new("E", vec![
        EnumVariantVal::new("V", vec!["x".to_string()]),
        EnumVariantVal::new("V", vec!["y".to_string()]),
    ]);
    assert_eq!(decl.variant_position("V"), Some(0));
    assert_eq!(decl.variant("V").map(|v| v.field_position("x")), Some(Some(0)));
    assert_eq!(decl.variant("V").map(|v| v.field_position("y")), Some(None));
    assert!(decl.variant("missing").is_none());

    // Enum values stored in declaration order (every in-workspace
    // construction path) resolve each field through the declared
    // index; a host-constructed out-of-order value falls back to
    // the by-name find.
    let fields: Vec<String> = (0..64).map(|i| format!("f{i}")).collect();
    let enum_type = Rc::new(EnumTypeVal::new("W", vec![EnumVariantVal::new("V", fields.clone())]));
    let ev = EnumVal::new(enum_type.clone(), "V", fields.iter().enumerate().map(|(i, name)| (name.clone(), Value::int(i as i64))).collect());
    for (index, name) in fields.iter().enumerate() {
        assert_eq!(ev.field_value(name), Some(&Value::int(index as i64)));
        assert_eq!(ev.declared_field_value(index), Some(&Value::int(index as i64)));
    }
    assert_eq!(ev.declared_field_value(fields.len()), None);
    assert_eq!(ev.field_value("nope"), None);
    let reversed_pairs: Vec<(String, Value)> = ev.iter_fields().map(|(n, v)| (n.to_string(), v.clone())).collect();
    let reversed = EnumVal::new(enum_type.clone(), "V", reversed_pairs.into_iter().rev().collect());
    assert!(!reversed.is_declared());
    assert_eq!(reversed.declared_field_value(0), None);
    assert_eq!(reversed.field_value("f0"), Some(&Value::int(0)));
    assert_eq!(reversed.field_value("f63"), Some(&Value::int(63)));
    assert_eq!(reversed.field_value("nope"), None);
    let undeclared_pairs: Vec<(String, Value)> = ev.iter_fields().map(|(n, v)| (n.to_string(), v.clone())).collect();
    let undeclared = EnumVal::new(enum_type, "Nope", undeclared_pairs);
    assert_eq!(undeclared.field_value("f1"), Some(&Value::int(1)));
    // Deviating duplicate stored names keep exact first-match
    // semantics; the declared index alone would pick the second b.
    let ab_type = Rc::new(EnumTypeVal::new("AB", vec![EnumVariantVal::new("V", vec!["a".to_string(), "b".to_string()])]));
    let dup_stored = EnumVal::new(ab_type.clone(), "V", vec![("b".to_string(), Value::int(3)), ("b".to_string(), Value::int(4))]);
    assert_eq!(dup_stored.field_value("b"), Some(&Value::int(3)));
    assert_eq!(dup_stored.field_value("a"), None);
    // Shorter and longer stored lists, and an undeclared stored name.
    let short = EnumVal::new(ab_type.clone(), "V", vec![("a".to_string(), Value::int(1))]);
    assert_eq!(short.field_value("a"), Some(&Value::int(1)));
    assert_eq!(short.field_value("b"), None);
    let long = EnumVal::new(ab_type.clone(), "V", vec![("a".to_string(), Value::int(1)), ("b".to_string(), Value::int(2)), ("z".to_string(), Value::int(9))]);
    assert_eq!(long.field_value("b"), Some(&Value::int(2)));
    assert_eq!(long.field_value("z"), Some(&Value::int(9)));
    let undeclared_name = EnumVal::new(ab_type, "V", vec![("a".to_string(), Value::int(1)), ("z".to_string(), Value::int(9))]);
    assert_eq!(undeclared_name.field_value("z"), Some(&Value::int(9)));
    assert_eq!(undeclared_name.field_value("b"), None);
    // Degenerate declared duplicates: stored sequence equals the
    // declared sequence, so the indexed path returns the first.
    let dup_decl_type = Rc::new(EnumTypeVal::new("DD", vec![EnumVariantVal::new("V", vec!["x".to_string(), "x".to_string()])]));
    let dup_decl = EnumVal::new(dup_decl_type, "V", vec![("x".to_string(), Value::int(1)), ("x".to_string(), Value::int(2))]);
    assert_eq!(dup_decl.field_value("x"), Some(&Value::int(1)));
}


#[test]
fn value_equality_hash_contract_per_variant() {
    // Equal values (including cross-subtype and cross-variant equal
    // pairs) hash alike; provably unhashable values return None.
    assert_eq!(
        value_equality_hash(&Value::int(1)),
        value_equality_hash(&Value::float(1.0))
    );
    assert_eq!(
        value_equality_hash(&Value::float(-0.0)),
        value_equality_hash(&Value::int(0))
    );
    assert_eq!(
        value_equality_hash(&Value::float(-0.0)),
        value_equality_hash(&Value::float(0.0))
    );
    assert_eq!(
        value_equality_hash(&Value::int(i64::MIN)),
        value_equality_hash(&Value::float(-9223372036854775808.0))
    );
    assert_eq!(value_equality_hash(&nan()), None);
    assert_eq!(value_equality_hash(&Value::list(vec![nan()])), None);
    assert_eq!(
        value_equality_hash(&Value::Builtin("print".to_string())),
        value_equality_hash(&Value::BuiltinRef("print"))
    );
    assert_eq!(
        value_equality_hash(&Value::None),
        value_equality_hash(&Value::None)
    );
    assert_ne!(
        value_equality_hash(&Value::Bool(true)),
        value_equality_hash(&Value::int(1))
    );

    // A cell is hashed by identity: interior NaN does not matter and
    // clones agree.
    let cell = Value::cell(nan());
    assert_eq!(
        value_equality_hash(&cell),
        value_equality_hash(&cell.clone())
    );

    // Normalized maps hash order-insensitively; duplicate-key maps
    // and maps containing host/NaN parts do not hash.
    let m1 = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::str("k"), Value::int(2)),
    ]);
    let m2 = raw_map(vec![
        (Value::str("k"), Value::float(2.0)),
        (Value::float(1.0), Value::str("a")),
    ]);
    assert_eq!(value_equality_hash(&m1), value_equality_hash(&m2));
    let dup = raw_map(vec![
        (Value::int(1), Value::str("a")),
        (Value::float(1.0), Value::str("a")),
    ]);
    assert_eq!(value_equality_hash(&dup), None);
    let with_nan_value = raw_map(vec![(Value::str("k"), nan())]);
    assert_eq!(value_equality_hash(&with_nan_value), None);
}
