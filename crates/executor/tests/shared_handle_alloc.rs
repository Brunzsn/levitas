//! Allocation regression test for the shared-handle collector/task runtime
//! churn issue (#199): cell/task creation and repeated yield_now loops must
//! not allocate a fresh collector workspace or task runtime at every sweep or
//! creation. Each measured run creates a fresh interpreter outside the counted
//! region, parses the fixture outside it, and counts only run_parsed_source.

use std::sync::atomic::Ordering;

use levitas_executor::Interpreter;
use levitas_syntax::parse_source;

#[path = "common/alloc.rs"]
mod common_alloc;
use common_alloc::{CountingAlloc, ALLOCS, BYTES, COUNTING};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

struct Sample {
    allocs: usize,
    bytes: usize,
}

fn measure(label: &str, source: &str) -> Sample {
    let stmts = parse_source(source).expect("parse fixture");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let start_allocs = ALLOCS.load(Ordering::SeqCst);
    let start_bytes = BYTES.load(Ordering::SeqCst);
    COUNTING.store(true, Ordering::SeqCst);
    interp
        .run_parsed_source(&stmts, label)
        .expect("fixture should run");
    COUNTING.store(false, Ordering::SeqCst);
    let allocs = ALLOCS.load(Ordering::SeqCst) - start_allocs;
    let bytes = BYTES.load(Ordering::SeqCst) - start_bytes;
    println!("{label}: {allocs} allocations, {bytes} bytes");
    Sample { allocs, bytes }
}

fn assert_below(label: &str, sample: Sample, max_allocs: usize, max_bytes: usize) {
    assert!(
        sample.allocs > 0 && sample.allocs <= max_allocs,
        "{label}: expected at most {max_allocs} allocations, got {}",
        sample.allocs
    );
    assert!(
        sample.bytes > 0 && sample.bytes <= max_bytes,
        "{label}: expected at most {max_bytes} allocated bytes, got {}",
        sample.bytes
    );
}

#[test]
fn shared_handle_collector_and_task_runtime_allocations_stay_bounded() {
    let retained = measure(
        "create_many_retained",
        include_str!("../../bench/fixtures/scripts/lang_cell/create_many_retained.lv"),
    );
    assert_below("create_many_retained", retained, 3000, 1_000_000);

    let transient = measure(
        "create_many",
        include_str!("../../bench/fixtures/scripts/lang_cell/create_many.lv"),
    );
    assert_below("create_many", transient, 2800, 180_000);

    let cycles = measure(
        "cycle_create_and_sweep",
        include_str!("../../bench/fixtures/scripts/lang_cell/cycle_create_and_sweep.lv"),
    );
    assert_below("cycle_create_and_sweep", cycles, 600, 80_000);

    let yields = measure(
        "yield_now_loop",
        include_str!("../../bench/fixtures/scripts/lang_task/yield_now_loop.lv"),
    );
    assert_below("yield_now_loop", yields, 1400, 120_000);
}
