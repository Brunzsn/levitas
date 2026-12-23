//! Allocation regression test for immutable module imports/exports (#184).
//!
//! Namespace attribute reads, from-import reads, imported calls, and
//! namespace-qualified module calls all resolve through dense slots (with
//! statically linked export targets), so after pool/registry warm-up a loop
//! iteration performs zero allocations. The twin-run subtraction cancels
//! per-run setup exactly like the other allocation test binaries.

use std::sync::atomic::Ordering;

use levitas_core::Value;
use levitas_executor::Interpreter;
pub mod common;
use common::TempProject;
#[path = "common/alloc.rs"]
mod common_alloc;
use common_alloc::{CountingAlloc, ALLOCS, COUNTING};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn num(value: &Value) -> i64 {
    match value {
        Value::Number(levitas_core::Number::Int(n)) => *n,
        other => panic!("expected integer, got {}", other.repr()),
    }
}

#[test]
fn module_import_reads_and_calls_allocate_zero_per_iteration() {
    let project = TempProject::new("module-import-alloc");
    project.write("util.lv", "factor = 3\nfunction triple(x) { return x * 3 }\n");
    project.write(
        "main.lv",
        "import util\n\
         from util import factor, triple\n\
         function attr(n) { s = 0\n i = 0\n while i < n { s += util.factor\n i += 1 }\n return s }\n\
         function read(n) { s = 0\n i = 0\n while i < n { s += factor\n i += 1 }\n return s }\n\
         function call(n) { s = 0\n i = 0\n while i < n { s += triple(i)\n i += 1 }\n return s }\n\
         function nscall(n) { s = 0\n i = 0\n while i < n { s += util.triple(i)\n i += 1 }\n return s }\n\
         result = 1\n",
    );
    let mut interp = Interpreter::new();
    interp.run_entry_file(&project.entry()).expect("entry should run");

    const N: i64 = 2000;
    let expect = |kind: &str, n: i64| -> i64 {
        match kind {
            "attr" | "read" => 3 * n,
            "call" | "nscall" => 3 * (n * (n - 1) / 2),
            _ => unreachable!(),
        }
    };

    for kind in ["attr", "read", "call", "nscall"] {
        let func = interp.get_global(kind).unwrap_or_else(|| panic!("missing {}", kind));
        let call = |interp: &mut Interpreter, n: i64| -> Value {
            interp
                .call_function(&func, &[Value::int(n)])
                .expect("call should succeed")
        };
        // Warm frame/task pools and any lazily grown registries.
        assert_eq!(num(&call(&mut interp, N)), expect(kind, N), "warm {}", kind);
        for _ in 0..24 {
            assert_eq!(num(&call(&mut interp, 0)), 0, "warm-empty {}", kind);
        }

        let start = ALLOCS.load(Ordering::SeqCst);
        COUNTING.store(true, Ordering::SeqCst);
        let zero = call(&mut interp, 0);
        COUNTING.store(false, Ordering::SeqCst);
        let zero_allocs = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
        assert_eq!(num(&zero), 0, "empty {}", kind);

        let start = ALLOCS.load(Ordering::SeqCst);
        COUNTING.store(true, Ordering::SeqCst);
        let full = call(&mut interp, N);
        COUNTING.store(false, Ordering::SeqCst);
        let full_allocs = ALLOCS.load(Ordering::SeqCst).saturating_sub(start);
        assert_eq!(num(&full), expect(kind, N), "full {}", kind);

        let delta = full_allocs.saturating_sub(zero_allocs);
        println!(
            "module_import_alloc[{kind}]: run(0)={zero_allocs} allocs, run({N})={full_allocs} allocs, delta={delta}"
        );
        assert_eq!(
            delta, 0,
            "{kind}: expected zero allocations across {N} iterations (run(0)={zero_allocs}, run({N})={full_allocs})"
        );
    }
}
