//! Allocation regression test for static builtin calls (#181), in its own
//! counting-allocator test binary so deltas are deterministic.
//!
//! Borrowed pure builtin calls must not allocate for scalar operands or
//! for up to eight arguments (the old `SmallArgs::Many` path allocated a
//! `Vec<Value>` per >4-argument call). Runs with 1000 and 2000 iterations
//! share identical compile/setup work, so their difference isolates the
//! per-iteration cost; the no-builtin control loop is subtracted.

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
    assert_eq!(warm.repr(), value.repr(), "{label}: warm-up and measured runs differ");
    (delta, value)
}

fn loop_source(template: &str, iterations: u32) -> String {
    template.replace("NNN", &iterations.to_string())
}

fn per_1000_delta(label: &str, template: &str, control_delta: usize) -> usize {
    let (a1000, v1000) = measured_allocations(&format!("{label}_1000"), &loop_source(template, 1000));
    let (a2000, v2000) = measured_allocations(&format!("{label}_2000"), &loop_source(template, 2000));
    let delta = a2000.saturating_sub(a1000);
    println!("{label} per-1000-iterations delta: {delta} (control {control_delta})");
    println!("{label} results: {} / {}", v1000.repr(), v2000.repr());
    delta.saturating_sub(control_delta)
}

const CONTROL: &str = "function run() {\n  s = 0\n  for i in range(NNN) { s += 1 }\n  return s\n}\nrun()";

const SCALAR_BUILTINS: &str = "function run() {\n  xs = [1, 2, 3]\n  st = \"abc\"\n  s = 0\n  for i in range(NNN) {\n    s += length(xs)\n    s += length(st)\n    s += length(string(st))\n    s += abs(i)\n    s += integer(float(i))\n    s += min(i, 7)\n    s += max(i, 3)\n    if boolean(i) { s += 1 }\n    s += length(type(xs))\n  }\n  return s\n}\nrun()";

const FIVE_ARG_MAX: &str = "function run() {\n  s = 0\n  for i in range(NNN) {\n    s += max(1, 2, 3, 4, 5)\n  }\n  return s\n}\nrun()";

fn scalar_expected(n: i64) -> i64 {
    let mut s = 0;
    for i in 0..n {
        s += 3; // length(xs)
        s += 3; // length(st)
        s += 3; // length(string(st))
        s += i; // abs(i) for non-negative loop indices
        s += i; // integer(float(i))
        s += i.min(7);
        s += i.max(3);
        s += 1; // boolean(i) is always true for integer i (only false/none are falsy)
        s += 4; // length(type(xs)) == length("list")
    }
    s
}

#[test]
fn static_builtin_calls_allocate_only_inherent_results() {
    let (c1000, cv1000) = measured_allocations("control_1000", &loop_source(CONTROL, 1000));
    let (c2000, cv2000) = measured_allocations("control_2000", &loop_source(CONTROL, 2000));
    assert_eq!(cv1000.repr(), "1000");
    assert_eq!(cv2000.repr(), "2000");
    let control_delta = c2000.saturating_sub(c1000);
    println!("control per-1000-iterations delta: {control_delta}");

    let scalar_delta = per_1000_delta("scalar_builtins", SCALAR_BUILTINS, control_delta);
    assert_eq!(scalar_delta, 0, "borrowed scalar builtin calls must allocate nothing per iteration");

    let (s1000, sv1000) = measured_allocations("scalar_check_1000", &loop_source(SCALAR_BUILTINS, 1000));
    let _ = s1000;
    assert_eq!(sv1000.repr(), scalar_expected(1000).to_string());
    let (_, sv2000) = measured_allocations("scalar_check_2000", &loop_source(SCALAR_BUILTINS, 2000));
    assert_eq!(sv2000.repr(), scalar_expected(2000).to_string());

    let five_delta = per_1000_delta("five_arg_max", FIVE_ARG_MAX, control_delta);
    assert_eq!(five_delta, 0, "5-argument max must use the stack borrowed args, not a Vec");
    let (_, f1000) = measured_allocations("five_arg_check_1000", &loop_source(FIVE_ARG_MAX, 1000));
    let (_, f2000) = measured_allocations("five_arg_check_2000", &loop_source(FIVE_ARG_MAX, 2000));
    assert_eq!(f1000.repr(), "5000");
    assert_eq!(f2000.repr(), "10000");
}
