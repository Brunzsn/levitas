//! Allocation-counting evidence for the Rc<StrVal> string representation,
//! in its own test binary so the counting global allocator below only
//! measures this file's calls. This binary contains a single test, so no
//! sibling test can allocate between snapshots.
//!
//! Expected counts under Rc<StrVal> (inline <= 16 bytes / heap form):
//! - Value::str(&str) from a borrowed slice: 1 allocation (the
//!   Rc<StrVal> box with its bytes inline) at inline size, including
//!   the empty string; 2 allocations (heap bytes copy + box) for
//!   long borrowed slices -- the measured trade-off for cached
//!   is_ascii/char-count metadata in the payload.
//! - Value::str_owned(String): 2 allocations for a non-empty buffer built
//!   inside the measured window (the caller's buffer plus the Rc<StrVal>
//!   box) -- short buffers are copied inline then freed, long buffers move
//!   with no copy/shrink; a pre-built buffer costs only the box (1), and
//!   an empty String allocates no buffer so it also costs only the box.
//! - String indexing (ASCII fast path, scalar walk, and from-end):
//!   a warmed ASCII char allocates 0 (its Rc<StrVal> payload is the
//!   bounded thread-local cached clone from `Value::char_str`; the
//!   warm-up below indexes the same chars on this test's thread,
//!   building those cache entries), while a non-ASCII scalar still
//!   allocates 1 per indexed char (its one inline box, <= 4 bytes).
//! - Step-1 string slices: 1 allocation at inline size.
//! - Warmed static type_name_value(): 0 allocations (interned
//!   Rc<StrVal> clone is a refcount bump).
//! - Cached char_len: 0 allocations on every call after creation.
//! - size_of::<Value>() is 24 bytes on 64-bit targets (asserted below):
//!   the thin Rc<StrVal> payload fits the enum's existing slot.

use std::hint::black_box;

use levitas_core::ops::{index_slice, index_value};
use levitas_core::Value;

#[path = "common/alloc.rs"]
mod alloc;
use alloc::{CountingAlloc, check_no_reallocs as check, measure};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

#[test]
fn rc_str_representation_allocation_counts() {
    // Value layout contract: RuntimeError's boxed IResult<Value> stays
    // Value-sized only while Value fits one 24-byte slot on 64-bit targets.
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        std::mem::size_of::<Value>(),
        24,
        "Value must stay 24 bytes so IResult<Value> remains Value-sized"
    );
    println!("size_of::<StrVal>()={}", std::mem::size_of::<levitas_core::value::StrVal>());

    let text = Value::str("aé€\u{1f600}b");
    let owned_source = String::from("owned result");

    // Warm up every measured path once so any one-time lazy state is
    // settled before counting starts.
    black_box(index_value(&text, &Value::int(0), 1).unwrap());
    black_box(index_value(&text, &Value::int(1), 1).unwrap());
    black_box(index_value(&text, &Value::int(-1), 1).unwrap());
    black_box(index_slice(&text, Some(&Value::int(1)), Some(&Value::int(4)), None, 1).unwrap());
    black_box(Value::int(1).type_name_value());
    black_box(Value::str("warm").type_name_value());

    // Sanity: the counter really counts -- Value::str(&str) at
    // inline size is the single Rc<StrVal> allocation (1 alloc).
    let (s, _) = measure(|| Value::str("probe"));
    check("probe Value::str(&str)", &s, 1);

    // Borrowed inline slice construction: exactly the Rc<StrVal> box.
    let (s, r) = measure(|| Value::str("borrowed slice"));
    check("Value::str(slice)", &s, 1);
    assert_eq!(r, Value::str("borrowed slice"));

    // Empty string: the Rc<StrVal> box is still allocated (1).
    let (s, r) = measure(|| Value::str(""));
    check("Value::str(empty)", &s, 1);
    assert_eq!(r, Value::str(""));

    // Owned String construction: caller buffer (built in-window) +
    // Rc<StrVal> box copy = 2, no reallocs.
    let (s, r) = measure(|| Value::str_owned(String::from("owned result")));
    check("Value::str_owned(String)", &s, 2);
    assert_eq!(r, Value::str_owned(owned_source));
    drop(r);

    // Long borrowed slice (heap form): heap copy + box = 2. Common short
    // creation stays at 1.
    let long = "a".repeat(512);
    let (s, r) = measure(|| Value::str(long.as_str()));
    check("Value::str(long borrowed)", &s, 2);
    assert_eq!(r.as_str().unwrap(), long.as_str());
    drop(r);

    // Pre-built owned buffer, long form: the buffer moves into the
    // payload, so only the box allocates (1).
    let owned_long = long.clone();
    let (s, r) = measure(|| Value::str_owned(owned_long));
    check("Value::str_owned(long prebuilt)", &s, 1);
    drop(r);

    // Cached scalar count: repeated char_len on a long non-ASCII payload
    // allocates nothing (counted once, cached).
    let uni = Value::str_owned("é".repeat(64));
    let (s, n) = measure(|| {
        let mut total = 0usize;
        for _ in 0..1000 {
            total += match &uni { Value::Str(v) => v.char_len(), other => panic!("expected string, got {other:?}") };
        }
        total
    });
    check("char_len x1000 cached", &s, 0);
    assert_eq!(n, 64_000);

    // String indexing: warmed ASCII chars allocate 0 on every path (the
    // thread-local Rc<StrVal> payload cache was built by the warm-up
    // indexes above); non-ASCII chars still allocate their one inline box.
    let (s, r) = measure(|| index_value(&text, &Value::int(0), 1).unwrap());
    check("index ASCII fast path s[0]", &s, 0);
    assert_eq!(r, Value::str("a"));

    let (s, r) = measure(|| index_value(&text, &Value::int(1), 1).unwrap());
    check("index scalar walk s[1]", &s, 1);
    assert_eq!(r, Value::str("é"));

    let (s, r) = measure(|| index_value(&text, &Value::int(3), 1).unwrap());
    check("index 4-byte scalar s[3]", &s, 1);
    assert_eq!(r, Value::str("\u{1f600}"));

    let (s, r) = measure(|| index_value(&text, &Value::int(-1), 1).unwrap());
    check("index from end s[-1]", &s, 0);
    assert_eq!(r, Value::str("b"));

    // Inline step-1 slice: source slice copied straight into the box.
    let (s, r) = measure(|| index_slice(&text, Some(&Value::int(1)), Some(&Value::int(4)), None, 1).unwrap());
    check("step-1 slice s[1:4]", &s, 1);
    assert_eq!(r, Value::str("é€\u{1f600}"));

    // Static type names: warmed intern cache returns Rc<StrVal> clones
    // with no allocation. Receivers are prebuilt outside the window
    // so only type_name_value itself is measured.
    let one = Value::int(1);
    let xval = Value::str("x");
    let (s, _) = measure(|| {
        for _ in 0..100 {
            black_box(one.type_name_value());
            black_box(xval.type_name_value());
        }
    });
    check("warmed static type_name_value x200", &s, 0);
}
