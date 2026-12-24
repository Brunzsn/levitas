//! Allocation regression test for operand-source-lowered dynamic
//! list/map/record/enum literals (#183).
//!
//! Source-lowered literals must keep the same exact allocation slope as
//! ordinary runtime construction: a non-empty list/map/record/payload
//! enum allocates only its result buffer/box (2 allocations for the
//! collection/record/enum payload), with no temp/metadata allocations
//! per evaluation; nullary variants stay weak-cached (0 allocations).
//! Each shape is measured at 1,000 vs 2,000 loop iterations after an
//! uncounted warm-up run on a fresh interpreter, so one-time setup
//! cancels in the slope.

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
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => v,
        Ok(None) => Value::None,
        Err(e) => panic!("expected success, got error: {e}\nsource:\n{source}"),
    }
}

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
    assert_eq!(
        warm.repr(),
        value.repr(),
        "{label}: warm-up and measured runs differ"
    );
    (delta, value)
}

fn assert_per_iteration_allocations(
    label: &str,
    shape: &dyn Fn(usize) -> String,
    expected: usize,
) {
    let source_1000 = shape(1000);
    let source_2000 = shape(2000);
    let (a1000, v1000) = measured_allocations(&format!("{label}_1000"), &source_1000);
    let (a2000, v2000) = measured_allocations(&format!("{label}_2000"), &source_2000);
    assert_eq!(v1000.repr(), "1000", "{label}_1000 result");
    assert_eq!(v2000.repr(), "2000", "{label}_2000 result");
    let slope = a2000.saturating_sub(a1000);
    println!("{label}: {slope} allocations per 1000 iterations ({expected} expected)");
    assert_eq!(
        slope,
        expected * 1000,
        "{label}: expected {expected} allocations/iteration (1000-run {a1000}, 2000-run {a2000})"
    );
}

#[test]
fn literal_operand_source_allocations() {
    // Simple local/const list elements: Vec + Rc<Vec<Value>> only.
    assert_per_iteration_allocations(
        "list_simple_sources",
        &|n| {
            format!(
                "function run() {{ s = 0 for i in range({n}) {{ a = i b = 1 xs = [a, b, 3] s += 1 }} return s }}\nrun()"
            )
        },
        2,
    );

    // Complex fallback elements mixed with a trailing constant.
    assert_per_iteration_allocations(
        "list_mixed_fallback",
        &|n| {
            format!(
                "function run() {{ s = 0 for i in range({n}) {{ xs = [i, i + 1, 2] s += 1 }} return s }}\nrun()"
            )
        },
        2,
    );

    // Dynamic key + constant key map sources: result buffer + MapVal Rc.
    assert_per_iteration_allocations(
        "map_simple_sources",
        &|n| {
            format!(
                "function run() {{ s = 0 for i in range({n}) {{ a = i b = 1 m = {{a: b, \"k\": a}} s += 1 }} return s }}\nrun()"
            )
        },
        2,
    );

    // Map with a complex value: key falls back to a temp, value falls
    // back to a temp, result still allocates only its pair buffer + Rc.
    assert_per_iteration_allocations(
        "map_mixed_fallback",
        &|n| {
            format!(
                "function run() {{ s = 0 for i in range({n}) {{ m = {{i: i + 1, \"c\": 2}} s += 1 }} return s }}\nrun()"
            )
        },
        2,
    );

    // Pure record construction: fields buffer + RecordVal Rc.
    assert_per_iteration_allocations(
        "record_simple_sources",
        &|n| {
            format!(
                "record P {{ x, y }}\nfunction run() {{ s = 0 for i in range({n}) {{ x = i y = 1 p = P {{ x: x, y: y }} s += 1 }} return s }}\nrun()"
            )
        },
        2,
    );

    // Pure dotted enum payload construction: values buffer + EnumVal Rc.
    assert_per_iteration_allocations(
        "enum_simple_sources",
        &|n| {
            format!(
                "enum E {{ V {{ x, y }} }}\nfunction run() {{ s = 0 for i in range({n}) {{ x = i y = 1 e = E.V {{ x: x, y: y }} s += 1 }} return s }}\nrun()"
            )
        },
        2,
    );

    // Pure dotted nullary variant construction stays weak-cached.
    assert_per_iteration_allocations(
        "enum_nullary_simple_source",
        &|n| {
            format!(
                "enum E {{ N }}\nfunction run() {{ s = 0 for i in range({n}) {{ e = E.N {{}} s += 1 }} return s }}\nrun()"
            )
        },
        0,
    );
}
