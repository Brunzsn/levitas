//! Allocation-counting evidence for `enumerate`, in its own test binary so
//! the counting global allocator below only measures this file's calls.
//! This binary contains exactly one test, so no sibling test can allocate
//! between the counter snapshots.
//!
//! `enumerate` iterates the source directly into a pre-sized outer Vec, so
//! the counted allocations are inherent to the returned representation:
//!
//! - outer result list: Vec buffer (1) + `Rc<Vec>` box (1) = 2 (a
//!   zero-capacity outer Vec for empty inputs needs no buffer: 1 total);
//! - each Pair record: fields Vec buffer (1) + `Rc<RecordVal>` box (1) = 2 per pair;
//! - each string char value: ASCII chars clone the bounded thread-local
//!   cached Rc<StrVal> payload (0 allocations after the warm-up below
//!   builds the 128-entry cache on this test's thread), while non-ASCII
//!   chars allocate their single `Rc<StrVal>` inline box (1 per char).
//!
//! Expected counts per call are therefore `2 + 2n` for list/bytes/map with
//! n elements and for a warmed all-ASCII string with n chars, plus 1 per
//! non-ASCII char in a mixed string. No growth reallocations occur.

mod common;

use common::CountingAlloc;
use levitas_core::Value;
use levitas_std_test_support::Counts;
use levitas_stdlib::call_builtin;
use std::hint::black_box;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

/// Counts charged to exactly one `enumerate(arg)` call. `arg` is built by
/// the caller before measurement, so only the call itself is counted. The
/// result is inspected and dropped outside the delta.
fn enumerate_allocations(label: &str, arg: &Value) -> Counts {
    let (delta, result) = GLOBAL.measure(|| call_builtin("enumerate", &[arg.clone()], 1, &[]).expect("enumerate"));
    black_box(&result);
    println!(
        "{label}: {} allocations, {} reallocations in one enumerate call; result {}",
        delta.allocations,
        delta.reallocations,
        result.repr()
    );
    delta
}

#[test]
fn enumerate_allocates_only_the_returned_pair_records() {
    // Sources are all built before any measurement.
    let list32 = Value::list((0..32).map(Value::int).collect());
    let bytes32 = Value::bytes(b"abcdefghijklmnopqrstuvwxyz012345".to_vec());
    let map16 = Value::map((0..16).map(|i| (Value::int(i), Value::int(i))).collect()).expect("map");
    let string10 = Value::str("abcdefghij");
    let string_multibyte = Value::str("a\u{e9}\u{20ac}\u{1f600}b"); // 5 chars
    let empty_list = Value::list(vec![]);
    let empty_string = Value::str("");
    let empty_bytes = Value::bytes(vec![]);
    let empty_map = Value::map(vec![]).expect("empty map");

    // Warm up every measured path so any one-time lazy state is
    // established before the counter snapshots below.
    for arg in [&list32, &bytes32, &map16, &string10, &string_multibyte, &empty_list, &empty_string, &empty_bytes, &empty_map] {
        black_box(call_builtin("enumerate", &[arg.clone()], 1, &[]).expect("enumerate"));
    }

    // Sanity: the counter really counts -- one Pair record on its own is
    // a fields Vec buffer plus an Rc box (2 allocations). The exact
    // deltas below are therefore not vacuous, and 2 is the inherent
    // per-pair cost every expectation below is built from.
    let (pair_cost, ()) = GLOBAL.measure(|| {
        black_box(levitas_core::value::pair_record(Value::int(0), Value::int(1)));
    });
    assert_eq!(pair_cost.events(), (2, 0), "one Pair record must be fields Vec + Rc box");

    // List: 32 elements. Outer (buffer + Rc) 2 + 32 pairs x 2 = 66.
    // No element here is a reference type, so the per-element Value
    // clones into the pairs allocate nothing.
    let delta = enumerate_allocations("list32", &list32);
    assert_eq!(delta.events(), (66, 0));

    // Bytes: 32 elements, same shape: 2 + 32 x 2 = 66.
    let delta = enumerate_allocations("bytes32", &bytes32);
    assert_eq!(delta.events(), (66, 0));

    // Map: 16 entries, keys only: 2 + 16 x 2 = 34. Keys here are ints,
    // so cloning a key allocates nothing.
    let delta = enumerate_allocations("map16", &map16);
    assert_eq!(delta.events(), (34, 0));

    // String: 10 ASCII chars, all warmed into the ASCII char cache by
    // the warm-up call above (this test's single thread). Outer 2 + per
    // char (pair Vec buffer + pair Rc box) 2 x 10 = 22, with zero
    // per-char Rc<StrVal> allocations.
    let delta = enumerate_allocations("string10", &string10);
    assert_eq!(delta.events(), (22, 0));

    // Multibyte string: 5 Unicode scalar chars -- 'a' and 'b' are
    // cached ASCII (0 char allocations) and the 2-, 3- and 4-byte
    // scalars still pay their one inline Rc<StrVal> box each: counted
    // per char, not per byte, 2 (outer) + 2 x 5 (pairs) + 3 (non-ASCII
    // char boxes) = 15.
    let delta = enumerate_allocations("string_multibyte_5chars", &string_multibyte);
    assert_eq!(delta.events(), (15, 0));

    // Empty inputs: a zero-capacity outer Vec allocates no buffer, so
    // only the outer Rc box remains: exactly 1 per kind, and no pairs.
    for (label, arg) in [
        ("empty_list", &empty_list),
        ("empty_string", &empty_string),
        ("empty_bytes", &empty_bytes),
        ("empty_map", &empty_map),
    ] {
        let delta = enumerate_allocations(label, arg);
        assert_eq!(delta.events(), (1, 0), "{label}");
    }
}
