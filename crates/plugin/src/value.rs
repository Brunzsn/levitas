use crate::*;
use crate::host_api::{HOST_API, host_api, host_api_raw};
use levitas_abi::*;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

/// Owned, reference-counted Levitas value handle.
#[repr(transparent)]
pub struct Value {
    pub(crate) ptr: LvHandle,
}

impl Value {
    pub(crate) fn own(ptr: LvHandle) -> Self {
        assert!(!ptr.is_null(), "host returned a null value handle");
        Value { ptr }
    }

    pub(crate) fn into_raw(self) -> LvHandle {
        let ptr = self.ptr;
        std::mem::forget(self);
        ptr
    }

    pub fn none() -> Self {
        Self::own((host_api().value_new_none)())
    }
    pub fn bool(value: bool) -> Self {
        Self::own((host_api().value_new_bool)(u8::from(value)))
    }
    pub fn int(value: i64) -> Self {
        Self::own((host_api().value_new_int)(value))
    }
    pub fn float(value: f64) -> Self {
        Self::own((host_api().value_new_float)(value))
    }
    pub fn str(value: &str) -> Self {
        Self::own((host_api().value_new_str)(value.as_ptr(), value.len()))
    }
    pub fn bytes(data: &[u8]) -> Self {
        Self::own((host_api().value_new_bytes)(data.as_ptr(), data.len()))
    }
    pub fn error(kind: &str, message: &str) -> Self {
        Self::own((host_api().value_new_error)(
            kind.as_ptr(),
            kind.len(),
            message.as_ptr(),
            message.len(),
        ))
    }
    pub fn list(items: Vec<Value>) -> Self {
        let handles: Vec<LvHandle> = items.iter().map(|item| item.ptr).collect();
        Self::own((host_api().value_new_list)(handles.as_ptr(), handles.len()))
    }

    pub fn tag(&self) -> u32 {
        (host_api().value_tag)(self.ptr)
    }
    pub fn is_none(&self) -> bool {
        self.tag() == LV_TAG_NONE
    }
    pub fn type_name(&self) -> &str {
        let api = host_api();
        let mut ptr: *const u8 = std::ptr::null();
        let mut len: usize = 0;
        let status = (api.value_type_name)(self.ptr, &mut ptr, &mut len);
        if status != LV_OK || (len > 0 && ptr.is_null()) {
            return "value";
        }
        let bytes = unsafe {
            std::slice::from_raw_parts(
                if len == 0 { std::ptr::NonNull::dangling().as_ptr() } else { ptr },
                len,
            )
        };
        std::str::from_utf8(bytes).unwrap_or("value")
    }

    pub fn as_bool(&self) -> Result<bool> {
        let mut out: u8 = 0;
        if (host_api().value_as_bool)(self.ptr, &mut out) == LV_OK {
            Ok(out != 0)
        } else {
            Err(type_error("bool", self.type_name()))
        }
    }
    pub fn as_int(&self) -> Result<i64> {
        let mut out: i64 = 0;
        if (host_api().value_as_int)(self.ptr, &mut out) == LV_OK {
            Ok(out)
        } else {
            Err(type_error("integer", self.type_name()))
        }
    }
    pub fn as_float(&self) -> Result<f64> {
        let mut out: f64 = 0.0;
        if (host_api().value_as_float)(self.ptr, &mut out) == LV_OK {
            Ok(out)
        } else {
            Err(type_error("number", self.type_name()))
        }
    }
    pub fn as_str(&self) -> Result<&str> {
        let mut ptr: *const u8 = std::ptr::null();
        let mut len: usize = 0;
        if (host_api().value_as_str)(self.ptr, &mut ptr, &mut len) == LV_OK {
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    if len == 0 { std::ptr::NonNull::dangling().as_ptr() } else { ptr },
                    len,
                )
            };
            std::str::from_utf8(bytes).map_err(|_| Error::host("host returned non-UTF-8 string value"))
        } else {
            Err(type_error("string", self.type_name()))
        }
    }
    pub fn as_bytes(&self) -> Result<&[u8]> {
        let mut ptr: *const u8 = std::ptr::null();
        let mut len: usize = 0;
        if (host_api().value_as_bytes)(self.ptr, &mut ptr, &mut len) == LV_OK {
            Ok(unsafe {
                std::slice::from_raw_parts(
                    if len == 0 { std::ptr::NonNull::dangling().as_ptr() } else { ptr },
                    len,
                )
            })
        } else {
            Err(type_error("bytes", self.type_name()))
        }
    }
    pub fn as_list(&self) -> Result<Vec<Value>> {
        let mut len: usize = 0;
        if (host_api().value_list_len)(self.ptr, &mut len) != LV_OK {
            return Err(type_error("list", self.type_name()));
        }
        let mut items = Vec::with_capacity(len);
        for index in 0..len {
            let mut out: LvHandle = null_mut();
            if (host_api().value_list_get)(self.ptr, index, &mut out) != LV_OK || out.is_null() {
                return Err(Error::host("failed to read list element"));
            }
            items.push(Self::own(out));
        }
        Ok(items)
    }
    pub fn as_map(&self) -> Result<Vec<(Value, Value)>> {
        let mut len: usize = 0;
        if (host_api().value_map_len)(self.ptr, &mut len) != LV_OK {
            return Err(type_error("map", self.type_name()));
        }
        let mut pairs = Vec::with_capacity(len);
        for index in 0..len {
            let mut key: LvHandle = null_mut();
            let mut value: LvHandle = null_mut();
            if (host_api().value_map_get)(self.ptr, index, &mut key, &mut value) != LV_OK
                || key.is_null()
                || value.is_null()
            {
                return Err(Error::host("failed to read map entry"));
            }
            pairs.push((Self::own(key), Self::own(value)));
        }
        Ok(pairs)
    }
    pub fn map(ctx: &mut Context, pairs: Vec<(Value, Value)>) -> Result<Value> {
        ctx.map(pairs)
    }
    /// Borrow the plugin state of a host value of type T. The value handle
    /// keeps the state alive for the returned borrow.
    pub fn host_ref<T: 'static>(&self, ctx: &Context) -> Result<&T> {
        ctx.host_ref(self)
    }
}

impl Clone for Value {
    fn clone(&self) -> Self {
        let ptr = (host_api().value_retain)(self.ptr);
        Value { ptr }
    }
}

impl Drop for Value {
    fn drop(&mut self) {
        let api = host_api_raw();
        if !api.is_null() {
            unsafe { ((*(api as *const LvHostApi)).value_release)(self.ptr) };
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if host_api_raw().is_null() {
            f.write_str("Value(?)")
        } else {
            write!(f, "Value({})", self.type_name())
        }
    }
}

// ---------------------------------------------------------------------------
// Callbacks, wakers, async operations
// ---------------------------------------------------------------------------
