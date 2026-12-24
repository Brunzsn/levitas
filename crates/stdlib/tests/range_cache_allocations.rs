// Allocation evidence for the shared `range()` template cache, in its
// own test binary so the counting global allocator below only measures
// this file's calls.
//
// A first `range()` call for a fresh spec materializes the list: one
// presized Vec buffer plus one `Rc` box = 2 allocations, 0 reallocations.
// Every later call for the same validated spec is a cache hit returning a
// clone of the cached template `Rc` -- a refcount bump, zero allocations.
// The normalized empty template does the same for every count-0 shape. A
// spec above the per-entry element cap is never cached: 2 allocations on
// every call. Mutating a cached result pays the one COW clone (buffer +
// `Rc` box = 2, spare capacity so 0 reallocations).
//
// This binary contains exactly one test, so no sibling test can allocate
// between the counter snapshots. Integer elements clone and drop without
// allocating, so the counts are exact.

mod common;

use common::CountingAlloc;
use levitas_core::Value;
use levitas_std_test_support::Counts;
use levitas_stdlib::{call_builtin, call_method_on_value};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

fn counts() -> Counts {
    GLOBAL.snapshot()
}

fn delta(before: Counts) -> Counts {
    GLOBAL.snapshot().since(before)
}

fn range_of(args: &[Value]) -> Value {
    call_builtin("range", args, 1, &[]).unwrap()
}

fn len_of(value: &Value) -> usize {
    match value {
        Value::List(items) => items.len(),
        other => panic!("range() must return a list, got {}", other.type_name()),
    }
}

#[test]
fn range_template_allocation_counts() {
    // Warm up (unmeasured): settle the thread-local cache
    // initialization (its entry Vec is created at full bounded
    // capacity there) and populate the templates measured as hits
    // below -- the two bench shapes `range(512)` and
    // `range(0, 512, 2)`, plus the empty template.
    drop(range_of(&[Value::int(1)]));
    drop(range_of(&[Value::int(512)]));
    drop(range_of(&[Value::int(0), Value::int(512), Value::int(2)]));
    drop(range_of(&[Value::int(0)]));

    // Cache hits: 10 calls each for both bench shapes allocate
    // nothing at all (one `Rc` refcount bump per call).
    {
        let before = counts();
        for _ in 0..10 {
            let xs = range_of(&[Value::int(512)]);
            std::hint::black_box(len_of(&xs));
        }
        assert_eq!(delta(before).events(), (0, 0), "repeated range(512) hits must allocate 0");
    }
    {
        let before = counts();
        for _ in 0..10 {
            let xs = range_of(&[Value::int(0), Value::int(512), Value::int(2)]);
            std::hint::black_box(len_of(&xs));
        }
        assert_eq!(delta(before).events(), (0, 0), "repeated range(0, 512, 2) hits must allocate 0");
    }
    {
        // Every count-0 shape shares the normalized empty template
        // warmed above.
        let before = counts();
        for _ in 0..10 {
            std::hint::black_box(len_of(&range_of(&[Value::int(0)])));
            std::hint::black_box(len_of(&range_of(&[Value::int(5), Value::int(5)])));
            std::hint::black_box(len_of(&range_of(&[Value::int(0), Value::int(5), Value::int(-1)])));
        }
        assert_eq!(delta(before).events(), (0, 0), "repeated count-0 range() calls must allocate 0");
    }

    // First call for a novel spec pays the materialization cost once
    // (Vec buffer + `Rc` box, no realloc).
    {
        let before = counts();
        let xs = range_of(&[Value::int(10_000), Value::int(10_512)]);
        assert_eq!(delta(before).events(), (2, 0), "first call for a distinct spec must allocate buffer + Rc box");
        assert_eq!(len_of(&xs), 512);
        assert_eq!(xs.list_items().unwrap()[0], Value::int(10_000));
        assert_eq!(xs.list_items().unwrap()[511], Value::int(10_511));
    }
    // ...and the identical second call is a zero-allocation hit.
    {
        let before = counts();
        let xs = range_of(&[Value::int(10_000), Value::int(10_512)]);
        assert_eq!(delta(before).events(), (0, 0), "second call for the same spec must hit the cache");
        assert_eq!(len_of(&xs), 512);
    }

    // Mutate-after-range pays exactly one COW clone (buffer + `Rc` box,
    // spare capacity so the append fits). The template itself is
    // untouched, so the next `range(512)` is still the original
    // 512 elements.
    {
        let mut xs = range_of(&[Value::int(512)]);
        let before = counts();
        call_method_on_value(&mut xs, "append", &[Value::int(999)], 1).unwrap();
        assert_eq!(delta(before).events(), (2, 0), "append on a cached template must COW-clone exactly once");
        assert_eq!(len_of(&xs), 513);
        let fresh = range_of(&[Value::int(512)]);
        assert_eq!(len_of(&fresh), 512);
        assert_eq!(fresh.list_items().unwrap()[511], Value::int(511));
    }

    // Above the per-entry cap (65,536 elements) a spec is never cached:
    // every call pays the fresh 2 allocations.
    {
        let before = counts();
        let xs = range_of(&[Value::int(70_000)]);
        assert_eq!(delta(before).events(), (2, 0), "oversized range() must materialize fresh");
        assert_eq!(len_of(&xs), 70_000);
    }
    {
        let before = counts();
        let xs = range_of(&[Value::int(70_000)]);
        assert_eq!(delta(before).events(), (2, 0), "oversized range() must never hit a cache");
        assert_eq!(len_of(&xs), 70_000);
    }
}
