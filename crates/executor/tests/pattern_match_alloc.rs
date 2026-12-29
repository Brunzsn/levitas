//! Allocation regression test for pattern-match bindings.
//!
//! This binary is a counting-allocator test: a single test runs one script
//! at a time on the main thread, so deltas of the global allocation counter
//! around a run are deterministic. Warm-up runs (counter disabled) settle interpreter
//! structures; the measured run then loops a pattern match 5,000 times.
//! The binding pass writes directly (no temporary binding Vecs) and a
//! failed arm performs no binding writes, so measured loops allocate
//! only one-time per-run interpreter setup.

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

/// Allocations during one warmed run of `source`; also returns its value.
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

fn num(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64(),
        other => panic!("expected number, got {}", other.repr()),
    }
}

// One-time per-run interpreter setup (lex/parse/compile + frame/globals)
// scales with source size; after the IR optimization passes it is ~0.4k
// for the tiny control and ~2-3k for the larger match scripts. Temporary
// binding Vecs would add ~6 allocations per loop iteration (30,000 for
// 5,000); the bound below sits above setup noise and far below that
// mechanism, proving the per-arm temporary Vecs are absent.
const MAX_PATTERN_ALLOCS: usize = 5_000;

#[test]
fn pattern_match_binding_allocations() {
    // Control: same loop shape with no pattern matching at all, to show
    // the remaining measured allocations are run setup, not patterns.
    let control = "s = 0\nfor i in range(5000) { s += i - i }\ns";
    let (control_allocs, control_value) = measured_allocations("control", control);
    assert_eq!(num(&control_value), 0.0);

    // Success path: arm 1 fails the variant check, arm 2 matches nested
    // variants and binds v and w on every iteration.
    let success = "enum Expr { Num { value }, Add { left, right }, Neg { operand } }\n\
        tree = Expr.Add { left: Expr.Num { value: 5 }, right: Expr.Neg { operand: Expr.Num { value: 7 } } }\n\
        s = 0\n\
        for i in range(5000) {\n\
          s += match tree {\n\
            Expr.Num { value } => value\n\
            Expr.Add { left: Expr.Num { value: v }, right: Expr.Neg { operand: Expr.Num { value: w } } } => v + w\n\
            _ => 0\n\
          }\n\
        }\n\
        s";
    let (success_allocs, success_value) = measured_allocations("success", success);
    assert_eq!(num(&success_value), 60_000.0);
    assert!(
        success_allocs <= MAX_PATTERN_ALLOCS,
        "successful nested variant match allocated {success_allocs} times in one 5000-iteration run (control {control_allocs})"
    );

    // Failure path: arm 1 binds v from the left field, then fails on the
    // right field's literal 0 (value is 9); a failed arm performs no
    // binding allocation. Arm 2 then matches.
    let failure = "enum Expr { Num { value }, Add { left, right } }\n\
        tree = Expr.Add { left: Expr.Num { value: 5 }, right: Expr.Num { value: 9 } }\n\
        s = 0\n\
        for i in range(5000) {\n\
          s += match tree {\n\
            Expr.Add { left: Expr.Num { value: v }, right: Expr.Num { value: 0 } } => 100\n\
            Expr.Add { left: Expr.Num { value: v }, right: Expr.Num { value: w } } => v + w\n\
            _ => 0\n\
          }\n\
        }\n\
        s";
    let (failure_allocs, failure_value) = measured_allocations("failure-then-match", failure);
    assert_eq!(num(&failure_value), 70_000.0);
    assert!(
        failure_allocs <= MAX_PATTERN_ALLOCS,
        "failed-then-matching pattern allocated {failure_allocs} times in one 5000-iteration run (control {control_allocs})"
    );

    // The enum_recursive_eval shape: recursive calls with matches whose
    // bindings are written directly.
    let recursive = "enum Expr { Num { value }, Add { left, right }, Neg { operand } }\n\
        function eval_expr(e) {\n\
          return match e {\n\
            Expr.Num { value } => value\n\
            Expr.Add { left, right } => eval_expr(left) + eval_expr(right)\n\
            Expr.Neg { operand } => -eval_expr(operand)\n\
          }\n\
        }\n\
        tree = Expr.Add { left: Expr.Num { value: 5 }, right: Expr.Neg { operand: Expr.Num { value: 3 } } }\n\
        s = 0\n\
        for i in range(5000) { s += eval_expr(tree) }\n\
        s";
    let (recursive_allocs, recursive_value) =
        measured_allocations("enum_recursive_eval", recursive);
    assert_eq!(num(&recursive_value), 10_000.0);
    assert!(
        recursive_allocs <= MAX_PATTERN_ALLOCS,
        "enum_recursive_eval allocated {recursive_allocs} times in one 5000-iteration run (control {control_allocs})"
    );
}
