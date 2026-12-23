//! Allocation-counting evidence for the std.json stringifier, in its own
//! test binary so the counting global allocator below only measures this
//! file's direct stringify_json calls.
//!
//! Expected counts (the writer is pre-sized by an allocation-free estimate
//! walk, writes numbers via fmt::Write straight into the output buffer, and
//! writes strings in plain segments with direct escape pushes):
//! - stringify_json on any successfully serialized value: exactly 1
//!   allocation (the pre-sized output buffer) and 0 reallocations. There
//!   are no per-number temporary Strings, no per-escape temporaries, and no
//!   growth reallocs however long the output.
//! - Wrapping the result exactly as stringify_native does
//!   (`Value::str_owned(stringify_json(arg)?)`): 2 allocations (output
//!   buffer + the `Rc<StrVal>` payload box; long output moves the buffer
//!   into the heap variant, short output copies inline and drops it) and
//!   0 reallocations. stringify_native is private to the crate, so this
//!   test replicates its exact final step at the public API boundary.
//!
//! A successful `alloc`/`alloc_zeroed` counts as one fresh allocation; a
//! successful `realloc` counts as one reallocation, not a fresh allocation
//! (see the shared counting rule in `levitas-std-test-support`).

mod common;

use common::{medium_text, Counts, CountingAlloc};
use levitas_core::Value;
use levitas_std_json::{parse_json, stringify_json};
use std::hint::black_box;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

/// Warm one stringify of `value`, then measure exactly one direct
/// `stringify_json` call. Returns the output (kept alive past the window)
/// and asserts the contract: 1 allocation, 0 reallocations.
fn measure(label: &str, value: &Value) -> String {
    black_box(stringify_json(value).expect("warm-up stringify"));
    let before = GLOBAL.snapshot();
    let out = stringify_json(value).expect("measured stringify");
    let stats = GLOBAL.snapshot().since(before);
    println!(
        "{label}: allocs={} reallocs={} bytes={} len={}",
        stats.allocations, stats.reallocations, stats.bytes, out.len()
    );
    assert_eq!(
        stats.allocations, 1,
        "{label}: expected exactly 1 allocation (the pre-sized output \
         buffer), got {} ({} bytes)",
        stats.allocations, stats.bytes
    );
    assert_eq!(
        stats.reallocations, 0,
        "{label}: expected 0 reallocations, got {}",
        stats.reallocations
    );
    assert!(
        stats.bytes >= out.len(),
        "{label}: allocated {} bytes for {} output bytes",
        stats.bytes,
        out.len()
    );
    out
}

#[test]
fn json_stringify_allocation_counts() {
    // Single test in this binary: no sibling test can allocate between
    // the counter snapshots.

    // Sanity: the counter really counts — a temporary short Value::str
    // is the single Rc<StrVal> payload allocation (1 allocation, 0
    // reallocs). The exact deltas below are therefore not vacuous.
    let before = GLOBAL.snapshot();
    black_box(Value::str("probe"));
    let probe = GLOBAL.snapshot().since(before);
    println!(
        "probe Value::str: allocs={} reallocs={} bytes={}",
        probe.allocations, probe.reallocations, probe.bytes
    );
    assert_eq!(probe.events(), (1, 0));

    // stringify_small bench shape: {"a": 1, "b": [true, false, null],
    // "c": "text"} (parsed outside the window).
    let small = parse_json("{\"a\": 1, \"b\": [true, false, null], \"c\": \"text\"}")
        .expect("parse small shape");
    let out = measure("stringify_small shape", &small);
    assert_eq!(out, "{\"a\":1,\"b\":[true,false,null],\"c\":\"text\"}");

    // Top-level int at the estimate boundary (i64::MIN, 20 chars).
    let out = measure("int i64::MIN", &Value::int(i64::MIN));
    assert_eq!(out, "-9223372036854775808");

    // Floats-heavy list x8 cycles: direct Debug writes, no temps.
    let mut items = Vec::new();
    for _ in 0..8 {
        items.extend([
            Value::float(1.0),
            Value::float(-0.0),
            Value::float(1e20),
            Value::float(1.5),
            Value::float(f64::MAX),
        ]);
    }
    let floats = Value::list(items);
    let out = measure("floats-heavy list", &floats);
    let mut expected = String::from("[");
    for cycle in 0..8 {
        if cycle > 0 {
            expected.push(',');
        }
        expected.push_str("1.0,-0.0,1e20,1.5,1.7976931348623157e308");
    }
    expected.push(']');
    assert_eq!(out, expected);

    // Medium shape: parse_medium-style text scaled to 32 objects:
    // 160 serialized ints (id + 4 values per object), one buffer
    // allocation and 0 reallocations.
    let medium = parse_json(&medium_text(32)).expect("parse medium shape");
    let out = measure("stringify_medium shape (160 numbers)", &medium);
    assert!(
        out.starts_with("[{\"id\":0,\"name\":\"item0\",\"values\":[1,2,3,4]},"),
        "medium output prefix: {}",
        &out[..out.len().min(64)]
    );
    assert!(
        out.ends_with("{\"id\":31,\"name\":\"item31\",\"values\":[125,126,127,128]}]"),
        "medium output suffix"
    );
    assert_eq!(parse_json(&out).expect("reparse medium output"), medium);

    // Long plain string (512 chars): one pre-sized buffer, no growth.
    let plain = Value::str_owned("a".repeat(512));
    let out = measure("long plain string", &plain);
    assert_eq!(out.len(), 514);

    // Long escape-heavy string: quote, backslash, a non-short control,
    // a short escape, DEL, and 2-/4-byte UTF-8 per unit, x256. One
    // pre-sized buffer; escapes are pushed directly, and multi-byte
    // sequences ride inside the plain segments verbatim.
    let unit = "\"\\\u{0001}\u{0008}\n\u{007F}\u{00E9}\u{1F600}";
    let esc_value = Value::str_owned(unit.repeat(256));
    let mut expected = String::from("\"");
    for _ in 0..256 {
        expected.push_str("\\\"\\\\\\u0001\\b\\n");
        expected.push('\u{007F}');
        expected.push('\u{00E9}');
        expected.push('\u{1F600}');
    }
    expected.push('"');
    let out = measure("long escape-heavy string", &esc_value);
    assert_eq!(out, expected);

    // Empty string / empty list outputs ("" and []) still cost exactly
    // the one pre-sized buffer.
    let out = measure("empty string", &Value::str(""));
    assert_eq!(out, "\"\"");
    let out = measure("empty list", &Value::list(vec![]));
    assert_eq!(out, "[]");

    // The stringify_native step (Value::str_owned(stringify_json(arg)?)):
    // output buffer + Rc<StrVal> payload box = 2 allocations, 0 reallocs.
    black_box(Value::str_owned(stringify_json(&small).expect("warm-up wrap")));
    let before = GLOBAL.snapshot();
    let wrapped = Value::str_owned(stringify_json(&small).expect("measured wrap"));
    let stats: Counts = GLOBAL.snapshot().since(before);
    println!(
        "native step (buffer + payload box): allocs={} reallocs={} bytes={}",
        stats.allocations, stats.reallocations, stats.bytes
    );
    assert_eq!(
        stats.allocations, 2,
        "native step: expected 2 allocations (output buffer + Rc<StrVal> payload box), \
         got {} ({} bytes)",
        stats.allocations, stats.bytes
    );
    assert_eq!(
        stats.reallocations, 0,
        "native step: expected 0 reallocations, got {}",
        stats.reallocations
    );
    assert_eq!(
        wrapped,
        Value::str("{\"a\":1,\"b\":[true,false,null],\"c\":\"text\"}")
    );
}
