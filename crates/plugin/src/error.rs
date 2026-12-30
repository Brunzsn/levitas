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

/// Error returned from a plugin operation: stable Levitas error kind plus
/// human-readable message. Returning it raises a catchable script error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub(crate) kind: String,
    pub(crate) message: String,
}

impl Error {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Error { kind: kind.into(), message: message.into() }
    }
    pub fn host(message: impl Into<String>) -> Self {
        Self::new("host", message)
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::new("io", message)
    }
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::new("type", message)
    }
    pub fn value(message: impl Into<String>) -> Self {
        Self::new("value", message)
    }
    pub fn arity(message: impl Into<String>) -> Self {
        Self::new("arity", message)
    }
    pub fn parse(message: impl Into<String>) -> Self {
        Self::new("parse", message)
    }
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::new("cancelled", message)
    }
    pub fn kind(&self) -> &str {
        &self.kind
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}
impl std::error::Error for Error {}

/// Result alias used across the SDK; defaults success type to Value.
pub type Result<T = Value> = std::result::Result<T, Error>;

/// Return type of a synchronous plugin export function or host method.
pub type NativeResult = Result<Value>;

/// Result type of an async plugin export producer or async host method.
pub type AsyncNativeResult = std::result::Result<AsyncNativeStart, Error>;

pub(crate) fn type_error(expected: &str, got: &str) -> Error {
    Error::type_error(format!("expected {}, got {}", expected, got))
}

pub(crate) fn bytes_to_string(ptr: *const u8, len: usize) -> String {
    if len == 0 || ptr.is_null() {
        return String::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Hidden helper used by generated shims and host dispatchers to copy an
/// error into the call context.
#[doc(hidden)]
pub fn report_error(ctx: *mut LvContext, error: &Error) {
    let api_ptr = host_api_raw();
    if api_ptr.is_null() || ctx.is_null() {
        return;
    }
    let api = unsafe { &*api_ptr };
    (api.error_set)(
        ctx,
        error.kind.as_ptr(),
        error.kind.len(),
        error.message.as_ptr(),
        error.message.len(),
    );
}

#[doc(hidden)]
pub fn report_panic(ctx: *mut LvContext) {
    let api_ptr = host_api_raw();
    if api_ptr.is_null() || ctx.is_null() {
        return;
    }
    let kind = "host";
    let message = "native plugin panicked";
    let api = unsafe { &*api_ptr };
    (api.error_set)(
        ctx,
        kind.as_ptr(),
        kind.len(),
        message.as_ptr(),
        message.len(),
    );
}

pub(crate) fn error_from_ctx(ctx: *mut LvContext, status: LvStatus, fallback: &str) -> Error {
    if status != LV_ERR_PLUGIN {
        return Error::host(format!("{} (status {})", fallback, status));
    }
    let api_ptr = host_api_raw();
    if api_ptr.is_null() || ctx.is_null() {
        return Error::host(fallback);
    }
    let api = unsafe { &*api_ptr };
    let mut kind_ptr: *const u8 = std::ptr::null();
    let mut kind_len: usize = 0;
    let mut message_ptr: *const u8 = std::ptr::null();
    let mut message_len: usize = 0;
    let got = (api.error_get)(
        ctx,
        &mut kind_ptr,
        &mut kind_len,
        &mut message_ptr,
        &mut message_len,
    );
    if got == LV_OK {
        Error::new(
            bytes_to_string(kind_ptr, kind_len),
            bytes_to_string(message_ptr, message_len),
        )
    } else {
        Error::host(fallback)
    }
}
