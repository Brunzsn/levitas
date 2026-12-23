//! Allocation regression test for direct place-operand lowering and the
//! OP_ASSIGN_PLACE local fast path.
//!
//! This is a single-test counting-allocator binary (like
//! record_path_write_alloc): per-call fixed setup (range/map/record creation,
//! frame pool warm state) is calibrated away by comparing allocations at N
//! and 2N iterations after warm-up. Any per-iteration allocation growth
//! makes the 2N count exceed the N count by exactly N * growth; equality is
//! required, so even one allocation per iteration fails. Counts are never
//! divided or truncated.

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
    const LOW: usize = 10_000;
    const HIGH: usize = 20_000;
    let shapes: [(&str, &str); 3] = [
        ("list_index", "run_list"),
        ("map_dot", "run_map"),
        ("record_field", "run_record"),
    ];
    let expected = |label: &str, n: usize| -> f64 {
        if label == "list_index" {
            (((n - 1) / 1024) * 1024) as f64
        } else {
            (n - 1) as f64
        }
    };
    for (label, fname) in shapes {
        let func = interp.get_global(fname).unwrap_or_else(|| panic!("{fname} missing"));
        let call_run = |interp: &mut Interpreter, n: usize| -> Value {
            interp
                .call_function(&func, &[Value::int(n as i64)])
                .expect("run(n) call")
        };
        // Settle all one-time lazy state and frame/map/record pools before
        // calibrating per-call fixed setup against iteration growth.
        for n in [HIGH, LOW, 0, HIGH, LOW] {
            let value = call_run(&mut interp, n);
            assert_eq!(
                num(&value),
                if n == 0 { 0.0 } else { expected(label, n) },
                "{label}: warm run({n}) result"
            );
        }
        for _ in 0..24 {
            let _ = call_run(&mut interp, 0);
        }

        let measure = |interp: &mut Interpreter, n: usize| -> (usize, Value) {
            let start = ALLOCS.load(Ordering::SeqCst);
            COUNTING.store(true, Ordering::SeqCst);
            let value = call_run(interp, n);
            COUNTING.store(false, Ordering::SeqCst);
            let allocs = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
            (allocs, value)
        };

        let (low_allocs, low_value) = measure(&mut interp, LOW);
        assert_eq!(num(&low_value), expected(label, LOW), "{label}: N result");
        let (high_allocs, high_value) = measure(&mut interp, HIGH);
        assert_eq!(num(&high_value), expected(label, HIGH), "{label}: 2N result");

        println!(
            "place_write_alloc[{label}]: N={LOW} allocs={low_allocs}, 2N={HIGH} allocs={high_allocs}, growth={}",
            high_allocs.saturating_sub(low_allocs)
        );
        assert!(
            high_allocs >= low_allocs,
            "{label}: 2N allocated fewer times than N ({high_allocs} < {low_allocs})"
        );
        assert_eq!(
            high_allocs - low_allocs,
            0,
            "{label}: per-iteration allocation growth: N={LOW} allocs={low_allocs}, 2N={HIGH} allocs={high_allocs}"
        );
    }
}
