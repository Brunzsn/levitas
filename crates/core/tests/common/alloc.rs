//! Allocation-counting harness shared by the allocation-accounting test
//! binaries: one allocator implementation with normalized counters (alloc and
//! realloc are counted separately; bytes sums both).

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const MAX_RECORDED_SIZES: usize = 16;

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static REALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);
static SIZE_COUNT: AtomicUsize = AtomicUsize::new(0);
static SIZES: [AtomicUsize; MAX_RECORDED_SIZES] = [
    AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0),
    AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0),
    AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0),
    AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0),
];

#[inline]
fn record(size: usize, reallocation: bool) {
    if COUNTING.load(Ordering::SeqCst) {
        if reallocation {
            REALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        } else {
            ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        }
        ALLOCATED_BYTES.fetch_add(size, Ordering::SeqCst);
        let slot = SIZE_COUNT.fetch_add(1, Ordering::SeqCst);
        if slot < SIZES.len() {
            SIZES[slot].store(size, Ordering::SeqCst);
        }
    }
}

pub struct CountingAlloc;

// SAFETY: every method delegates to System with the same layout/pointer
// arguments and only updates the atomic counters alongside.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        record(layout.size(), false);
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        record(layout.size(), false);
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        record(new_size, true);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// Statistics snapshot for one measured window. Different test binaries read
/// different subsets of these fields.
#[allow(dead_code)]
#[derive(Debug)]
pub struct Stats {
    pub allocs: usize,
    pub reallocs: usize,
    pub bytes: usize,
    pub sizes: [usize; MAX_RECORDED_SIZES],
    pub size_count: usize,
}

pub fn start() {
    ALLOCATIONS.store(0, Ordering::SeqCst);
    REALLOCATIONS.store(0, Ordering::SeqCst);
    ALLOCATED_BYTES.store(0, Ordering::SeqCst);
    SIZE_COUNT.store(0, Ordering::SeqCst);
    for slot in &SIZES {
        slot.store(0, Ordering::SeqCst);
    }
    COUNTING.store(true, Ordering::SeqCst);
}

pub fn stop() -> Stats {
    COUNTING.store(false, Ordering::SeqCst);
    let mut sizes = [0usize; MAX_RECORDED_SIZES];
    for (index, slot) in SIZES.iter().enumerate() {
        sizes[index] = slot.load(Ordering::SeqCst);
    }
    Stats {
        allocs: ALLOCATIONS.load(Ordering::SeqCst),
        reallocs: REALLOCATIONS.load(Ordering::SeqCst),
        bytes: ALLOCATED_BYTES.load(Ordering::SeqCst),
        sizes,
        size_count: SIZE_COUNT.load(Ordering::SeqCst),
    }
}

pub fn measure<R>(f: impl FnOnce() -> R) -> (Stats, R) {
    start();
    let result = f();
    let stats = stop();
    (stats, result)
}

#[allow(dead_code)] // used by the slice/string allocation test binaries
pub fn check_no_reallocs(name: &str, stats: &Stats, expected_allocs: usize) {
    println!(
        "{name}: allocs={} reallocs={} bytes={}",
        stats.allocs, stats.reallocs, stats.bytes
    );
    assert_eq!(stats.allocs, expected_allocs, "{name}: allocation count");
    assert_eq!(stats.reallocs, 0, "{name}: must not reallocate");
}
