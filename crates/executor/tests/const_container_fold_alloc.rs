//! Allocation regression test for constant-folded list/map literals.
//!
//! Repeated evaluation of an all-literal list or map must only clone the
//! shared `Rc` template (zero allocations) until the value is mutated.
//! Mutation then pays the normal copy-on-write cost (fresh buffer plus
//! `Rc` box = 2 allocations for a small shared list/map), with no growth
//! reallocation because the clone carries spare capacity.
//!
//! Measured runs loop 1,000 vs 2,000 iterations; the difference is the
//! per-1,000-iteration slope, minus the no-container control loop so only
//! the literal/mutation shape is counted. This test binary contains a
//! single test so no sibling allocations can interleave the snapshots.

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
    interp.register_bundled_modules().expect("bundled modules");
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => v,
        Ok(None) => Value::None,
        Err(e) => panic!("expected success, got error: {e}\nsource:\n{source}"),
    }
}

/// Allocations during one warmed run of source; also returns its value.
fn measured_allocations(label: &str, source: &str) -> (usize, Value) {
    let warm = run(source);
    let start = ALLOCS.load(Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    let value = run(source);
    COUNTING.store(false, Ordering::SeqCst);
    let delta = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
    println!("{label}: {delta} allocations for the measured run; result {}", value.repr());
    assert_eq!(warm.repr(), value.repr(), "{label}: warm-up and measured runs differ");
    (delta, value)
}

fn loop_source(template: &str, iterations: u32) -> String {
    template.replace("NNN", &iterations.to_string())
}

/// Per-1000-iterations allocation delta of shape over the control.
fn per_1000_delta(
    label: &str,
    template: &str,
    control_delta: usize,
    per_iteration: i64,
) -> usize {
    let (a1000, v1000) = measured_allocations(&format!("{label}_1000"), &loop_source(template, 1000));
    let (a2000, v2000) = measured_allocations(&format!("{label}_2000"), &loop_source(template, 2000));
    assert_eq!(v1000.repr(), (1000 * per_iteration).to_string(), "{label}_1000 result");
    assert_eq!(v2000.repr(), (2000 * per_iteration).to_string(), "{label}_2000 result");
    let delta = a2000.saturating_sub(a1000);
    println!("{label} per-1000-iterations delta: {delta} (control {control_delta})");
    delta.saturating_sub(control_delta)
}

const CONTROL: &str = "function run() {\n  s = 0\n  for i in range(NNN) { s += 1 }\n  return s\n}\nrun()";

const LIST_CREATE: &str = "function run() {\n  s = 0\n  for i in range(NNN) {\n    xs = [1, 2, 3, 4, 5, 6, 7, 8]\n    s += length(xs)\n  }\n  return s\n}\nrun()";

const MAP_CREATE: &str = "function run() {\n  s = 0\n  for i in range(NNN) {\n    m = {\"a\": 1, \"b\": 2, \"c\": 3, \"d\": 4}\n    s += length(m)\n  }\n  return s\n}\nrun()";

const NESTED_CREATE: &str = "function run() {\n  s = 0\n  for i in range(NNN) {\n    xs = [1, [2, 3], {\"k\": b\"xy\", \"s\": \"str\"}, {}, []]\n    s += length(xs)\n  }\n  return s\n}\nrun()";

const LIST_MUTATE: &str = "function run() {\n  s = 0\n  for i in range(NNN) {\n    xs = [1, 2, 3, 4, 5, 6, 7, 8]\n    xs.append(9)\n    s += length(xs)\n  }\n  return s\n}\nrun()";

const MAP_MUTATE: &str = "function run() {\n  s = 0\n  for i in range(NNN) {\n    m = {\"a\": 1, \"b\": 2, \"c\": 3, \"d\": 4}\n    m.set(\"e\", 5)\n    s += length(m)\n  }\n  return s\n}\nrun()";

#[test]
fn const_container_fold_allocations() {
    let (c1000, _) = measured_allocations("control_1000", &loop_source(CONTROL, 1000));
    let (c2000, _) = measured_allocations("control_2000", &loop_source(CONTROL, 2000));
    let control_delta = c2000.saturating_sub(c1000);
    println!("control per-1000-iterations delta: {control_delta}");

    let list_create = per_1000_delta("list_create", LIST_CREATE, control_delta, 8);
    let map_create = per_1000_delta("map_create", MAP_CREATE, control_delta, 4);
    let nested_create = per_1000_delta("nested_create", NESTED_CREATE, control_delta, 5);
    let list_mutate = per_1000_delta("list_mutate", LIST_MUTATE, control_delta, 9);
    let map_mutate = per_1000_delta("map_mutate", MAP_MUTATE, control_delta, 5);

    assert_eq!(list_create, 0, "all-constant list evaluation must allocate nothing before mutation");
    assert_eq!(map_create, 0, "all-constant map evaluation must allocate nothing before mutation");
    assert_eq!(nested_create, 0, "all-constant nested containers must allocate nothing before mutation");
    assert_eq!(list_mutate, 2000, "shared list mutation must COW-clone once (buffer + Rc box = 2 per iteration)");
    assert_eq!(map_mutate, 2000, "shared map mutation must COW-clone once (buffer + Rc box = 2 per iteration)");
}
