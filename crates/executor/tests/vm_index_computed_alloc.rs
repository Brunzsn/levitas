//! Allocation-counting evidence for OP_GET_INDEX_COMPUTED: warmed
//! computed-index loops (constant-int offsets and computed remainder
//! keys over list, ASCII string, bytes, and map bases) must not allocate
//! per iteration after setup.
//!
//! Each script is run at two iteration counts with the same literal
//! width; the difference cancels identical parse/compile/setup
//! allocations and measures only the extra loop iterations.

use std::hint::black_box;
use std::sync::atomic::Ordering;

use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

#[path = "common/alloc.rs"]
mod common_alloc;
use common_alloc::{CountingAlloc, ALLOCS, COUNTING};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn open_window() -> usize {
    let start = ALLOCS.load(Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    start
}

fn close_window(start: usize) -> usize {
    COUNTING.store(false, Ordering::SeqCst);
    ALLOCS.load(Ordering::SeqCst).saturating_sub(start)
}

fn run(source: &str) -> Value {
    let tokens = lexer::lex(source).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let mut interp = Interpreter::new();
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => v,
        Ok(None) => Value::None,
        Err(e) => panic!("expected success, got error: {e}\nsource:\n{source}"),
    }
}

fn measured_run(label: &str, source: &str) -> (usize, Value) {
    let warm = run(source);
    let start = open_window();
    let value = run(source);
    let delta = close_window(start);
    println!("{label}: {delta} allocations; result {}", value.repr());
    black_box(&warm);
    assert_eq!(warm.repr(), value.repr(), "{label}: warm-up and measured runs differ");
    (delta, value)
}

fn check_zero_delta(label: &str, template: &str, expected_low: &str, expected_high: &str) {
    let (low, low_value) = measured_run(&format!("{label}_1000"), &template.replace("NNN", "1000"));
    let (high, high_value) = measured_run(&format!("{label}_2000"), &template.replace("NNN", "2000"));
    assert_eq!(low_value.repr(), expected_low, "{label} 1000 result");
    assert_eq!(high_value.repr(), expected_high, "{label} 2000 result");
    let delta = high.saturating_sub(low);
    println!("{label}: per-1000-iterations allocation delta {delta}");
    assert_eq!(delta, 0, "{label}: computed-index loop must not allocate per iteration");
}

#[test]
fn computed_index_loops_allocate_nothing_per_iteration() {
    // Constant-offset key a[i - 1] over a list: sum of 0..=998 (1000
    // iterations) vs 0..=1998 (2000 iterations).
    check_zero_delta(
        "list_offset",
        "a = range(2048)\ns = 0\ni = 1\nwhile i < NNN {\n  s += a[i - 1]\n  i += 1\n}\ns",
        "498501",
        "1997001",
    );

    // Computed remainder key a[i % 64] over a list.
    check_zero_delta(
        "list_rem",
        "a = range(64)\ns = 0\ni = 0\nwhile i < NNN {\n  s += a[i % 64]\n  i += 1\n}\ns",
        "31020",
        "62616",
    );

    // ASCII string: ASCII char results come from the bounded char cache.
    check_zero_delta(
        "string_ascii_index",
        "s = \"abcdefghij\"\nout = \"\"\ni = 0\nwhile i < NNN {\n  out = s[i % 10]\n  i += 1\n}\nout",
        "\"j\"",
        "\"j\"",
    );

    // Bytes index returns an integer.
    check_zero_delta(
        "bytes_index",
        "b = b\"abcdefghij\"\nout = 0\ni = 0\nwhile i < NNN {\n  out = b[i % 10]\n  i += 1\n}\nout",
        "106",
        "106",
    );

    // Map lookup with a computed integer key: 125 and 250 cycles of 0..=7.
    check_zero_delta(
        "map_index",
        "m = {0: 0, 1: 1, 2: 2, 3: 3, 4: 4, 5: 5, 6: 6, 7: 7}\ns = 0\ni = 0\nwhile i < NNN {\n  s += m[i % 8]\n  i += 1\n}\ns",
        "3500",
        "7000",
    );
}
