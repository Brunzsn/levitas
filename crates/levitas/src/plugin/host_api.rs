//! Host-provided plugin API table access.

use levitas_abi::*;
use std::sync::atomic::{AtomicPtr, Ordering};

pub(crate) static HOST_API: AtomicPtr<LvHostApi> = AtomicPtr::new(std::ptr::null_mut());

#[inline]
pub(crate) fn host_api_raw() -> *const LvHostApi {
    HOST_API.load(Ordering::Acquire)
}

#[inline]
pub(crate) fn host_api() -> &'static LvHostApi {
    let ptr = host_api_raw();
    assert!(!ptr.is_null(), "Levitas plugin host API used before entry point");
    // SAFETY: host provides a static process-lifetime API table at entry.
    unsafe { &*ptr }
}
