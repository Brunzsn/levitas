//! Allocation regression test for direct place-operand lowering and the
//! OP_ASSIGN_PLACE local list fast path.
//!
//! This is a single-test counting-allocator binary (like
//! record_path_write_alloc): the twin-differential method cancels
//! one-time per-run setup so the quotient is the exact per-iteration
//! allocation count. Simple local/global/import/capture place operands
//! resolve in metadata without emitting temp LOAD instructions or
//! allocating; unique local list/map/record place writes also stay
//! allocation-free per iteration.

use std::sync::atomic::Ordering;

use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

#[path = "common/alloc.rs"]
mod common_alloc;
use common_alloc::{CountingAlloc, ALLOCS, COUNTING};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn run_on(interp: &mut Interpreter, source: &str) -> Value {
    let tokens = lexer::lex(source).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => v,
        Ok(None) => Value::None,
        Err(e) => panic!("expected success, got error: {e}\nsource:\n{source}"),
    }
}

fn fresh_interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("register bundled modules");
    interp
}

fn num(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64(),
        other => panic!("expected number, got {}", other.repr()),
    }
}

#[test]
fn place_write_allocation_counts_match_operand_lowering() {
    let mut interp = fresh_interp();
    run_on(
        &mut interp,
        "record Point { x, y }\n\
         function run_list(n) {\n\
           xs = range(1024)\n\
           i = 0\n\
           while i < n {\n\
             xs[i % 1024] = i\n\
             i += 1\n\
           }\n\
           return xs[0]\n\
         }\n\
         function run_map(n) {\n\
           m = {\"a\": 0, \"b\": 0}\n\
           i = 0\n\
           while i < n {\n\
             m.a = i\n\
             i += 1\n\
           }\n\
           return m.a\n\
         }\n\
         function run_record(n) {\n\
           p = Point { x: 0, y: 0 }\n\
           i = 0\n\
           while i < n {\n\
             p.x = i\n\
             i += 1\n\
           }\n\
           return p.x\n\
         }",
    );
    let shapes: [(&str, &str, f64); 3] = [
        ("list_index", "run_list", 29696.0),
        ("map_dot", "run_map", 29999.0),
        ("record_field", "run_record", 29999.0),
    ];
    const RUNS: usize = 30_000;
    for (label, fname, expected_full) in shapes {
        let func = interp.get_global(fname).unwrap_or_else(|| panic!("{fname} missing"));
        let call_run = |interp: &mut Interpreter, n: i64| -> Value {
            interp.call_function(&func, &[Value::int(n)]).expect("run(n) call")
        };
        let warm = call_run(&mut interp, RUNS as i64);
        assert_eq!(num(&warm), expected_full, "{label}: warm-up result");
        for _ in 0..24 {
            let _ = call_run(&mut interp, 0);
        }

        let start = ALLOCS.load(Ordering::SeqCst);
        COUNTING.store(true, Ordering::SeqCst);
        let zero = call_run(&mut interp, 0);
        COUNTING.store(false, Ordering::SeqCst);
        let zero_allocs = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
        assert_eq!(num(&zero), 0.0, "{label}: zero-iteration result");

        let start = ALLOCS.load(Ordering::SeqCst);
        COUNTING.store(true, Ordering::SeqCst);
        let full = call_run(&mut interp, RUNS as i64);
        COUNTING.store(false, Ordering::SeqCst);
        let full_allocs = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
        assert_eq!(num(&full), expected_full, "{label}: full-run result");

        let delta = full_allocs.saturating_sub(zero_allocs);
        let per_iteration = delta.checked_div(RUNS).unwrap_or(usize::MAX);
        println!(
            "place_write_alloc[{label}]: run(0)={zero_allocs} allocs, run({RUNS})={full_allocs} allocs, delta={delta}, per-iteration={per_iteration}"
        );
        assert_eq!(
            per_iteration, 0,
            "{label}: place write allocated {per_iteration} time(s) per iteration"
        );
        assert!(
            delta < 100,
            "{label}: expected no per-iteration allocation growth, delta={delta}"
        );
    }
}
