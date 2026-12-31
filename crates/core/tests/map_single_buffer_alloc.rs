//! Allocation-counting evidence for single-buffer `Value::map`.
//!
//! This integration-test binary contains a single test and installs
//! its own counting global allocator, so allocation deltas measured
//! below are isolated to this test: counting is enabled only around
//! the measured `Value::map` calls on this thread, and the harness
//! thread is blocked waiting for this test while they run.
//!
//! Expected counts (measured on this implementation):
//! - small (<= 16 pairs) `Value::map`: exactly 1 allocation, the
//!   `Rc<MapVal>` box (which owns the moved pair Vec). Including the
//!   caller's exact-size input buffer (`Vec::with_capacity(4)`, as
//!   `OP_MAKE_MAP` builds): exactly 2 allocations -- pair buffer +
//!   `Rc<MapVal>` box -- with no second pair buffer.
//! - empty `Value::map`: exactly 1 allocation (the Rc box only; an
//!   empty Vec allocates no buffer).
//! - indexed (64 pairs, > 16): temporary hash storage plus the Rc box,
//!   with no allocation large enough to hold a second pair buffer.
//!   Including the caller's input buffer, no extra pair buffer is
//!   allocated.

use std::hint::black_box;

use levitas_core::value::Value;

#[path = "common/alloc.rs"]
mod alloc;
use alloc::{CountingAlloc, measure};

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn int_pairs(n: usize) -> Vec<(Value, Value)> {
    let mut pairs = Vec::with_capacity(n);
    for i in 0..n {
        pairs.push((Value::int(i as i64), Value::int(i as i64 * 10)));
    }
    pairs
}

#[test]
fn value_map_is_single_buffer() {
    let pair_size = std::mem::size_of::<(Value, Value)>();

    // Warm up every measured path once (small, empty, indexed) so any
    // one-time lazy state (e.g. HashMap RandomState keys) is settled
    // before counting starts.
    black_box(Value::map(int_pairs(4)).expect("warm small"));
    black_box(Value::map(Vec::new()).expect("warm empty"));
    black_box(Value::map(int_pairs(64)).expect("warm indexed"));

    // Sanity: the counter really counts -- a temporary Value::str key
    // is the single Rc<StrVal> allocation. The exact deltas below are
    // therefore not vacuous.
    let (probe, _) = measure(|| black_box(Value::str("probe")));
    println!("probe Value::str: count={} bytes={}", probe.allocs, probe.bytes);
    assert_eq!(probe.allocs, 1);
    assert_eq!(probe.reallocs, 0);

    // Small map (4 pairs, linear path): Value::map itself allocates
    // exactly once -- the Rc<MapVal> box. The input buffer was built
    // outside the measured window.
    let pairs = int_pairs(4);
    let (small, m) = measure(|| Value::map(pairs).expect("small map"));
    println!(
        "small4 map-only: count={} bytes={} sizes={:?}",
        small.allocs,
        small.bytes,
        &small.sizes[..small.size_count]
    );
    assert_eq!(small.allocs, 1, "Value::map (small) must allocate only the Rc<MapVal> box");
    assert_eq!(small.reallocs, 0);
    assert!(
        small.bytes >= std::mem::size_of::<levitas_core::value::MapVal>(),
        "single allocation must hold the Rc<MapVal> payload"
    );
    let rc_bytes = small.bytes;
    assert_eq!(m.map_pairs().expect("map").len(), 4);
    assert_eq!(m.map_pairs().expect("map")[3], (Value::int(3), Value::int(30)));

    // Total for a 4-entry literal including the caller's input
    // buffer: exactly 2 allocations (buffer + Rc<MapVal> box), exactly
    // 4 * pair_size + rc_bytes bytes -- no second pair buffer.
    let (small_total, m) = measure(|| {
        let mut pairs = Vec::with_capacity(4);
        for i in 0..4 {
            pairs.push((Value::int(i as i64), Value::int(i as i64 * 10)));
        }
        Value::map(pairs).expect("small map total")
    });
    println!(
        "small4 total: count={} bytes={} sizes={:?}",
        small_total.allocs,
        small_total.bytes,
        &small_total.sizes[..small_total.size_count]
    );
    assert_eq!(small_total.allocs, 2, "buffer + Rc box only");
    assert_eq!(small_total.reallocs, 0);
    assert_eq!(small_total.bytes, 4 * pair_size + rc_bytes);
    assert_eq!(m.map_pairs().expect("map").len(), 4);

    // Empty map: exactly 1 allocation (Rc<MapVal> box only), same box size.
    let (empty, m) = measure(|| Value::map(Vec::new()).expect("empty map"));
    println!("empty map-only: count={} bytes={}", empty.allocs, empty.bytes);
    assert_eq!(empty.allocs, 1);
    assert_eq!(empty.reallocs, 0);
    assert_eq!(empty.bytes, rc_bytes);
    assert_eq!(m.map_pairs().expect("map").len(), 0);

    // Indexed map (64 pairs): temporary hash buffers plus the Rc<MapVal>
    // box, and no allocation large enough to be a second pair buffer.
    let pairs = int_pairs(64);
    let (indexed, m) = measure(|| Value::map(pairs).expect("indexed map"));
    let second_buffer_bytes = 64 * pair_size;
    println!(
        "indexed64 map-only: count={} bytes={} sizes={:?} pair_buffer={}",
        indexed.allocs,
        indexed.bytes,
        &indexed.sizes[..indexed.size_count],
        second_buffer_bytes
    );
    assert_eq!(indexed.reallocs, 0);
    assert_eq!(indexed.size_count, indexed.allocs, "one recorded size per allocation");
    assert!(
        indexed.sizes[..indexed.size_count]
            .iter()
            .all(|&size| size < second_buffer_bytes),
        "no allocation may be large enough to hold a second pair buffer ({second_buffer_bytes} bytes)"
    );
    assert!(
        indexed.bytes >= 64 * std::mem::size_of::<u64>(),
        "hash storage for 64 keys must be allocated"
    );
    assert!(indexed.sizes[..indexed.size_count].contains(&rc_bytes));
    assert_eq!(m.map_pairs().expect("map").len(), 64);
    assert_eq!(m.map_pairs().expect("map")[63], (Value::int(63), Value::int(630)));

    // Indexed total including the caller's input buffer: the caller's
    // buffer plus the same map-only allocations, no second pair buffer.
    let (indexed_total, m) = measure(|| {
        let mut pairs = Vec::with_capacity(64);
        for i in 0..64 {
            pairs.push((Value::int(i as i64), Value::int(i as i64 * 10)));
        }
        Value::map(pairs).expect("indexed map total")
    });
    println!(
        "indexed64 total: count={} bytes={} sizes={:?}",
        indexed_total.allocs,
        indexed_total.bytes,
        &indexed_total.sizes[..indexed_total.size_count]
    );
    assert_eq!(indexed_total.reallocs, 0);
    assert_eq!(
        indexed_total.allocs,
        indexed.allocs + 1,
        "the only extra allocation is the caller's input buffer"
    );
    assert!(
        indexed_total.sizes[..indexed_total.size_count].contains(&second_buffer_bytes),
        "the caller's own input buffer is the one pair-sized allocation"
    );
    assert_eq!(m.map_pairs().expect("map").len(), 64);
    // Byte accounting closes exactly: input buffer plus the same
    // index+Rc bytes as the map-only window, nothing else.
    assert_eq!(indexed_total.bytes, second_buffer_bytes + indexed.bytes);

    // Duplicate-heavy compaction (indexed path, 100 duplicates of one
    // key): folds to length 1, first key object and last value kept.
    // The fold happens in place on the caller's input buffer, retaining
    // its capacity without a shrink reallocation.
    let mut pairs = Vec::with_capacity(100);
    for i in 0..100 {
        pairs.push((Value::int(1), Value::int(i)));
    }
    let input_ptr = pairs.as_ptr();
    let m = Value::map(pairs).expect("dup-heavy map");
    let built = m.map_pairs().expect("map");
    println!("dup100: len={} capacity={} pair={built:?}", built.len(), built.capacity());
    assert_eq!(built.len(), 1);
    assert_eq!(built[0], (Value::int(1), Value::int(99)));
    assert_eq!(built.as_ptr(), input_ptr, "fold reuses the caller's pair buffer in place");
    assert!(built.capacity() >= 100, "input capacity retained; truncate does not shrink");

    // Distinct numeric runtime types are distinct keys: int(1) and
    // float(1.0) coexist in insertion order.
    let m = Value::map(vec![
        (Value::int(1), Value::str("a")),
        (Value::float(1.0), Value::str("b")),
    ])
    .expect("distinct int/float map keys");
    assert_eq!(m.map_pairs().expect("map").len(), 2);
    assert_eq!(m.repr(), "{1: \"a\", 1: \"b\"}");
    assert_eq!(m.map_get(&Value::int(1)), Some(&Value::str("a")));
    assert_eq!(m.map_get(&Value::float(1.0)), Some(&Value::str("b")));
    assert!(matches!(&m.map_pairs().expect("map")[0].0, Value::Number(levitas_core::Number::Int(1))));
    assert!(matches!(&m.map_pairs().expect("map")[1].0, Value::Number(levitas_core::Number::Float(_))));
}
