//! Allocation-counting evidence for the std.json parser, in its own test
//! binary so the counting global allocator below only measures this file's
//! direct parse_json calls.
//!
//! Expected counts (the parser runs over a &str with a byte position):
//! - literals and numbers: 0 — numbers parse from the ASCII token slice
//!   in place.
//! - no-escape strings (keys and values), via `Value::str`: 1 allocation
//!   for strings up to the 16-byte inline capacity (the `Rc<StrVal>`
//!   payload box), and 2 allocations for longer strings (heap `String`
//!   buffer + payload box). No growth reallocs, however long the string.
//! - escaped strings: exactly 2 — one decode `String` buffer pre-sized to
//!   the raw content span (an upper bound on the decoded length) plus the
//!   `Rc<StrVal>` payload box; `Value::str_owned` moves long buffers into
//!   the heap variant and copies short decoded text inline, dropping the
//!   temporary buffer in that case. No growth reallocs for long escaped
//!   strings.
//! - empty string/container results: 1 (payload/Rc box only; empty buffers
//!   allocate nothing).
//! - arrays/objects: one buffer + one Rc box, plus amortized growth
//!   reallocs past 4 entries (the parser does not pre-scan to count
//!   entries). The parse_medium root array (8 elements) therefore costs
//!   1 fresh buffer + 1 reallocation + Rc box, counted separately below.
//!
//! A successful `alloc`/`alloc_zeroed` counts as one fresh allocation; a
//! successful `realloc` counts as one reallocation, not a fresh allocation
//! (see the shared counting rule in `levitas-std-test-support`).

mod common;

use common::{medium_text, Counts, CountingAlloc};
use levitas_core::Value;
use levitas_std_json::parse_json;
use std::hint::black_box;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

/// Warm one parse of text, then measure exactly one parse of it.
/// Returns the parsed value (kept alive past the window) and its counts.
fn measure(
    label: &str,
    text: &str,
    expected_allocations: usize,
    expected_reallocations: usize,
) -> (Value, Counts) {
    black_box(parse_json(text).expect("warm-up parse"));
    let before = GLOBAL.snapshot();
    let value = parse_json(text).expect("measured parse");
    let stats = GLOBAL.snapshot().since(before);
    println!(
        "{label}: allocations={} reallocations={} bytes={}",
        stats.allocations, stats.reallocations, stats.bytes
    );
    assert_eq!(
        stats.allocations, expected_allocations,
        "{label}: expected {expected_allocations} fresh allocations, got {} ({} bytes, {} reallocs)",
        stats.allocations, stats.bytes, stats.reallocations
    );
    assert_eq!(
        stats.reallocations, expected_reallocations,
        "{label}: expected {expected_reallocations} reallocations, got {}",
        stats.reallocations
    );
    (value, stats)
}

#[test]
fn json_parser_allocation_counts() {
    // Single test in this binary: no sibling test can allocate between
    // the counter snapshots.

    // Sanity: the counter really counts — a temporary short Value::str
    // is the single Rc<StrVal> payload allocation (1 allocation). The
    // exact deltas below are therefore not vacuous.
    let before = GLOBAL.snapshot();
    black_box(Value::str("probe"));
    let probe = GLOBAL.snapshot().since(before);
    println!(
        "probe Value::str: allocations={} reallocations={} bytes={}",
        probe.allocations, probe.reallocations, probe.bytes
    );
    assert_eq!(probe.events(), (1, 0));

    // Literals and numbers allocate nothing (static Values; numbers
    // parse from the token slice with no token String).
    let (v, _) = measure("literal true", "true", 0, 0);
    assert_eq!(v, Value::Bool(true));
    let (v, _) = measure("int", "42", 0, 0);
    assert_eq!(v, Value::int(42));
    let (v, _) = measure("float exponent", "-12.5e2", 0, 0);
    assert_eq!(v, Value::float(-1250.0));

    // Five numbers in an array: items buffer alloc (1) + one growth
    // realloc (4 -> 8) + list Rc box = 2 fresh allocations, 1 realloc.
    let (v, _) = measure("number array", "[1, 2.5, -3, 1e10, 0]", 2, 1);
    let Value::List(items) = &v else { panic!("expected list") };
    assert_eq!(items.len(), 5);
    assert_eq!(items[3], Value::float(1e10));

    // Empty string and empty containers: Rc box only.
    let (v, _) = measure("empty string", "\"\"", 1, 0);
    assert_eq!(v, Value::str(""));
    let (v, _) = measure("empty array", "[]", 1, 0);
    let Value::List(items) = &v else { panic!("expected list") };
    assert_eq!(items.len(), 0);
    let (v, _) = measure("empty object", "{}", 1, 0);
    assert_eq!(v.map_pairs().expect("object").len(), 0);

    // Short no-escape string: single inline Rc<StrVal> payload box = 1.
    let (v, _) = measure("short string", "\"hello\"", 1, 0);
    assert_eq!(v, Value::str("hello"));

    // Short escaped string: pre-sized decode buffer + payload box = 2
    // (the decoded text fits inline and the temporary buffer is dropped).
    let (v, _) = measure("short escaped string", r#""a\nbé""#, 2, 0);
    assert_eq!(v, Value::str("a\nbé"));

    // Long no-escape string (512 chars): heap String buffer + payload box
    // = 2 (strings over the 16-byte inline capacity need the heap buffer
    // plus the payload allocation; short strings above stay at 1), zero
    // growth reallocs.
    let plain = "a".repeat(512);
    let long_plain = format!("\"{plain}\"");
    let (v, _) = measure("long plain string", &long_plain, 2, 0);
    assert_eq!(v, Value::str(plain.as_str()));
    let Value::Str(s) = &v else { panic!("expected string") };
    assert_eq!(s.len(), 512);

    // Long escaped string: 256 \n escapes (512 raw content bytes)
    // decode to 256 newlines in one pre-sized decode buffer; Value::str_owned
    // moves that buffer into the heap variant and allocates the Rc<StrVal>
    // payload box = 2, no growth and no copy/reallocation of the buffer.
    let raw = "\\n".repeat(256);
    let long_escaped = format!("\"{raw}\"");
    let (v, _) = measure("long escaped string", &long_escaped, 2, 0);
    let expected = "\n".repeat(256);
    assert_eq!(v, Value::str(expected.as_str()));
    let Value::Str(s) = &v else { panic!("expected string") };
    assert_eq!(s.len(), 256);

    // parse_small bench shape: {"a": 1, "b": [true, false, null],
    // "c": "text"} -> keys a/b/c (1 each) + "text" (1) + array
    // buffer/Rc (2) + object pairs buffer (1) + map Rc (1) = 8 fresh
    // allocations, 0 reallocs. Number tokens allocate nothing.
    let small = "{\"a\": 1, \"b\": [true, false, null], \"c\": \"text\"}";
    let (v, _) = measure("parse_small shape", small, 8, 0);
    assert_eq!(v.repr(), "{\"a\": 1, \"b\": [true, false, none], \"c\": \"text\"}");

    // parse_medium bench shape: per object, 4 strings x 1 (3 keys +
    // name) = 4, pairs buffer 1 + map Rc 1, values array buffer + Rc 2,
    // five number tokens 0 -> 8 per object x 8 = 64; root array: buffer
    // alloc + 1 growth realloc (4 -> 8) + Rc = 2 fresh allocations and
    // 1 realloc. Total 66 fresh allocations, 1 reallocation.
    let medium = medium_text(8);
    let (v, _) = measure("parse_medium shape", &medium, 66, 1);
    let Value::List(items) = &v else { panic!("expected list") };
    assert_eq!(items.len(), 8);
    assert_eq!(items[0].repr(), "{\"id\": 0, \"name\": \"item0\", \"values\": [1, 2, 3, 4]}");
    assert_eq!(
        items[7].repr(),
        "{\"id\": 7, \"name\": \"item7\", \"values\": [29, 30, 31, 32]}"
    );
}
