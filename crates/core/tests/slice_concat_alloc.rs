//! Allocation-counting evidence for pre-sized slice/concat output buffers.
//!
//! This integration-test binary contains a single test and installs
//! its own counting global allocator, so allocation deltas measured
//! below are isolated to this test: counting is enabled only around
//! each measured call, and the harness thread is blocked waiting
//! for this test while they run. Allocations and reallocations are
//! counted distinctly (alloc/alloc_zeroed vs realloc), matching the
//! bench PeakAlloc/StatsAlloc distinction.
//!
//! Expected counts (output buffer/Rc box, inherent to the result value):
//! - list/bytes slices with a non-empty result: 2 allocations (one
//!   exact-capacity output buffer + the Rc box), 0 reallocations.
//!   Step-1 string slices wrap the borrowed slice with `Value::str`:
//!   inline results (<= 16 bytes) allocate only the `Rc<StrVal>` box (1);
//!   longer results allocate a heap `String` copy plus the box (2).
//!   Stepped string slices build one output buffer (min(count*4,
//!   byte-span) upper-bound capacity for non-ASCII) and wrap it with
//!   `Value::str_owned`: short results copy inline into the box and free
//!   the buffer, while long results move the buffer into `StrVal::Heap`
//!   retaining any spare capacity; either way 2 allocations,
//!   0 reallocations. String concat/repeat likewise build one buffer and
//!   wrap it with `str_owned` (short inline copy vs long move): 2
//!   allocations.
//! - empty slices/concats/repeats: 1 allocation (the Rc box only;
//!   with_capacity(0) allocates no buffer), 0 reallocations.
//! - list/bytes/string concat of non-empty operands: 2 allocations
//!   (one exact-capacity buffer + Rc box), 0 reallocations.
//! - list/bytes/string repeat with count > 0 and a non-empty operand:
//!   2 allocations, 0 reallocations (bytes repeat builds directly into
//!   its output buffer; there is no temporary clone of the source bytes).
//!   Repeat of an empty operand allocates only the Rc box (1).

use std::hint::black_box;

use levitas_core::ops::{apply_binary, index_slice, repeat};
use levitas_core::Value;
use levitas_core::ops::BinaryOp;

#[path = "common/alloc.rs"]
mod alloc;
use alloc::{CountingAlloc, check_no_reallocs as check, measure};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn list_cap(v: &Value) -> usize {
    v.list_items().expect("list").capacity()
}

fn bytes_cap(v: &Value) -> usize {
    v.bytes_items().expect("bytes").capacity()
}

fn str_len(v: &Value) -> usize {
    match v {
        // Byte length of the string content; heap-backed StrVal storage
        // may retain spare String capacity, which is not observable here.
        Value::Str(s) => s.len(),
        other => panic!("expected string, got {other:?}"),
    }
}

fn ints(n: i64) -> Vec<Value> {
    (0..n).map(Value::int).collect()
}

#[test]
fn slice_and_concat_buffers_are_presized() {
    let xs = Value::list(ints(64));
    let bs = Value::bytes((0..64u8).collect());
    let ascii = Value::str_owned("abcd".repeat(16));
    let e_acute = Value::str_owned("é".repeat(32));
    let uni = Value::str("aé€\u{1f600}b");
    let list16a = Value::list(ints(16));
    let list16b = Value::list((16..32).map(Value::int).collect());
    let bytes16a = Value::bytes((0..16u8).collect());
    let bytes16b = Value::bytes((16..32u8).collect());
    let empty_list = Value::list(vec![]);
    let empty_bytes = Value::bytes(vec![]);
    let empty_str = Value::str("");

    // Warm up every measured path once so any one-time lazy state is
    // settled before counting starts.
    black_box(index_slice(&xs, None, None, Some(&Value::int(-1)), 1).unwrap());
    black_box(index_slice(&bs, None, None, Some(&Value::int(-1)), 1).unwrap());
    black_box(index_slice(&ascii, None, None, Some(&Value::int(2)), 1).unwrap());
    black_box(index_slice(&e_acute, None, None, Some(&Value::int(2)), 1).unwrap());
    black_box(index_slice(&uni, None, None, Some(&Value::int(-1)), 1).unwrap());
    black_box(apply_binary(BinaryOp::Add, &list16a, &list16b, 1).unwrap());
    black_box(apply_binary(BinaryOp::Add, &bytes16a, &bytes16b, 1).unwrap());
    black_box(apply_binary(BinaryOp::Add, &ascii, &ascii, 1).unwrap());
    black_box(repeat(&list16a, 2, 1).unwrap());
    black_box(repeat(&bytes16a, 2, 1).unwrap());
    black_box(repeat(&ascii, 2, 1).unwrap());

    // Sanity: the counter really counts -- a temporary Value::str is
    // the single Rc<StrVal> allocation (1 alloc, 0 reallocs). The
    // exact deltas below are therefore not vacuous.
    let (s, _) = measure(|| Value::str("probe"));
    check("probe Value::str", &s, 1);

    // List slice [1:32] of 64: buffer capacity exactly 31 + Rc box.
    let (s, r) = measure(|| index_slice(&xs, Some(&Value::int(1)), Some(&Value::int(32)), None, 1).unwrap());
    check("list[1:32]", &s, 2);
    assert_eq!(list_cap(&r), 31);
    assert_eq!(r, Value::list((1..32).map(Value::int).collect()));

    // List slice [::-1] of 64: capacity exactly 64.
    let (s, r) = measure(|| index_slice(&xs, None, None, Some(&Value::int(-1)), 1).unwrap());
    check("list[::-1]64", &s, 2);
    assert_eq!(list_cap(&r), 64);
    assert_eq!(r, Value::list((0..64).rev().map(Value::int).collect()));

    // List slice [::2] of 64: capacity exactly 32.
    let (s, r) = measure(|| index_slice(&xs, None, None, Some(&Value::int(2)), 1).unwrap());
    check("list[::2]64", &s, 2);
    assert_eq!(list_cap(&r), 32);
    assert_eq!(r, Value::list((0..64).step_by(2).map(Value::int).collect()));

    // Empty list slice: Rc box only, no buffer.
    let (s, r) = measure(|| index_slice(&xs, Some(&Value::int(5)), Some(&Value::int(5)), None, 1).unwrap());
    check("list[5:5]", &s, 1);
    assert_eq!(list_cap(&r), 0);
    assert_eq!(r, empty_list);

    // Bytes slice [::-1] of 64: capacity exactly 64.
    let (s, r) = measure(|| index_slice(&bs, None, None, Some(&Value::int(-1)), 1).unwrap());
    check("bytes[::-1]64", &s, 2);
    assert_eq!(bytes_cap(&r), 64);
    assert_eq!(r, Value::bytes((0..64u8).rev().collect()));

    // Bytes slice [::3] of 64: capacity exactly 22.
    let (s, r) = measure(|| index_slice(&bs, None, None, Some(&Value::int(3)), 1).unwrap());
    check("bytes[::3]64", &s, 2);
    assert_eq!(bytes_cap(&r), 22);
    assert_eq!(r, Value::bytes((0..64u8).step_by(3).collect()));

    // Empty bytes slice: Rc box only.
    let (s, r) = measure(|| index_slice(&bs, Some(&Value::int(64)), None, None, 1).unwrap());
    check("bytes[64:]", &s, 1);
    assert_eq!(bytes_cap(&r), 0);
    assert_eq!(r, empty_bytes);

    // List concat 16 + 16: one capacity-32 buffer + Rc box.
    let (s, r) = measure(|| apply_binary(BinaryOp::Add, &list16a, &list16b, 1).unwrap());
    check("list concat 16+16", &s, 2);
    assert_eq!(list_cap(&r), 32);
    assert_eq!(r, Value::list(ints(32)));

    // Bytes concat 16 + 16: one capacity-32 buffer + Rc box.
    let (s, r) = measure(|| apply_binary(BinaryOp::Add, &bytes16a, &bytes16b, 1).unwrap());
    check("bytes concat 16+16", &s, 2);
    assert_eq!(bytes_cap(&r), 32);
    assert_eq!(r, Value::bytes((0..32u8).collect()));

    // String concat: String::with_capacity(a.len()+b.len()) buffer;
    // this 11-byte result is short, so str_owned copies it inline into
    // the Rc<StrVal> box -- 2 allocations. Operands are pre-built so
    // their own buffers/Rc boxes are outside the measured window.
    let lhs = Value::str("hello");
    let rhs = Value::str(" world");
    let (s, r) = measure(|| apply_binary(BinaryOp::Add, &lhs, &rhs, 1).unwrap());
    check("str concat prebuilt", &s, 2);
    assert_eq!(str_len(&r), 11);
    assert_eq!(r, Value::str("hello world"));

    // Empty concats: Rc box only for each kind.
    let (s, r) = measure(|| apply_binary(BinaryOp::Add, &empty_list, &empty_list, 1).unwrap());
    check("list concat empty+empty", &s, 1);
    assert_eq!(r, empty_list);
    let (s, r) = measure(|| apply_binary(BinaryOp::Add, &empty_bytes, &empty_bytes, 1).unwrap());
    check("bytes concat empty+empty", &s, 1);
    assert_eq!(r, empty_bytes);
    let (s, r) = measure(|| apply_binary(BinaryOp::Add, &empty_str, &empty_str, 1).unwrap());
    check("str concat empty+empty", &s, 1);
    assert_eq!(r, empty_str);

    // ASCII string stepped slice [::2] of 64 chars: builder capacity 32
    // (the long result moves that heap buffer into StrVal).
    let (s, r) = measure(|| index_slice(&ascii, None, None, Some(&Value::int(2)), 1).unwrap());
    check("ascii str[::2]64", &s, 2);
    assert_eq!(str_len(&r), 32);
    assert_eq!(r, Value::str_owned("ac".repeat(16)));

    // ASCII string step-1 slice of 3 bytes is inline: the source slice
    // is copied directly into the single Rc<StrVal> box: 1 allocation.
    let (s, r) = measure(|| index_slice(&ascii, Some(&Value::int(1)), Some(&Value::int(4)), None, 1).unwrap());
    check("ascii str[1:4]", &s, 1);
    assert_eq!(str_len(&r), 3);
    assert_eq!(r, Value::str("bcd"));

    // Non-ASCII stepped slice: 32 x 'é' (2 bytes each), [::2] selects
    // 16 scalars = 32 output bytes; builder capacity min(16*4, 64-span)
    // = 64 is an upper bound, and the 32-byte heap StrVal keeps that
    // 64-byte buffer with its spare capacity retained.
    let (s, r) = measure(|| index_slice(&e_acute, None, None, Some(&Value::int(2)), 1).unwrap());
    check("non-ascii str[::2]", &s, 2);
    assert_eq!(str_len(&r), 32);
    assert_eq!(r, Value::str_owned("é".repeat(16)));

    // Sparse non-ASCII stepped slice: [::8] of 32 scalars selects
    // indices 0, 8, 16, 24 (4 scalars, 8 output bytes); builder capacity
    // min(4*4, 64-byte span) = 16 (not the whole span); the 8-byte result
    // is inline, so the builder buffer is freed after the copy.
    let (s, r) = measure(|| index_slice(&e_acute, None, None, Some(&Value::int(8)), 1).unwrap());
    check("non-ascii str[::8]", &s, 2);
    assert_eq!(str_len(&r), 8);
    assert_eq!(r, Value::str_owned("é".repeat(4)));

    // Non-ASCII reverse slice: span is 11 bytes, count*4 = 20, so
    // capacity is exactly the span and also the output length.
    let (s, r) = measure(|| index_slice(&uni, None, None, Some(&Value::int(-1)), 1).unwrap());
    check("non-ascii str[::-1]", &s, 2);
    assert_eq!(str_len(&r), 11);
    assert_eq!(r, Value::str("b\u{1f600}€éa"));

    // Non-ASCII step-1 slice of 9 bytes is inline: copied directly into
    // the single Rc<StrVal> box: 1 allocation.
    let (s, r) = measure(|| index_slice(&uni, Some(&Value::int(1)), Some(&Value::int(4)), None, 1).unwrap());
    check("non-ascii str[1:4]", &s, 1);
    assert_eq!(str_len(&r), 9);
    assert_eq!(r, Value::str("é€\u{1f600}"));

    // Empty string slice: Rc box only (early empty return).
    let (s, r) = measure(|| index_slice(&ascii, Some(&Value::int(5)), Some(&Value::int(5)), None, 1).unwrap());
    check("str[5:5] empty", &s, 1);
    assert_eq!(r, Value::str(""));

    // Repeat audits: list/bytes/str with a non-empty operand and count > 0
    // are buffer + Rc box.
    let small_list = Value::list(vec![Value::int(1), Value::int(2)]);
    let (s, r) = measure(|| repeat(&small_list, 3, 1).unwrap());
    check("list repeat x3", &s, 2);
    assert_eq!(list_cap(&r), 6);
    assert_eq!(r, Value::list(vec![Value::int(1), Value::int(2), Value::int(1), Value::int(2), Value::int(1), Value::int(2)]));

    let small_bytes = Value::bytes(vec![1, 2]);
    let (s, r) = measure(|| repeat(&small_bytes, 3, 1).unwrap());
    check("bytes repeat x3", &s, 2);
    assert_eq!(bytes_cap(&r), 6);
    assert_eq!(r, Value::bytes(vec![1, 2, 1, 2, 1, 2]));

    let small_str = Value::str("ab");
    let (s, r) = measure(|| repeat(&small_str, 3, 1).unwrap());
    check("str repeat x3", &s, 2);
    assert_eq!(str_len(&r), 6);
    assert_eq!(r, Value::str("ababab"));

    // Zero-count repeats: Rc box only for each kind.
    let (s, r) = measure(|| repeat(&small_list, 0, 1).unwrap());
    check("list repeat x0", &s, 1);
    assert_eq!(r, Value::list(vec![]));
    let (s, r) = measure(|| repeat(&small_bytes, 0, 1).unwrap());
    check("bytes repeat x0", &s, 1);
    assert_eq!(r, Value::bytes(vec![]));
    let (s, r) = measure(|| repeat(&small_str, 0, 1).unwrap());
    check("str repeat x0", &s, 1);
    assert_eq!(r, Value::str(""));
}
