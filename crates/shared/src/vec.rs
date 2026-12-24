//! Single-allocation copy-on-write growable vector.

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::mem::{self, size_of};
use std::ops::Deref;
use std::ptr::{self, NonNull};

#[repr(C)]
struct Header {
    strong: Cell<usize>,
    len: usize,
    /// Inline capacity, or [`HEAP_TAG`] when a `Vec<T>` lives in the
    /// trailing storage.
    cap: usize,
}

const HEAP_TAG: usize = usize::MAX;

fn align_up(value: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    value
        .checked_add(align - 1)
        .map(|rounded| rounded & !(align - 1))
        .expect("SharedVec layout overflow")
}

fn data_offset<T>() -> usize {
    let align = align_of::<T>().max(align_of::<Vec<T>>());
    align_up(size_of::<Header>(), align)
}

fn alloc_align<T>() -> usize {
    align_of::<Header>()
        .max(align_of::<T>())
        .max(align_of::<Vec<T>>())
}

fn inline_layout<T>(cap: usize) -> Layout {
    let offset = data_offset::<T>();
    let bytes = cap
        .checked_mul(size_of::<T>())
        .and_then(|b| offset.checked_add(b))
        .expect("SharedVec capacity overflow");
    let align = alloc_align::<T>();
    let bytes = align_up(bytes, align);
    Layout::from_size_align(bytes, align).expect("SharedVec layout")
}

fn heap_layout<T>() -> Layout {
    let offset = data_offset::<T>();
    let bytes = align_up(offset + size_of::<Vec<T>>(), alloc_align::<T>());
    Layout::from_size_align(bytes, alloc_align::<T>()).expect("SharedVec heap layout")
}

unsafe fn alloc_inline<T>(cap: usize) -> NonNull<Header> {
    let layout = inline_layout::<T>(cap);
    let ptr = unsafe { alloc(layout) };
    if ptr.is_null() {
        handle_alloc_error(layout);
    }
    let header = ptr as *mut Header;
    unsafe {
        ptr::write(
            header,
            Header {
                strong: Cell::new(1),
                len: 0,
                cap,
            },
        );
    }
    unsafe { NonNull::new_unchecked(header) }
}

unsafe fn alloc_heap<T>(vec: Vec<T>) -> NonNull<Header> {
    let layout = heap_layout::<T>();
    let ptr = unsafe { alloc(layout) };
    if ptr.is_null() {
        handle_alloc_error(layout);
    }
    let header = ptr as *mut Header;
    let len = vec.len();
    unsafe {
        ptr::write(
            header,
            Header {
                strong: Cell::new(1),
                len,
                cap: HEAP_TAG,
            },
        );
        let slot = (ptr as *mut u8).add(data_offset::<T>()) as *mut Vec<T>;
        ptr::write(slot, vec);
    }
    unsafe { NonNull::new_unchecked(header) }
}

/// Single-allocation reference-counted vector used for list and bytes values.
///
/// Cloning is a refcount bump. Values built through the inline construction
/// helpers ([`from_exact_iter`](Self::from_exact_iter),
/// [`from_iter_with_len`](Self::from_iter_with_len),
/// [`from_fn`](Self::from_fn), [`try_from_fn`](Self::try_from_fn)) place the
/// header and all elements in one allocation. Values wrapped from a caller's
/// `Vec` keep that `Vec`'s buffer and capacity in a heap-mode header, so
/// unique mutation reuses the existing buffer exactly like the previous
/// `Rc<Vec<T>>` representation.
pub struct SharedVec<T> {
    ptr: NonNull<Header>,
    _marker: PhantomData<T>,
}

impl<T> SharedVec<T> {
    unsafe fn header(&self) -> &Header {
        unsafe { self.ptr.as_ref() }
    }

    #[inline]
    fn is_heap(&self) -> bool {
        unsafe { self.header().cap == HEAP_TAG }
    }

    unsafe fn heap_vec(&self) -> *mut Vec<T> {
        unsafe { (self.ptr.as_ptr() as *mut u8).add(data_offset::<T>()) as *mut Vec<T> }
    }

    unsafe fn inline_data(&self) -> *mut T {
        unsafe { (self.ptr.as_ptr() as *mut u8).add(data_offset::<T>()) as *mut T }
    }

    /// Wrap an existing `Vec` preserving its buffer, capacity, and pointer.
    /// An empty zero-capacity `Vec` is stored inline (one header allocation).
    pub fn from_vec(vec: Vec<T>) -> Self {
        if vec.capacity() == 0 {
            drop(vec);
            let ptr = unsafe { alloc_inline::<T>(0) };
            return Self {
                ptr,
                _marker: PhantomData,
            };
        }
        Self {
            ptr: unsafe { alloc_heap(vec) },
            _marker: PhantomData,
        }
    }

    /// Build an inline vector from exactly `len` items yielded by `iter`.
    /// One allocation for the header and elements; no reallocation.
    pub fn from_iter_with_len<I: Iterator<Item = T>>(mut iter: I, len: usize) -> Self {
        let mut builder = InlineBuilder::<T>::with_capacity(len);
        for _ in 0..len {
            match iter.next() {
                Some(item) => builder.push(item),
                None => break,
            }
        }
        builder.finish()
    }

    /// Build an inline vector from an `ExactSizeIterator` in one allocation.
    pub fn from_exact_iter<I: ExactSizeIterator<Item = T>>(iter: I) -> Self {
        let len = iter.len();
        Self::from_iter_with_len(iter, len)
    }

    /// Build an inline vector by calling `f(i)` for `i in 0..len`.
    pub fn from_fn(len: usize, mut f: impl FnMut(usize) -> T) -> Self {
        let mut builder = InlineBuilder::<T>::with_capacity(len);
        for i in 0..len {
            builder.push(f(i));
        }
        builder.finish()
    }

    /// Fallible inline construction: on error, already-produced elements are
    /// dropped and the allocation is freed before returning `Err`.
    pub fn try_from_fn<E>(len: usize, mut f: impl FnMut(usize) -> Result<T, E>) -> Result<Self, E> {
        let mut builder = InlineBuilder::<T>::with_capacity(len);
        for i in 0..len {
            let item = f(i)?;
            builder.push(item);
        }
        Ok(builder.finish())
    }

    /// Clone a slice into a fresh inline allocation (one allocation).
    pub fn from_slice_cloned(slice: &[T]) -> Self
    where
        T: Clone,
    {
        Self::from_iter_with_len(slice.iter().cloned(), slice.len())
    }

    #[inline]
    pub fn len(&self) -> usize {
        unsafe {
            let header = self.header();
            if header.cap == HEAP_TAG {
                (*self.heap_vec()).len()
            } else {
                header.len
            }
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        unsafe {
            let header = self.header();
            if header.cap == HEAP_TAG {
                (*self.heap_vec()).capacity()
            } else {
                header.cap
            }
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        unsafe {
            let header = self.header();
            if header.cap == HEAP_TAG {
                (*self.heap_vec()).as_slice()
            } else {
                let data = self.inline_data() as *const T;
                std::slice::from_raw_parts(data, header.len)
            }
        }
    }

    #[inline]
    pub fn as_ptr(&self) -> *const T {
        self.as_slice().as_ptr()
    }

    pub fn to_vec(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.as_slice().to_vec()
    }

    #[inline]
    pub fn strong_count(&self) -> usize {
        unsafe { self.header().strong.get() }
    }

    #[inline]
    pub fn ptr_id(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }

    /// Copy-on-write access to the underlying growable `Vec<T>`.
    ///
    /// - Uniquely owned heap-mode: returns the existing `Vec` unchanged
    ///   (zero allocations, pointer/capacity preserved).
    /// - Uniquely owned inline-mode: moves elements into a fresh `Vec` with
    ///   `len + unique_extra` capacity and switches this handle to heap mode.
    /// - Shared: clones the elements into a fresh `Vec` with `len +
    ///   shared_extra` capacity and switches this handle to a fresh heap-mode
    ///   allocation; the old allocation stays untouched for aliases.
    pub fn make_mut_reserve(&mut self, unique_extra: usize, shared_extra: usize) -> &mut Vec<T>
    where
        T: Clone,
    {
        let header = self.ptr.as_ptr();
        let strong = unsafe { (*header).strong.get() };
        if strong == 1 {
            if self.is_heap() {
                return unsafe { &mut *self.heap_vec() };
            }
            let len = unsafe { (*header).len };
            let capacity = len
                .checked_add(unique_extra)
                .expect("SharedVec capacity overflow");
            let mut vec = Vec::with_capacity(capacity);
            unsafe {
                let data = self.inline_data();
                for i in 0..len {
                    vec.push(ptr::read(data.add(i)));
                }
                // Elements were moved out; the old allocation must not drop
                // them again when the handle is replaced below.
                (*header).len = 0;
            }
            let new = Self {
                ptr: unsafe { alloc_heap(vec) },
                _marker: PhantomData,
            };
            let old = mem::replace(self, new);
            drop(old);
            return unsafe { &mut *self.heap_vec() };
        }

        let len = self.len();
        let capacity = len
            .checked_add(shared_extra)
            .expect("SharedVec capacity overflow");
        let mut vec = Vec::with_capacity(capacity);
        vec.extend_from_slice(self.as_slice());
        let new = Self {
            ptr: unsafe { alloc_heap(vec) },
            _marker: PhantomData,
        };
        let old = mem::replace(self, new);
        drop(old);
        unsafe { &mut *self.heap_vec() }
    }
}

impl<T: Clone> Clone for SharedVec<T> {
    fn clone(&self) -> Self {
        unsafe {
            let header = self.header();
            let strong = header.strong.get();
            debug_assert!(strong > 0, "clone of dropped SharedVec");
            header.strong.set(strong + 1);
        }
        Self {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<T> Drop for SharedVec<T> {
    fn drop(&mut self) {
        unsafe {
            let header = self.ptr.as_ptr();
            let strong = (*header).strong.get();
            debug_assert!(strong > 0);
            if strong > 1 {
                (*header).strong.set(strong - 1);
                return;
            }
            let cap = (*header).cap;
            if cap == HEAP_TAG {
                let vec = self.heap_vec();
                ptr::drop_in_place(vec);
                dealloc(header as *mut u8, heap_layout::<T>());
            } else {
                let len = (*header).len;
                let data = self.inline_data();
                for i in 0..len {
                    ptr::drop_in_place(data.add(i));
                }
                dealloc(header as *mut u8, inline_layout::<T>(cap));
            }
        }
    }
}

impl<T> Deref for SharedVec<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T: PartialEq> PartialEq for SharedVec<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for SharedVec<T> {}

impl<T: fmt::Debug> fmt::Debug for SharedVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
    }
}

/// Panic-safe builder for an inline allocation: drops already-pushed elements
/// and frees the allocation if dropped before [`finish`](Self::finish).
struct InlineBuilder<T> {
    ptr: NonNull<Header>,
    filled: usize,
    cap: usize,
    _marker: PhantomData<T>,
}

impl<T> InlineBuilder<T> {
    fn with_capacity(cap: usize) -> Self {
        Self {
            ptr: unsafe { alloc_inline::<T>(cap) },
            filled: 0,
            cap,
            _marker: PhantomData,
        }
    }

    fn push(&mut self, value: T) {
        assert!(
            self.filled < self.cap,
            "SharedVec builder capacity exceeded"
        );
        unsafe {
            let data = (self.ptr.as_ptr() as *mut u8).add(data_offset::<T>()) as *mut T;
            ptr::write(data.add(self.filled), value);
        }
        self.filled += 1;
    }

    fn finish(self) -> SharedVec<T> {
        let ptr = self.ptr;
        let filled = self.filled;
        unsafe {
            (*ptr.as_ptr()).len = filled;
        }
        // Release the allocation from builder cleanup without deallocating.
        mem::forget(self);
        SharedVec {
            ptr,
            _marker: PhantomData,
        }
    }
}

impl<T> Drop for InlineBuilder<T> {
    fn drop(&mut self) {
        unsafe {
            let data = (self.ptr.as_ptr() as *mut u8).add(data_offset::<T>()) as *mut T;
            for i in 0..self.filled {
                ptr::drop_in_place(data.add(i));
            }
            dealloc(self.ptr.as_ptr() as *mut u8, inline_layout::<T>(self.cap));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Tracked(Rc<RefCell<usize>>);
    impl Drop for Tracked {
        fn drop(&mut self) {
            *self.0.borrow_mut() += 1;
        }
    }

    #[test]
    fn inline_build_clone_and_cow() {
        let live = Rc::new(RefCell::new(0usize));
        let mut a = SharedVec::from_fn(3, |_| Tracked(live.clone()));
        assert_eq!(a.len(), 3);
        assert_eq!(a.capacity(), 3);
        assert_eq!(a.strong_count(), 1);
        let b = a.clone();
        assert_eq!(a.strong_count(), 2);
        {
            let vec = a.make_mut_reserve(1, 1);
            assert_eq!(vec.len(), 3);
            assert_eq!(vec.capacity(), 4);
            vec.push(Tracked(live.clone()));
        }
        assert_eq!(a.len(), 4);
        assert_eq!(b.len(), 3);
        assert_eq!(a.strong_count(), 1);
        assert_eq!(b.strong_count(), 1);
        drop(a);
        drop(b);
        assert_eq!(*live.borrow(), 7);
    }

    #[test]
    fn unique_inline_converts_in_place_to_heap() {
        let mut v = SharedVec::from_iter_with_len((0..4u32).into_iter(), 4);
        let ptr = v.as_ptr();
        {
            let vec = v.make_mut_reserve(2, 0);
            vec.push(4);
            assert_eq!(vec.capacity(), 6);
        }
        assert_ne!(v.as_ptr(), ptr);
        assert_eq!(v.as_slice(), &[0, 1, 2, 3, 4]);
        assert_eq!(v.capacity(), 6);
    }

    #[test]
    fn from_vec_preserves_capacity_and_unique_mutation_is_allocation_free() {
        let mut buf = Vec::with_capacity(8);
        buf.extend([1u8, 2, 3]);
        let mut v = SharedVec::from_vec(buf);
        assert_eq!(v.capacity(), 8);
        assert_eq!(v.len(), 3);
        let ptr = v.as_ptr();
        v.make_mut_reserve(0, 0).push(4);
        assert_eq!(v.as_ptr(), ptr);
        assert_eq!(v.capacity(), 8);
        assert_eq!(v.as_slice(), &[1, 2, 3, 4]);
    }

    #[test]
    fn empty_inline_builder_and_error_cleanup() {
        let e = SharedVec::<u32>::from_fn(0, |_| unreachable!());
        assert_eq!(e.len(), 0);
        assert_eq!(e.capacity(), 0);
        let live = Rc::new(RefCell::new(0usize));
        let attempted = vec![
            Tracked(live.clone()),
            Tracked(live.clone()),
            Tracked(live.clone()),
        ];
        let mut queue = attempted.into_iter();
        let result: Result<SharedVec<Tracked>, &str> = SharedVec::try_from_fn(3, |i| {
            if i == 2 {
                Err("stop")
            } else {
                Ok(queue.next().unwrap())
            }
        });
        assert!(result.is_err());
        // The two consumed items were dropped by the builder; the third was
        // never produced and is dropped when the iterator drops.
        assert_eq!(*live.borrow(), 2);
        drop(queue);
        assert_eq!(*live.borrow(), 3);
    }

    #[test]
    fn oversized_layout_panics_before_allocation() {
        let result = std::panic::catch_unwind(|| {
            let _ = SharedVec::<u8>::from_fn(usize::MAX - 24, |_| 0);
        });
        assert!(result.is_err());
    }
}
