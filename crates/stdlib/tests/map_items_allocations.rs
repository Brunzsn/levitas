// Allocation evidence for map.items(), in its own test binary so the
// counting global allocator below only measures this file's calls.
//
// map.items() on an N-entry map allocates exactly the fresh-list
// materialization its semantics require under the current
// Value::List(Rc<Vec<Value>>) + canonical Pair record representation:
// one outer Vec buffer + one outer Rc box + per entry one Pair fields
// Vec buffer + one Rc<RecordVal> box = 2 + 2*N allocations, and zero
// reallocations (the outer Vec and every fields Vec are presized to
// their exact final capacity). The per-pair allocations are intrinsic
// to that representation: each returned Pair is an independently
// mutable record, so pairs cannot be shared or cached across calls.
//
// keys()/values() are the control: one Vec buffer + one Rc box = 2.
//
// This binary contains exactly one test, so no sibling test can allocate
// between the counter snapshots (the harness runs this single test thread
// while its main thread waits).

mod common;

use common::CountingAlloc;
use levitas_core::Value;
use levitas_std_test_support::Counts;
use levitas_stdlib::call_method_on_value;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

fn counts() -> Counts {
    GLOBAL.snapshot()
}

fn delta(before: Counts) -> Counts {
    GLOBAL.snapshot().since(before)
}

#[test]
fn map_items_allocation_floor_is_exact_and_realloc_free() {
    // Every receiver is built before any measured region, so the
    // counter only sees the calls themselves. Integer keys/values
    // clone without allocating, so any allocation counted is list
    // materialization itself.
    let mut map64 = Value::map((0..64).map(|i| (Value::int(i), Value::int(i * 10))).collect()).unwrap();
    let mut empty = Value::map(vec![]).unwrap();
    let entries = map64.map_pairs().unwrap().len();
    assert_eq!(entries, 64);

    // Warm up (any one-off lazy initialization), then measure each
    // call shape exactly once with its result kept alive.
    for method in ["items", "keys", "values"] {
        let warmed = call_method_on_value(&mut map64, method, &[], 1).unwrap();
        std::hint::black_box(&warmed);
    }
    let warmed_empty = call_method_on_value(&mut empty, "items", &[], 1).unwrap();
    std::hint::black_box(&warmed_empty);

    // items(): outer Vec (1) + outer Rc box (1) + 64 Pair fields Vec
    // buffers + 64 Rc<RecordVal> boxes = 130 fresh allocations, 0
    // reallocations.
    let before = counts();
    let items = call_method_on_value(&mut map64, "items", &[], 1).unwrap();
    std::hint::black_box(&items);
    assert_eq!(delta(before).events(), (130, 0), "items() must allocate exactly 2 + 2*64 with no growth");
    assert_eq!(items.list_items().unwrap().len(), 64);
    drop(items);

    // Control: keys() and values() materialize one flat list each --
    // one Vec buffer + one Rc box, no per-element allocations.
    let before = counts();
    let keys = call_method_on_value(&mut map64, "keys", &[], 1).unwrap();
    std::hint::black_box(&keys);
    assert_eq!(delta(before).events(), (2, 0), "keys() control must stay at one Vec + one Rc box");
    drop(keys);

    let before = counts();
    let values = call_method_on_value(&mut map64, "values", &[], 1).unwrap();
    std::hint::black_box(&values);
    assert_eq!(delta(before).events(), (2, 0), "values() control must stay at one Vec + one Rc box");
    drop(values);

    // Empty map: the presized outer Vec allocates nothing at capacity
    // 0; only the result Rc box remains.
    let before = counts();
    let empty_items = call_method_on_value(&mut empty, "items", &[], 1).unwrap();
    std::hint::black_box(&empty_items);
    assert_eq!(delta(before).events(), (1, 0), "empty items() must allocate only the result Rc box");
    assert_eq!(empty_items, Value::list(vec![]));
    drop(empty_items);
}
