//! Allocation-counting evidence for borrowed string map keys.
//!
//! This integration-test binary contains a single test and installs its
//! own counting global allocator, so the allocation deltas measured below
//! are isolated to this test thread: no other test in this binary
//! allocates concurrently, and the harness thread is blocked waiting for
//! this test while the measurements run.

use std::hint::black_box;

use levitas_core::value::{map_get_str, map_insert_str, map_position_str, Value};

#[path = "common/alloc.rs"]
mod alloc;
use alloc::CountingAlloc;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[test]
fn borrowed_str_map_keys_allocate_only_on_new_key_insert() {
    let mut pairs: Vec<(Value, Value)> = Vec::with_capacity(16);
    pairs.push((Value::str("x"), Value::int(1)));
    pairs.push((Value::int(1), Value::str("one")));
    pairs.push((Value::Bool(true), Value::str("yes")));

    // Warm up every measured path once so any one-time lazy state is
    // established before counting starts.
    for i in 0..4 {
        black_box(map_get_str(&pairs, "x"));
        black_box(map_position_str(&pairs, "x"));
        map_insert_str(&mut pairs, "x", Value::int(i));
    }
    assert_eq!(map_get_str(&pairs, "x"), Some(&Value::int(3)));

    // Sanity: the counter really counts -- a temporary Value::str key is
    // the single Rc<StrVal> allocation. The zero deltas below are
    // therefore not vacuous.
    let (probe, _) = alloc::measure(|| black_box(Value::str("probe")));
    assert_eq!(probe.allocs, 1);
    assert_eq!(probe.reallocs, 0);

    // Borrowed-key read hit and miss allocate nothing.
    let (s, _) = alloc::measure(|| {
        for _ in 0..1000 {
            black_box(map_get_str(&pairs, "x"));
            black_box(map_position_str(&pairs, "x"));
            black_box(map_get_str(&pairs, "missing"));
            black_box(map_position_str(&pairs, "missing"));
        }
    });
    assert_eq!(s.allocs, 0);
    assert_eq!(s.reallocs, 0);

    // Updating an existing string key in place allocates nothing: no
    // temporary key and no replacement key object.
    let (s, _) = alloc::measure(|| {
        for i in 0..1000 {
            map_insert_str(&mut pairs, "x", Value::int(i));
        }
    });
    assert_eq!(s.allocs, 0);
    assert_eq!(s.reallocs, 0);
    assert_eq!(map_get_str(&pairs, "x"), Some(&Value::int(999)));
    assert_eq!(pairs.len(), 3);

    // Inserting a genuinely new key allocates exactly the owned key (the
    // single Rc<StrVal> box). Capacity is pre-reserved so pair-vector
    // growth is not part of this measurement.
    pairs.reserve(1);
    let (s, _) = alloc::measure(|| {
        map_insert_str(&mut pairs, "new", Value::int(5));
    });
    assert_eq!(s.allocs, 1);
    assert_eq!(s.reallocs, 0);
    assert_eq!(pairs.len(), 4);
    assert_eq!(pairs[3].0, Value::str("new"));
    assert_eq!(pairs[3].1, Value::int(5));
    black_box(&pairs);
}
