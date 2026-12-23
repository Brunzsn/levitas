//! Dev-only allocation-counting support shared by the `stdlib` and
//! `levitas-std` integration tests.
//!
//! Counting rule: every successful `alloc`/`alloc_zeroed` is one fresh
//! allocation; every successful `realloc` is one reallocation and is not
//! counted as a fresh allocation. `bytes` is the total requested size of
//! those events (the layout size for fresh allocations, `new_size` for
//! reallocations). Tests snapshot before and take a delta around the code
//! under test.

#![deny(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

pub struct CountingAlloc {
    allocations: AtomicUsize,
    reallocations: AtomicUsize,
    bytes: AtomicUsize,
}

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
        Self {
            allocations: AtomicUsize::new(0),
            reallocations: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
        }
    }

    pub fn snapshot(&self) -> Counts {
        Counts {
            allocations: self.allocations.load(Ordering::SeqCst),
            reallocations: self.reallocations.load(Ordering::SeqCst),
            bytes: self.bytes.load(Ordering::SeqCst),
        }
    }

    pub fn measure<R>(&self, f: impl FnOnce() -> R) -> (Counts, R) {
        let before = self.snapshot();
        let result = f();
        (self.snapshot().since(before), result)
    }

    #[inline]
    fn record_alloc(&self, size: usize) {
        self.allocations.fetch_add(1, Ordering::SeqCst);
        self.bytes.fetch_add(size, Ordering::SeqCst);
    }

    #[inline]
    fn record_realloc(&self, new_size: usize) {
        self.reallocations.fetch_add(1, Ordering::SeqCst);
        self.bytes.fetch_add(new_size, Ordering::SeqCst);
    }
}

// This module is the crate's only unsafe boundary: it implements
// `GlobalAlloc` by delegating every operation directly to `System` with the
// same layout/pointer arguments and only updates the counters alongside a
// non-null result.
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
