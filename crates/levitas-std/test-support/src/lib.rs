//! Dev-only allocation-counting support shared by the `stdlib` and
//! `levitas-std` integration tests.
//!
//! Counting rule: every successful `alloc`/`alloc_zeroed` on the measuring
//! thread is one fresh allocation; every successful `realloc` on that thread
//! is one reallocation and is not counted as a fresh allocation. `bytes` is
//! the total requested size of those events (the layout size for fresh
//! allocations, `new_size` for reallocations). Tests snapshot before and take
//! a delta around the code under test.
//!
//! Counters are thread-local: the test body runs on a libtest worker thread
//! while the harness main thread can allocate concurrently for runner/output
//! bookkeeping. Counting only allocations made on the measuring thread keeps
//! synchronous exact-count assertions deterministic without masking any
//! allocation made by the code under test.

#![deny(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[derive(Clone, Copy)]
struct LocalCounts {
    allocations: usize,
    reallocations: usize,
    bytes: usize,
}

thread_local! {
    static LOCAL_COUNTS: Cell<LocalCounts> = const {
        Cell::new(LocalCounts {
            allocations: 0,
            reallocations: 0,
            bytes: 0,
        })
    };
}

pub struct CountingAlloc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counts {
    pub allocations: usize,
    pub reallocations: usize,
    pub bytes: usize,
}

impl Counts {
    pub fn since(self, before: Counts) -> Counts {
        Counts {
            allocations: self.allocations - before.allocations,
            reallocations: self.reallocations - before.reallocations,
            bytes: self.bytes - before.bytes,
        }
    }

    pub fn events(self) -> (usize, usize) {
        (self.allocations, self.reallocations)
    }
}

impl CountingAlloc {
    pub const fn new() -> Self {
        Self
    }

    pub fn snapshot(&self) -> Counts {
        let counts = LOCAL_COUNTS.with(|cell| cell.get());
        Counts {
            allocations: counts.allocations,
            reallocations: counts.reallocations,
            bytes: counts.bytes,
        }
    }

    pub fn measure<R>(&self, f: impl FnOnce() -> R) -> (Counts, R) {
        let before = self.snapshot();
        let result = f();
        (self.snapshot().since(before), result)
    }

    #[inline]
    fn record_alloc(&self, size: usize) {
        // `try_with` ignores late allocations during thread-local teardown;
        // the const-initialized cell performs no allocation itself.
        let _ = LOCAL_COUNTS.try_with(|cell| {
            let mut counts = cell.get();
            counts.allocations = counts.allocations.wrapping_add(1);
            counts.bytes = counts.bytes.wrapping_add(size);
            cell.set(counts);
        });
    }

    #[inline]
    fn record_realloc(&self, new_size: usize) {
        let _ = LOCAL_COUNTS.try_with(|cell| {
            let mut counts = cell.get();
            counts.reallocations = counts.reallocations.wrapping_add(1);
            counts.bytes = counts.bytes.wrapping_add(new_size);
            cell.set(counts);
        });
    }
}

// This module is the crate's only unsafe boundary: it implements
// `GlobalAlloc` by delegating every operation directly to `System` with the
// same layout/pointer arguments and only updates the thread-local counters
// alongside a non-null result.
#[allow(unsafe_code)]
mod global_alloc {
    use super::*;

    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                self.record_alloc(layout.size());
            }
            ptr
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc_zeroed(layout) };
            if !ptr.is_null() {
                self.record_alloc(layout.size());
            }
            ptr
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) };
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
            if !new_ptr.is_null() {
                self.record_realloc(new_size);
            }
            new_ptr
        }
    }
}
