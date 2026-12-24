//! Allocation-counting evidence for fused enumerate loops, in its own
//! test binary so the counting global allocator measures only this
//! file's single test.
//!
//! The measured runs differ only in the outer loop count literal
//! (`1000` vs `2000`, same digit width). Parse/compile/interpreter setup
//! and the one-time source construction are identical and cancel in the
//! delta, so the remaining allocation difference is exactly the
//! per-iteration work of the inner enumerate loop:
//! - direct `[i, x]` and direct index + nested value subpattern
//!   `[idx, [a, b]]` allocate nothing per iteration;
//! - the fresh-pair fallback `for pair in enumerate(xs)` allocates one
//!   Vec buffer + one Rc box (2 allocations) per item;
//! - ASCII string enumerate loops allocate no per-char boxes after the
//!   ASCII char cache is warmed on this test's thread, while each
//!   non-ASCII scalar allocates exactly one Rc<StrVal> box.

use std::sync::atomic::Ordering;

use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

#[path = "common/alloc.rs"]
mod common_alloc;
use common_alloc::{CountingAlloc, ALLOCS, COUNTING};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn run(source: &str) -> Value {
    let tokens = lexer::lex(source).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let mut interp = Interpreter::new();
    interp
        .run_parsed_source(&stmts, "enumerate-loop-alloc")
        .expect("entry run succeeds");
    interp.get_global("out").expect("script sets global out")
}

/// Allocations for one warmed entry run of `source`.
fn measured_allocations(label: &str, source: &str) -> (usize, Value) {
    let warm = run(source);
    let start = ALLOCS.load(Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    let value = run(source);
    COUNTING.store(false, Ordering::SeqCst);
    let delta = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
    println!(
        "{label}: {delta} allocations for the measured run; result {}",
        value.repr()
    );
    assert_eq!(warm.repr(), value.repr(), "{label}: warm-up and measured runs differ");
    (delta, value)
}

fn num(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64(),
        other => panic!("expected number, got {}", other.repr()),
    }
}

const DIRECT: &str = r#"
function f(n) {
  xs = range(32)
  s = 0
  for r in range(n) {
    for [i, x] in enumerate(xs) {
      s += x
    }
  }
  return s
}
out = f(NNN)
"#;

const NESTED: &str = r#"
function f(n) {
  items = [[1, 2], [3, 4], [5, 6], [7, 8]]
  s = 0
  for r in range(n) {
    for [i, [a, b]] in enumerate(items) {
      s += a + b
    }
  }
  return s
}
out = f(NNN)
"#;

const PAIR_FALLBACK: &str = r#"
function f(n) {
  xs = range(32)
  s = 0
  for r in range(n) {
    for pr in enumerate(xs) {
      s += pr[1]
    }
  }
  return s
}
out = f(NNN)
"#;

const ASCII_STRING: &str = r#"
function f(n) {
  last = ""
  for r in range(n) {
    for [i, ch] in enumerate("abcdefghij") {
      last = ch
    }
  }
  return last
}
out = f(NNN)
"#;

const NON_ASCII_STRING: &str = r#"
function f(n) {
  last = ""
  for r in range(n) {
    for [i, ch] in enumerate("é") {
      last = ch
    }
  }
  return last
}
out = f(NNN)
"#;

#[test]
fn enumerate_loop_allocation_counts() {
    let (direct_1000, v1) = measured_allocations("direct_1000", &DIRECT.replace("NNN", "1000"));
    let (direct_2000, v2) = measured_allocations("direct_2000", &DIRECT.replace("NNN", "2000"));
    assert_eq!(num(&v1), 1000.0 * 496.0);
    assert_eq!(num(&v2), 2000.0 * 496.0);
    let direct_delta = direct_2000.saturating_sub(direct_1000);
    println!("direct per-1000-reps delta (32,000 fused iterations): {direct_delta}");
    assert_eq!(
        direct_delta, 0,
        "fused direct enumerate loop must not allocate per iteration"
    );

    let (nested_1000, v1) = measured_allocations("nested_1000", &NESTED.replace("NNN", "1000"));
    let (nested_2000, v2) = measured_allocations("nested_2000", &NESTED.replace("NNN", "2000"));
    assert_eq!(num(&v1), 1000.0 * 36.0);
    assert_eq!(num(&v2), 2000.0 * 36.0);
    let nested_delta = nested_2000.saturating_sub(nested_1000);
    println!("nested per-1000-reps delta (4,000 fused iterations): {nested_delta}");
    assert_eq!(
        nested_delta, 0,
        "direct index + nested value subpattern must not allocate a pair list"
    );

    let (fallback_1000, v1) =
        measured_allocations("fallback_1000", &PAIR_FALLBACK.replace("NNN", "1000"));
    let (fallback_2000, v2) =
        measured_allocations("fallback_2000", &PAIR_FALLBACK.replace("NNN", "2000"));
    assert_eq!(num(&v1), 1000.0 * 496.0);
    assert_eq!(num(&v2), 2000.0 * 496.0);
    let fallback_delta = fallback_2000.saturating_sub(fallback_1000);
    println!("fallback per-1000-reps delta (32,000 fresh pairs): {fallback_delta}");
    assert_eq!(
        fallback_delta, 32_000,
        "fresh-pair fallback must allocate exactly one inline pair list per item"
    );

    // Warm the ASCII char cache on this thread before measuring, then
    // compare 10-char inner loops across 1,000 extra outer reps.
    let _ = run(&ASCII_STRING.replace("NNN", "1000"));
    let (ascii_1000, _) = measured_allocations("ascii_1000", &ASCII_STRING.replace("NNN", "1000"));
    let (ascii_2000, _) = measured_allocations("ascii_2000", &ASCII_STRING.replace("NNN", "2000"));
    let ascii_delta = ascii_2000.saturating_sub(ascii_1000);
    println!("ascii string per-10,000-fused-chars delta: {ascii_delta}");
    assert_eq!(
        ascii_delta, 0,
        "warmed ASCII enumerate string loop must not allocate per char"
    );

    let (non_ascii_1000, _) =
        measured_allocations("non_ascii_1000", &NON_ASCII_STRING.replace("NNN", "1000"));
    let (non_ascii_2000, _) =
        measured_allocations("non_ascii_2000", &NON_ASCII_STRING.replace("NNN", "2000"));
    let non_ascii_delta = non_ascii_2000.saturating_sub(non_ascii_1000);
    println!("non-ASCII string per-1,000-fused-chars delta: {non_ascii_delta}");
    assert_eq!(
        non_ascii_delta, 1_000,
        "non-ASCII enumerate char must allocate only its one inline box"
    );
}
