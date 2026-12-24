//! Allocation evidence for borrowed type names and the `type()` builtin,
//! in its own test binary so the counting global allocator below only
//! measures this file's calls.
//!
//! Static `type(v)` results come from interned labels: after warm-up they
//! allocate nothing (each is an `Rc<StrVal>` clone, a refcount bump). A
//! dynamic record/enum name is built with `Value::str`, allocating the
//! result's `Rc<StrVal>` payload box; these short names ("Point", "Color")
//! fit inline (1 allocation per call), while names over 16 bytes would also
//! allocate a heap String buffer. This binary contains exactly one test, so
//! no sibling test can allocate between the counter snapshots.

mod common;

use common::CountingAlloc;
use levitas_core::host::HostType;
use levitas_core::value::{
    EnumTypeVal, EnumVal, EnumVariantVal, ModuleVal, RecordTypeVal, RecordVal, Value,
};
use levitas_stdlib::call_builtin;
use std::hint::black_box;
use std::rc::Rc;
use std::slice;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

#[test]
fn type_builtin_allocations_static_interned_dynamic_result_only() {
    let record_type = Rc::new(RecordTypeVal::new("Point", vec!["x".to_string()]));
    let enum_type = Rc::new(EnumTypeVal::new(
        "Color",
        vec![EnumVariantVal::new("Red", vec![])],
    ));
    let static_values: Vec<(Value, &str)> = vec![
        (Value::None, "none"),
        (Value::Bool(true), "bool"),
        (Value::int(1), "number"),
        (Value::float(1.5), "number"),
        (Value::str("x"), "string"),
        (Value::bytes(vec![1, 2]), "bytes"),
        (Value::list(vec![]), "list"),
        (Value::map(vec![]).unwrap(), "map"),
        (Value::BuiltinRef("print"), "function"),
        (Value::Builtin("print".to_string()), "function"),
        (HostType::<i64>::new("thing").wrap(7).expect("host value"), "host"),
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
    ];
    let dynamic_values: Vec<(Value, &str)> = vec![
        (
            Value::Record(Rc::new(RecordVal {
                typ: record_type,
                fields: vec![Value::int(1)],
            })),
            "Point",
        ),
        (
            Value::EnumValue(Rc::new(EnumVal::new(enum_type, "Red", vec![]))),
            "Color",
        ),
    ];

    // Exact strings through the builtin for every value above, before
    // any measurement (these assertions allocate freely).
    for (value, expected) in static_values.iter().chain(dynamic_values.iter()) {
        assert_eq!(value.type_name(), *expected);
        assert_eq!(
            call_builtin("type", slice::from_ref(value), 1, &[]).unwrap(),
            Value::str(*expected)
        );
    }

    // Warm up every label (static cache inserts) and the dynamic path
    // once, so lazy initialization is excluded from the measurements.
    for (value, _) in static_values.iter().chain(dynamic_values.iter()) {
        black_box(call_builtin("type", slice::from_ref(value), 1, &[]).unwrap());
        black_box(value.type_name());
    }

    // Sanity: the counter really counts -- a fresh short Value::str is the
    // single Rc<StrVal> payload allocation (1 allocation). The zero and
    // exact deltas below are therefore not vacuous.
    let (probe, ()) = GLOBAL.measure(|| {
        black_box(Value::str("probe"));
    });
    assert_eq!(probe.events(), (1, 0));

    // Borrowed type_name() itself allocates nothing, static or dynamic.
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            for (value, _) in static_values.iter().chain(dynamic_values.iter()) {
                black_box(value.type_name());
            }
        }
    });
    assert_eq!(delta.events(), (0, 0), "borrowed type_name allocated");

    // Warmed type() on every static-label variety: 0 allocations per
    // call (the interned Rc<StrVal> clone is a refcount bump).
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            for (value, _) in &static_values {
                black_box(call_builtin("type", slice::from_ref(value), 1, &[]).unwrap());
            }
        }
    });
    assert_eq!(delta.events(), (0, 0), "static type() allocated after warmup");

    // type() on dynamic record/enum names: exactly the result's 1
    // allocation per call (the inline Rc<StrVal> payload box for these
    // short names), with no temporary type-name String and no caching of
    // unbounded names. 1000 iterations x 2 dynamic values x 1 = 2000.
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            for (value, _) in &dynamic_values {
                black_box(call_builtin("type", slice::from_ref(value), 1, &[]).unwrap());
            }
        }
    });
    assert_eq!(
        delta.events(),
        (2000, 0),
        "dynamic type() must allocate only the result (1 per call)"
    );
}
