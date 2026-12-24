//! Single-allocation fixed-length refcounted array with metadata and weak handles.

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::cell::Cell;
use std::fmt;
use std::marker::PhantomData;
use std::mem::{self, MaybeUninit, size_of};
use std::ops::Deref;
use std::ptr::{self, NonNull};

#[repr(C)]
struct ArrayHeader<H, T> {
    strong: Cell<usize>,
    weak: Cell<usize>,
    len: usize,
    meta: MaybeUninit<H>,
    _marker: PhantomData<fn() -> T>,
}

fn align_up(value: usize, align: usize) -> usize {
    debug_assert!(align.is_power_of_two());
    value
        .checked_add(align - 1)
        .map(|rounded| rounded & !(align - 1))
        .expect("SharedArray layout overflow")
}

fn data_offset<H, T>() -> usize {
    align_up(size_of::<ArrayHeader<H, T>>(), align_of::<T>())
}

fn array_align<H, T>() -> usize {
    align_of::<ArrayHeader<H, T>>().max(align_of::<T>())
}

fn array_layout<H, T>(len: usize) -> Layout {
    let offset = data_offset::<H, T>();
    let bytes = len
        .checked_mul(size_of::<T>())
        .and_then(|b| offset.checked_add(b))
        .expect("SharedArray length overflow");
    let align = array_align::<H, T>();
    let bytes = align_up(bytes, align);
    Layout::from_size_align(bytes, align).expect("SharedArray layout")
}

/// Single-allocation fixed-length refcounted array with metadata `H`.
///
/// The allocation stores the refcounts, metadata, and all `len` elements
/// inline. Cloning bumps the strong count. [`make_mut`](Self::make_mut)
/// performs copy-on-write by cloning metadata and elements into one fresh
/// allocation when aliases exist.
pub struct SharedArray<H, T> {
    ptr: NonNull<ArrayHeader<H, T>>,
    _marker: PhantomData<(H, T)>,
}

impl<H, T> SharedArray<H, T> {
    fn header(&self) -> &ArrayHeader<H, T> {
        unsafe { self.ptr.as_ref() }
    }

    #[inline]
    fn header_ptr(&self) -> *mut ArrayHeader<H, T> {
        self.ptr.as_ptr()
    }

    unsafe fn data_ptr(&self) -> *mut T {
        unsafe { (self.ptr.as_ptr() as *mut u8).add(data_offset::<H, T>()) as *mut T }
    }

    /// Allocate one header plus `len` inline elements, filling them via
    /// `f(i)`. On error, already-filled elements and `meta` are dropped and
    /// the allocation is freed.
    pub fn try_from_fn<E>(
        meta: H,
        len: usize,
        mut f: impl FnMut(usize) -> Result<T, E>,
    ) -> Result<Self, E> {
        let layout = array_layout::<H, T>(len);
        let ptr = unsafe { alloc(layout) };
        if ptr.is_null() {
            handle_alloc_error(layout);
        }
        let header = ptr as *mut ArrayHeader<H, T>;
        unsafe {
            ptr::write(
                header,
                ArrayHeader {
                    strong: Cell::new(1),
                    weak: Cell::new(0),
                    len,
                    meta: MaybeUninit::uninit(),
                    _marker: PhantomData,
                },
            );
            (*header).meta.write(meta);
        }
        let mut guard = ArrayBuilder {
            header: NonNull::new(header).expect("non-null array"),
            filled: 0,
        };
        let data = unsafe { (header as *mut u8).add(data_offset::<H, T>()) as *mut T };
        for i in 0..len {
            let item = f(i)?;
            unsafe {
                ptr::write(data.add(i), item);
            }
            guard.filled += 1;
        }
        Ok(guard.finish())
    }

    /// Infallible variant of [`try_from_fn`](Self::try_from_fn).
    pub fn from_fn(meta: H, len: usize, mut f: impl FnMut(usize) -> T) -> Self {
        Self::try_from_fn::<std::convert::Infallible>(meta, len, |i| Ok(f(i)))
            .expect("infallible SharedArray construction")
    }

    /// Consume a `Vec`'s elements into a fresh inline allocation (one
    /// additional allocation; the input buffer is dropped/reused by the
    /// caller's Vec ownership).
    pub fn from_vec(meta: H, items: Vec<T>) -> Self {
        let len = items.len();
        let mut iter = items.into_iter();
        Self::from_fn(meta, len, |_| iter.next().expect("vec length"))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.header().len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn meta(&self) -> &H {
        unsafe { self.header().meta.assume_init_ref() }
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        unsafe { std::slice::from_raw_parts(self.data_ptr() as *const T, self.header().len) }
    }

    /// Mutable element slice.
    ///
    /// Panics unless this handle is the only strong handle and no weak
    /// handles exist (the unique-allocation condition). Call
    /// [`make_mut`](Self::make_mut) first when aliases may exist.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [T] {
        let strong = self.header().strong.get();
        let weak = self.header().weak.get();
        assert_eq!(
            (strong, weak),
            (1, 0),
            "SharedArray::as_mut_slice requires a unique allocation"
        );
        let len = self.header().len;
        unsafe { std::slice::from_raw_parts_mut(self.data_ptr(), len) }
    }

    /// Copy-on-write unique access: clones metadata + elements into a fresh
    /// single allocation when the handle is shared (other strong or weak
    /// handles exist), then returns `&mut Self`.
    pub fn make_mut(&mut self) -> &mut Self
    where
        H: Clone,
        T: Clone,
    {
        if self.header().strong.get() != 1 || self.header().weak.get() != 0 {
            let meta = self.meta().clone();
            let len = self.len();
            let slice = self.as_slice();
            let new =
                Self::try_from_fn::<std::convert::Infallible>(meta, len, |i| Ok(slice[i].clone()))
                    .expect("infallible SharedArray clone");
            let old = mem::replace(self, new);
            drop(old);
        }
        self
    }

    #[inline]
    pub fn strong_count(&self) -> usize {
        self.header().strong.get()
    }

    #[inline]
    pub fn weak_count(&self) -> usize {
        self.header().weak.get()
    }

    #[inline]
    pub fn ptr_id(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }

    /// Create a weak handle to this allocation (does not keep elements or
    /// metadata alive once all strong handles are dropped).
    pub fn downgrade(&self) -> WeakSharedArray<H, T> {
        unsafe {
            let header = self.header_ptr();
            let weak = (*header).weak.get();
            debug_assert!(weak < usize::MAX);
            (*header).weak.set(weak + 1);
        }
        WeakSharedArray {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<H: Clone, T: Clone> Clone for SharedArray<H, T> {
    fn clone(&self) -> Self {
        unsafe {
            let header = self.header_ptr();
            let strong = (*header).strong.get();
            debug_assert!(strong > 0, "clone of dropped SharedArray");
            (*header).strong.set(strong + 1);
        }
        Self {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<H, T> Drop for SharedArray<H, T> {
    fn drop(&mut self) {
        unsafe {
            let header = self.header_ptr();
            let strong = (*header).strong.get();
            debug_assert!(strong > 0);
            if strong > 1 {
                (*header).strong.set(strong - 1);
                return;
            }
            (*header).strong.set(0);
            // Hold one extra weak count across content/metadata drops: a
            // weak handle dropped reentrantly (for example an EnumTypeVal
            // reachable from this allocation's metadata dropping its
            // nullary weak-cache slot) must not observe strong == 0 with
            // weak == 0 and free the header while we are still reading it.
            (*header).weak.set((*header).weak.get() + 1);
            let len = (*header).len;
            let data = (header as *mut u8).add(data_offset::<H, T>()) as *mut T;
            for i in 0..len {
                ptr::drop_in_place(data.add(i));
            }
            ptr::drop_in_place((*header).meta.as_mut_ptr());
            let remaining = (*header).weak.get() - 1;
            (*header).weak.set(remaining);
            if remaining == 0 {
                dealloc(header as *mut u8, array_layout::<H, T>(len));
            }
        }
    }
}

impl<H, T> Deref for SharedArray<H, T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<H: fmt::Debug, T: fmt::Debug> fmt::Debug for SharedArray<H, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedArray")
            .field("meta", self.meta())
            .field("items", &self.as_slice())
            .finish()
    }
}

/// Weak handle to a [`SharedArray`].
pub struct WeakSharedArray<H, T> {
    ptr: NonNull<ArrayHeader<H, T>>,
    _marker: PhantomData<fn() -> (H, T)>,
}

impl<H, T> WeakSharedArray<H, T> {
    /// Upgrade to a strong handle if at least one strong handle is alive.
    pub fn upgrade(&self) -> Option<SharedArray<H, T>> {
        unsafe {
            let header = self.ptr.as_ptr();
            let strong = (*header).strong.get();
            if strong == 0 {
                return None;
            }
            (*header).strong.set(strong + 1);
        }
        Some(SharedArray {
            ptr: self.ptr,
            _marker: PhantomData,
        })
    }

    pub fn strong_count(&self) -> usize {
        unsafe { (*self.ptr.as_ptr()).strong.get() }
    }

    pub fn ptr_id(&self) -> usize {
        self.ptr.as_ptr() as usize
    }
}

impl<H, T> Clone for WeakSharedArray<H, T> {
    fn clone(&self) -> Self {
        unsafe {
            let header = self.ptr.as_ptr();
            let weak = (*header).weak.get();
            debug_assert!(weak > 0);
            (*header).weak.set(weak + 1);
        }
        Self {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<H, T> Drop for WeakSharedArray<H, T> {
    fn drop(&mut self) {
        unsafe {
            let header = self.ptr.as_ptr();
            let weak = (*header).weak.get();
            debug_assert!(weak > 0);
            let remaining = weak - 1;
            (*header).weak.set(remaining);
            if remaining == 0 && (*header).strong.get() == 0 {
                dealloc(header as *mut u8, array_layout::<H, T>((*header).len));
            }
        }
    }
}

/// Cleanup guard for partially built arrays: drops filled elements and
/// metadata and frees the allocation unless [`finish`](Self::finish) is
/// called.
struct ArrayBuilder<H, T> {
    header: NonNull<ArrayHeader<H, T>>,
    filled: usize,
}

impl<H, T> ArrayBuilder<H, T> {
    fn finish(mut self) -> SharedArray<H, T> {
        let ptr = self.header;
        self.filled = 0;
        mem::forget(self);
        SharedArray {
            ptr,
            _marker: PhantomData,
        }
    }
}

impl<H, T> Drop for ArrayBuilder<H, T> {
    fn drop(&mut self) {
        unsafe {
            let header = self.header.as_ptr();
            let data = (header as *mut u8).add(data_offset::<H, T>()) as *mut T;
            for i in 0..self.filled {
                ptr::drop_in_place(data.add(i));
            }
            ptr::drop_in_place((*header).meta.as_mut_ptr());
            dealloc(header as *mut u8, array_layout::<H, T>((*header).len));
        }
    }
}

impl<H, T> fmt::Debug for WeakSharedArray<H, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakSharedArray")
            .field("ptr", &self.ptr.as_ptr())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone)]
    struct Meta(Rc<RefCell<usize>>);
    impl Drop for Meta {
        fn drop(&mut self) {
            *self.0.borrow_mut() += 1;
        }
    }
    #[derive(Clone)]
    struct Item(Rc<RefCell<usize>>);
    impl Drop for Item {
        fn drop(&mut self) {
            *self.0.borrow_mut() += 1;
        }
    }

    #[test]
    fn array_clone_cow_weak_and_drop_order() {
        let drops = Rc::new(RefCell::new(0usize));
        let mut a =
            SharedArray::from_fn(Meta(drops.clone()), 2, |i| Item(Rc::new(RefCell::new(i))));
        let weak = a.downgrade();
        assert_eq!(a.strong_count(), 1);
        assert_eq!(a.weak_count(), 1);
        let b = a.clone();
        assert_eq!(a.strong_count(), 2);
        // COW clone replaces a with a fresh allocation; the old allocation
        // remains alive through b and the weak handle.
        let old_meta = a.meta() as *const Meta;
        a.make_mut();
        assert_ne!(a.meta() as *const Meta, old_meta);
        assert_eq!(a.strong_count(), 1);
        assert!(weak.upgrade().is_some());
        drop(b);
        assert!(weak.upgrade().is_none());
        // Old Meta dropped with b, while drops itself stays alive via the
        // new allocation's cloned Meta.
        assert_eq!(*drops.borrow(), 1);
        drop(a);
        assert_eq!(*drops.borrow(), 2);
        drop(weak);
    }

    #[test]
    fn try_from_fn_error_drops_filled_items_and_meta() {
        let meta_drops = Rc::new(RefCell::new(0usize));
        let item_drops = Rc::new(RefCell::new(0usize));
        let result: Result<SharedArray<Meta, Item>, &str> =
            SharedArray::try_from_fn(Meta(meta_drops.clone()), 3, |i| {
                if i == 2 {
                    Err("boom")
                } else {
                    Ok(Item(item_drops.clone()))
                }
            });
        assert!(result.is_err());
        assert_eq!(*meta_drops.borrow(), 1);
        assert_eq!(*item_drops.borrow(), 2);
    }

    #[test]
    fn make_mut_clones_when_only_weak_handle_exists() {
        let mut a = SharedArray::from_fn(
            Meta(Rc::new(RefCell::new(0))),
            2,
            |_| Item(Rc::new(RefCell::new(0))),
        );
        let weak = a.downgrade();
        assert_eq!(a.strong_count(), 1);
        assert_eq!(a.weak_count(), 1);
        let old = a.ptr_id();
        a.make_mut();
        assert_ne!(a.ptr_id(), old);
        assert_eq!(a.strong_count(), 1);
        assert_eq!(a.weak_count(), 0);
        assert!(weak.upgrade().is_none());
        drop(weak);
    }

    #[test]
    fn as_mut_slice_requires_unique_allocation() {
        let mut a = SharedArray::from_fn(
            Meta(Rc::new(RefCell::new(0))),
            1,
            |_| Item(Rc::new(RefCell::new(0))),
        );
        let b = a.clone();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = a.as_mut_slice();
        }));
        assert!(result.is_err());
        drop(b);
        assert_eq!(a.as_mut_slice().len(), 1);
    }

    #[test]
    fn oversized_layout_panics_before_allocation() {
        let result = std::panic::catch_unwind(|| {
            let _ = SharedArray::<(), u8>::from_fn((), usize::MAX - 24, |_| 0);
        });
        assert!(result.is_err());
    }
}
