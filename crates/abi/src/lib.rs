#![forbid(unsafe_code)]
//! Versioned C ABI contract for dynamically loaded Levitas native plugins
//! (SPEC 10.8).
//!
//! This crate is intentionally dependency-free and contains only
//! `#[repr(C)]` data layouts, constants, and function-pointer signatures.
//! The host-side loader/marshalling implementation lives in
//! `levitas-plugin-loader`; plugin authors normally use the safe SDK in
//! `levitas::plugin` (the `plugin` feature of the `levitas` facade). The
//! matching C header is `include/levitas_plugin.h`
//! in this crate.
//!
//! Layout rules:
//! - A plugin exports one symbol: [`LV_PLUGIN_ENTRY_SYMBOL`], with shape
//!   [`LvEntryFn`].
//! - The host passes a pointer to a static [`LvHostApi`] table and an
//!   out-pointer to [`LvModuleDesc`]. The plugin checks the host table's
//!   `abi_version` and `size`, stores the table pointer for later calls,
//!   and fills the descriptor. All strings are UTF-8 byte slices with
//!   explicit length (not NUL-terminated) and point to plugin-static or
//!   host-owned memory that outlives the object being described.
//! - A [`LvModuleDesc`] lists a static array of [`LvExportDesc`] entries
//!   (synchronous functions, async producers, constants), including
//!   optional [`LvParamDesc`] parameter-name arrays for keyword argument
//!   binding, plus optional
//!   [`LvHostTypeDesc`] plugin-defined host types with method/property/
//!   iterator/close/display/equality/transfer metadata and one generic
//!   [`LvHostTypeDispatchFn`] dispatcher. Constant factories run once per
//!   interpreter (or isolate) through host API constructors.
//! - Values cross the boundary as owned reference-counted opaque handles
//!   ([`LvHandle`]) allocated by the host. Every handle returned by a host
//!   constructor or getter carries one reference; [`LvHostApi::value_retain`]
//!   adds one and [`LvHostApi::value_release`] drops one. Argument handles
//!   passed to an export are transferred to the callee (the callee releases
//!   them, usually through the SDK's RAII `Value`). The out handle set by a
//!   successful export is transferred back to the host.
//! - Panics must never unwind across an `extern "C"` export; the Rust SDK
//!   catches unwinds and reports a `"host"` error. Errors carry a kind and
//!   message: the SDK sets them through [`LvHostApi::error_set`] before
//!   returning [`LV_ERR_PLUGIN`]; host-returned errors (for example from
//!   `ctx_call`) are stored in the call context and copied with
//!   [`LvHostApi::error_get`].
//! - Pending async host operations are polled on the owning isolate thread
//!   with a live call context just like synchronous exports, so `poll` may
//!   call back into the engine (`ctx_call`, `ctx_invoke`, task/channel/stdio
//!   helpers) and keep owned `LvHandle` values in its isolate-thread state
//!   across polls. Only `Send + Sync` wakers and converted external data may
//!   cross threads; `cancel`/`drop` have no host context.
//! - Optional checked type metadata (LvTypeDesc) may be attached to
//!   exports, host methods/properties, and host-type iterators. A null
//!   pointer means the declaration is untyped and surfaces as any.
//! - The ABI version is LV_ABI_VERSION. Host and plugin must agree on
//!   the exact version; incompatible layouts/sizes are rejected at load time
//!   before any script code runs.

/// ABI layout/version number. Bumped on incompatible changes.
pub const LV_ABI_VERSION: u32 = 3;

/// NUL-terminated symbol name a dynamic plugin library exports.
pub const LV_PLUGIN_ENTRY_SYMBOL: &[u8] = b"lv_plugin_entry_v3\0";

/// Status code returned by ABI entry points and host API helpers.
pub type LvStatus = u32;

pub const LV_OK: LvStatus = 0;
/// The plugin reported an error; the call context holds the error.
pub const LV_ERR_PLUGIN: LvStatus = 1;
/// A checked value conversion/type test failed.
pub const LV_ERR_TYPE: LvStatus = 2;
/// A list/map index was out of range.
pub const LV_ERR_RANGE: LvStatus = 3;
/// A null or otherwise invalid argument was supplied.
pub const LV_ERR_INVALID: LvStatus = 4;
/// Host/plugin ABI versions or table sizes are incompatible.
pub const LV_ERR_ABI: LvStatus = 5;
/// No error has been recorded in the call context.
pub const LV_ERR_NOT_FOUND: LvStatus = 6;

/// Opaque, host-owned, reference-counted value handle.
pub type LvHandle = *mut core::ffi::c_void;

/// Opaque call context created by the host for one invocation. Plugins only
/// pass it back to host API functions; its layout is private to the host.
#[repr(C)]
pub struct LvContext {
    _private: [u8; 0],
}

/// Stable value type tags returned by [`LvHostApi::value_tag`].
pub const LV_TAG_NONE: u32 = 0;
pub const LV_TAG_BOOL: u32 = 1;
pub const LV_TAG_INT: u32 = 2;
pub const LV_TAG_FLOAT: u32 = 3;
pub const LV_TAG_STRING: u32 = 4;
pub const LV_TAG_BYTES: u32 = 5;
pub const LV_TAG_LIST: u32 = 6;
pub const LV_TAG_MAP: u32 = 7;
pub const LV_TAG_HOST: u32 = 8;
pub const LV_TAG_FUNCTION: u32 = 9;
pub const LV_TAG_MODULE: u32 = 10;
pub const LV_TAG_ERROR: u32 = 11;
/// Any other value category (records, enums, cells, tasks, channels, ...).
pub const LV_TAG_OTHER: u32 = 255;

/// Type descriptor kinds for LvTypeDesc::kind.
pub const LV_TYPE_NONE: u32 = 0;
pub const LV_TYPE_BOOL: u32 = 1;
pub const LV_TYPE_INT: u32 = 2;
pub const LV_TYPE_FLOAT: u32 = 3;
pub const LV_TYPE_STRING: u32 = 4;
pub const LV_TYPE_BYTES: u32 = 5;
pub const LV_TYPE_ERROR: u32 = 6;
pub const LV_TYPE_NEVER: u32 = 7;
pub const LV_TYPE_ANY: u32 = 8;
pub const LV_TYPE_LIST: u32 = 9;
pub const LV_TYPE_MAP: u32 = 10;
pub const LV_TYPE_TASK: u32 = 11;
pub const LV_TYPE_CHANNEL: u32 = 12;
pub const LV_TYPE_CELL: u32 = 13;
pub const LV_TYPE_ITERATOR: u32 = 14;
pub const LV_TYPE_OPTIONAL: u32 = 15;
pub const LV_TYPE_HOST: u32 = 16;
pub const LV_TYPE_FUNCTION: u32 = 17;

/// Function type flag: async callable (returns a lazy task).
pub const LV_TYPE_FLAG_ASYNC: u32 = 1;
/// Function type flag: accepts keyword arguments.
pub const LV_TYPE_FLAG_ALLOW_KEYWORDS: u32 = 2;

/// Optional static type descriptor (SPEC 10.3, 10.6, 10.8). Layout is shared
/// by plugin descriptors passed into the host; nested types are referenced by
/// pointer and must point to plugin-static/leaked descriptor memory that
/// outlives the module descriptor.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LvTypeDesc {
    /// One of LV_TYPE_*.
    pub kind: u32,
    /// LV_TYPE_FLAG_* bits (function types).
    pub flags: u32,
    /// Host type name for LV_TYPE_HOST (local to the declaring module).
    pub name_ptr: *const u8,
    pub name_len: usize,
    /// Element type for list/task/channel/cell/iterator/optional.
    pub elem: *const LvTypeDesc,
    /// Key/value types for map.
    pub key: *const LvTypeDesc,
    pub value: *const LvTypeDesc,
    /// Fixed parameter types for function types.
    pub params: *const LvTypeDesc,
    pub params_len: usize,
    /// Number of leading required fixed parameters for function types.
    pub required: usize,
    /// Variadic element type for function types (may be null).
    pub variadic: *const LvTypeDesc,
    /// Variadic minimum count for function types.
    pub variadic_min: usize,
    /// Return type for function types.
    pub ret: *const LvTypeDesc,
}

impl LvTypeDesc {
    /// A primitive/leaf type descriptor with all pointer fields null.
    pub const fn leaf(kind: u32) -> Self {
        LvTypeDesc {
            kind,
            flags: 0,
            name_ptr: core::ptr::null(),
            name_len: 0,
            elem: core::ptr::null(),
            key: core::ptr::null(),
            value: core::ptr::null(),
            params: core::ptr::null(),
            params_len: 0,
            required: 0,
            variadic: core::ptr::null(),
            variadic_min: 0,
            ret: core::ptr::null(),
        }
    }
}

/// Arity metadata for a plugin export. `kind` is one of the
/// `LV_ARITY_*` constants; the host loader validates the metadata before use,
/// including rejecting malformed or unreasonably large ranges.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LvArity {
    pub kind: u32,
    /// Non-zero for an unbounded range (`range(min, None)`).
    pub unbounded: u32,
    pub min: usize,
    pub max: usize,
}

pub const LV_ARITY_EXACT: u32 = 0;
pub const LV_ARITY_RANGE: u32 = 1;
pub const LV_ARITY_ANY: u32 = 2;

impl LvArity {
    pub const fn exact(n: usize) -> Self {
        LvArity { kind: LV_ARITY_EXACT, unbounded: 0, min: n, max: n }
    }
    pub const fn range(min: usize, max: Option<usize>) -> Self {
        match max {
            Some(max) => LvArity { kind: LV_ARITY_RANGE, unbounded: 0, min, max },
            None => LvArity { kind: LV_ARITY_RANGE, unbounded: 1, min, max: 0 },
        }
    }
    pub const fn any() -> Self {
        LvArity { kind: LV_ARITY_ANY, unbounded: 1, min: 0, max: 0 }
    }
    pub const fn is_valid(&self) -> bool {
        match self.kind {
            LV_ARITY_EXACT => self.unbounded == 0 && self.min == self.max,
            LV_ARITY_RANGE => self.unbounded != 0 || self.max >= self.min,
            LV_ARITY_ANY => true,
            _ => false,
        }
    }
}

/// Export kind: synchronous native function.
pub const LV_EXPORT_FUNCTION: u32 = 0;
/// Export kind: per-interpreter constant factory.
pub const LV_EXPORT_CONSTANT: u32 = 1;

/// One key/value pair passed to [`LvHostApi::value_new_map`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LvPair {
    pub key: LvHandle,
    pub value: LvHandle,
}

/// Synchronous plugin export entry point.
pub type LvNativeFn = extern "C" fn(
    ctx: *mut LvContext,
    args: *const LvHandle,
    argc: usize,
    out: *mut LvHandle,
) -> LvStatus;

/// Per-interpreter constant factory. Called with the host context active;
/// writes one owned [`LvHandle`] to `out`.
pub type LvConstFn = extern "C" fn(
    ctx: *mut LvContext,
    out: *mut LvHandle,
) -> LvStatus;

/// One declared parameter name of an export (SPEC §6.3, §10.8): the host
/// matches keyword arguments against these names in positional order.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LvParamDesc {
    pub name_ptr: *const u8,
    pub name_len: usize,
}

/// Static descriptor for one module export.
#[repr(C)]
pub struct LvExportDesc {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub kind: u32,
    pub arity: LvArity,
    /// Present when `kind == LV_EXPORT_FUNCTION`.
    pub func: Option<LvNativeFn>,
    /// Present when `kind == LV_EXPORT_ASYNC_FUNCTION`.
    pub async_func: Option<LvAsyncNativeFn>,
    /// Present when `kind == LV_EXPORT_CONSTANT`.
    pub make_constant: Option<LvConstFn>,
    /// Declared parameter names in positional order for function exports.
    /// `params_len == 0` means positional-only. When non-empty, the export's
    /// arity must be bounded with its maximum equal to `params_len`; the
    /// first required count (from the arity minimum) parameters are required.
    pub params_ptr: *const LvParamDesc,
    pub params_len: usize,
    /// Optional static type: a function type (LV_TYPE_FUNCTION) for
    /// function/async exports, or the constant's value type for constants.
    /// Null means untyped (any).
    pub ty: *const LvTypeDesc,
}

/// Static description of a plugin module returned by the entry symbol.
#[repr(C)]
pub struct LvModuleDesc {
    pub struct_size: usize,
    pub abi_version: u32,
    pub _reserved: u32,
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub exports_ptr: *const LvExportDesc,
    pub exports_len: usize,
    pub host_types_ptr: *const LvHostTypeDesc,
    pub host_types_len: usize,
}

/// Plugin entry point type. The host calls this once when loading the
/// library; `out` points to zeroed host-owned memory that the entry fills.
pub type LvEntryFn = extern "C" fn(
    host: *const LvHostApi,
    out: *mut LvModuleDesc,
) -> LvStatus;

/// Dynamic plugin export kind: async native callable. Calling the value
/// returns a lazy task; the producer runs at task start.
pub const LV_EXPORT_ASYNC_FUNCTION: u32 = 2;

/// Result of polling a plugin host operation.
pub const LV_POLL_PENDING: u32 = 0;
pub const LV_POLL_READY: u32 = 1;

/// Async start kinds.
pub const LV_ASYNC_READY: u32 = 0;
pub const LV_ASYNC_PENDING: u32 = 1;

/// Host type transfer policies.
pub const LV_HOST_POLICY_LOCAL: u32 = 0;
pub const LV_HOST_POLICY_TRANSFER: u32 = 1;
pub const LV_HOST_POLICY_SHARED: u32 = 2;

/// Host method classifications.
pub const LV_HOST_METHOD_READ_ONLY: u32 = 0;
pub const LV_HOST_METHOD_MUTATING: u32 = 1;
pub const LV_HOST_METHOD_ASYNC: u32 = 2;

/// Host type dispatch operation kinds.
pub const LV_HOST_OP_METHOD: u32 = 0;
pub const LV_HOST_OP_ASYNC_METHOD: u32 = 1;
pub const LV_HOST_OP_PROPERTY: u32 = 2;
pub const LV_HOST_OP_DISPLAY: u32 = 3;
pub const LV_HOST_OP_EQ: u32 = 4;
pub const LV_HOST_OP_HASH: u32 = 5;
pub const LV_HOST_OP_STEP: u32 = 6;
pub const LV_HOST_OP_CLOSE: u32 = 7;
pub const LV_HOST_OP_TRANSFER: u32 = 8;
pub const LV_HOST_OP_RESTORE: u32 = 9;

/// Sentinel op id meaning "this capability is not declared".
pub const LV_OP_NONE: u64 = u64::MAX;

/// Owned byte buffer returned by the plugin or host. When `free` is
/// non-null the receiver copies the bytes and then calls `free(ptr, len)`.
#[repr(C)]
pub struct LvBuffer {
    pub ptr: *mut u8,
    pub len: usize,
    pub free: Option<extern "C" fn(*mut u8, usize)>,
}

/// Opaque pointer plus its owner-side drop callback (transfer payload or
/// plugin type state).
#[repr(C)]
pub struct LvOpaqueOut {
    pub ptr: *mut core::ffi::c_void,
    pub drop: Option<extern "C" fn(*mut core::ffi::c_void)>,
}

/// Newly created opaque plugin state pointer.
#[repr(C)]
pub struct LvStateOut {
    pub ptr: *mut core::ffi::c_void,
}

#[repr(C)]
pub struct LvBoolOut {
    pub value: u8,
}

#[repr(C)]
pub struct LvU64Out {
    pub value: u64,
}

/// Optional value output (iterator step result).
#[repr(C)]
pub struct LvOptValueOut {
    pub kind: u32,
    pub _reserved: u32,
    pub value: LvHandle,
}

pub const LV_OPT_NONE: u32 = 0;
pub const LV_OPT_VALUE: u32 = 1;

/// Output of an async producer (export or host method).
#[repr(C)]
pub struct LvAsyncStartOut {
    pub kind: u32,
    pub _reserved: u32,
    /// Ready value handle when `kind == LV_ASYNC_READY`.
    pub value: LvHandle,
    /// Pending host operation when `kind == LV_ASYNC_PENDING`.
    pub op: *mut LvHostOp,
}

/// Output of one host-operation poll.
#[repr(C)]
pub struct LvHostOpPollOut {
    pub kind: u32,
    pub _reserved: u32,
    /// Ready value handle when `kind == LV_POLL_READY`.
    pub value: LvHandle,
}

/// Opaque plugin-owned host operation. The host calls vtable methods on the
/// isolate thread and takes ownership of the pointer until `drop` is called.
///
/// A `poll` call receives an `LvContext` with the same live host bridge as
/// a synchronous export: the plugin may call `ctx_call`, `ctx_callback`,
/// `ctx_invoke`, task/channel/stdio helpers, and retain strong `LvHandle`
/// values in its isolate-thread-owned operation state across polls. The
/// context is valid only for the duration of the `poll` call. `cancel`
/// and `drop` have no host context and must not call back into the engine.
#[repr(C)]
pub struct LvHostOp {
    pub state: *mut core::ffi::c_void,
    pub vtable: *const LvHostOpVtable,
}

#[repr(C)]
pub struct LvHostOpVtable {
    /// Poll once on the owning isolate thread. `ctx` is a live call context
    /// (with host reentry and host-operation waker/driver helpers).
    pub poll: extern "C" fn(
        op: *mut LvHostOp,
        ctx: *mut LvContext,
        out: *mut LvHostOpPollOut,
    ) -> LvStatus,
    pub cancel: extern "C" fn(op: *mut LvHostOp),
    pub drop: extern "C" fn(op: *mut LvHostOp),
}

/// Async plugin export producer.
pub type LvAsyncNativeFn = extern "C" fn(
    ctx: *mut LvContext,
    args: *const LvHandle,
    argc: usize,
    out: *mut LvAsyncStartOut,
) -> LvStatus;

/// Drop callback for plugin-owned host-type state or transfer payload.
pub type LvStateDropFn = extern "C" fn(*mut core::ffi::c_void);

/// Single per-plugin-module dispatcher for all host-type operations. The
/// plugin SDK registry maps `(type_id, op_id)` to the Rust operation; the
/// loader passes `out` pointing to the operation-specific output struct
/// (handle, LvBoolOut, LvU64Out, LvBuffer, LvOpaqueOut, LvStateOut,
/// LvOptValueOut, or LvAsyncStartOut).
pub type LvHostTypeDispatchFn = extern "C" fn(
    ctx: *mut LvContext,
    kind: u32,
    type_id: u64,
    op_id: u64,
    state: *mut core::ffi::c_void,
    state2: *mut core::ffi::c_void,
    args: *const LvHandle,
    argc: usize,
    out: *mut core::ffi::c_void,
) -> LvStatus;

#[repr(C)]
pub struct LvHostMethodDesc {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub kind: u32,
    pub _reserved: u32,
    pub arity: LvArity,
    pub op_id: u64,
    /// Optional function type descriptor; null means untyped (any).
    pub signature: *const LvTypeDesc,
}

#[repr(C)]
pub struct LvHostPropertyDesc {
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub op_id: u64,
    /// Optional property value type; null means untyped (any).
    pub ty: *const LvTypeDesc,
}

/// Host type descriptor declared by a plugin module.
#[repr(C)]
pub struct LvHostTypeDesc {
    pub type_id: u64,
    pub name_ptr: *const u8,
    pub name_len: usize,
    pub policy: u32,
    pub _reserved: u32,
    pub state_drop: LvStateDropFn,
    pub dispatch: LvHostTypeDispatchFn,
    pub methods_ptr: *const LvHostMethodDesc,
    pub methods_len: usize,
    pub properties_ptr: *const LvHostPropertyDesc,
    pub properties_len: usize,
    pub display_op: u64,
    pub eq_op: u64,
    pub hash_op: u64,
    pub step_op: u64,
    pub close_op: u64,
    pub transfer_op: u64,
    pub restore_op: u64,
    /// Optional iterator element type for host types with step_op; null
    /// means untyped (any).
    pub iterator_item: *const LvTypeDesc,
}

/// Versioned host API function table passed to the plugin entry point.
///
/// The table is static and valid for the whole process lifetime. Fields are
/// only ever appended for additive compatible changes; any layout-changing or
/// semantic break increments [`LV_ABI_VERSION`]. The order and types of this
/// struct are mirrored in `include/levitas_plugin.h`.
#[repr(C)]
pub struct LvHostApi {
    pub abi_version: u32,
    pub _reserved: u32,
    /// Size of this table in bytes (`size_of::<LvHostApi>()`).
    pub size: usize,

    // Value constructors (return an owned handle, never null).
    pub value_new_none: extern "C" fn() -> LvHandle,
    pub value_new_bool: extern "C" fn(u8) -> LvHandle,
    pub value_new_int: extern "C" fn(i64) -> LvHandle,
    pub value_new_float: extern "C" fn(f64) -> LvHandle,
    /// Copies `len` UTF-8 bytes from `ptr` into a new string value.
    pub value_new_str: extern "C" fn(*const u8, usize) -> LvHandle,
    /// Copies `len` bytes from `ptr` into a new bytes value.
    pub value_new_bytes: extern "C" fn(*const u8, usize) -> LvHandle,
    /// Creates an error value from kind/message UTF-8 slices.
    pub value_new_error: extern "C" fn(*const u8, usize, *const u8, usize) -> LvHandle,
    /// Creates a list by cloning `len` value handles (handles remain owned
    /// by the caller).
    pub value_new_list: extern "C" fn(*const LvHandle, usize) -> LvHandle,
    /// Creates a checked map by cloning `len` key/value pairs. On failure
    /// writes the host error into `ctx` and returns a non-`LV_OK` status.
    pub value_new_map: extern "C" fn(
        ctx: *mut LvContext,
        pairs: *const LvPair,
        len: usize,
        out: *mut LvHandle,
    ) -> LvStatus,

    // Handle lifetime.
    pub value_retain: extern "C" fn(LvHandle) -> LvHandle,
    pub value_release: extern "C" fn(LvHandle),

    // Introspection.
    pub value_tag: extern "C" fn(LvHandle) -> u32,
    /// Borrows the value's type name; valid while the handle is alive.
    pub value_type_name: extern "C" fn(
        LvHandle,
        *mut *const u8,
        *mut usize,
    ) -> LvStatus,

    // Checked scalar conversions: LV_OK or LV_ERR_TYPE.
    pub value_as_bool: extern "C" fn(LvHandle, *mut u8) -> LvStatus,
    pub value_as_int: extern "C" fn(LvHandle, *mut i64) -> LvStatus,
    pub value_as_float: extern "C" fn(LvHandle, *mut f64) -> LvStatus,
    /// Borrows UTF-8 string bytes; valid while the handle is alive.
    pub value_as_str: extern "C" fn(
        LvHandle,
        *mut *const u8,
        *mut usize,
    ) -> LvStatus,
    /// Borrows byte slice; valid while the handle is alive.
    pub value_as_bytes: extern "C" fn(
        LvHandle,
        *mut *const u8,
        *mut usize,
    ) -> LvStatus,

    // List/map access. Getter outputs are new owned handles.
    pub value_list_len: extern "C" fn(LvHandle, *mut usize) -> LvStatus,
    pub value_list_get: extern "C" fn(LvHandle, usize, *mut LvHandle) -> LvStatus,
    pub value_map_len: extern "C" fn(LvHandle, *mut usize) -> LvStatus,
    pub value_map_get: extern "C" fn(
        LvHandle,
        usize,
        *mut LvHandle,
        *mut LvHandle,
    ) -> LvStatus,

    // Host context bridge.
    pub ctx_call: extern "C" fn(
        ctx: *mut LvContext,
        callee: LvHandle,
        args: *const LvHandle,
        argc: usize,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_check_cancelled: extern "C" fn(ctx: *mut LvContext) -> LvStatus,
    pub ctx_interpreter_id: extern "C" fn(ctx: *mut LvContext) -> u64,
    pub ctx_write_stdout: extern "C" fn(
        ctx: *mut LvContext,
        ptr: *const u8,
        len: usize,
    ) -> LvStatus,
    pub ctx_flush_stdout: extern "C" fn(ctx: *mut LvContext) -> LvStatus,
    pub ctx_write_stderr: extern "C" fn(
        ctx: *mut LvContext,
        ptr: *const u8,
        len: usize,
    ) -> LvStatus,
    pub ctx_flush_stderr: extern "C" fn(ctx: *mut LvContext) -> LvStatus,

    // Call-context error slot.
    /// Sets the call context's error (used by plugin shims on failure).
    pub error_set: extern "C" fn(
        ctx: *mut LvContext,
        kind_ptr: *const u8,
        kind_len: usize,
        message_ptr: *const u8,
        message_len: usize,
    ),
    /// Borrows the call context's current error strings (valid until the
    /// context error is replaced or the call returns); LV_ERR_NOT_FOUND if
    /// none is set.
    pub error_get: extern "C" fn(
        ctx: *mut LvContext,
        kind_ptr: *mut *const u8,
        kind_len: *mut usize,
        message_ptr: *mut *const u8,
        message_len: *mut usize,
    ) -> LvStatus,

    // Host values, cells, callbacks, HostContext bridge, async op context.
    /// Wrap an opaque plugin state pointer as a host value of the declared
    /// host type. Host takes ownership of `state_ptr` on every return once
    /// `ctx` is valid (dropping it via the type's drop callback on failure).
    pub host_value_new: extern "C" fn(
        ctx: *mut LvContext,
        type_id: u64,
        state_ptr: *mut core::ffi::c_void,
        state_drop: LvStateDropFn,
        out: *mut LvHandle,
    ) -> LvStatus,
    /// Borrow the state pointer of a host value of `type_id` belonging to
    /// the active plugin module; LV_ERR_TYPE when the value is not a host
    /// value of that type (or belongs to another plugin module).
    pub value_host_state: extern "C" fn(
        ctx: *mut LvContext,
        handle: LvHandle,
        type_id: u64,
        out_state: *mut *mut core::ffi::c_void,
    ) -> LvStatus,
    pub ctx_new_cell: extern "C" fn(
        ctx: *mut LvContext,
        initial: LvHandle,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub cell_get: extern "C" fn(handle: LvHandle, out: *mut LvHandle) -> LvStatus,
    pub cell_set: extern "C" fn(handle: LvHandle, value: LvHandle) -> LvStatus,
    pub ctx_callback: extern "C" fn(
        ctx: *mut LvContext,
        callee: LvHandle,
        out: *mut *mut core::ffi::c_void,
    ) -> LvStatus,
    pub callback_retain: extern "C" fn(cb: *mut core::ffi::c_void) -> *mut core::ffi::c_void,
    pub callback_release: extern "C" fn(cb: *mut core::ffi::c_void),
    pub ctx_invoke: extern "C" fn(
        ctx: *mut LvContext,
        cb: *mut core::ffi::c_void,
        args: *const LvHandle,
        argc: usize,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_task_spawn: extern "C" fn(
        ctx: *mut LvContext,
        task: LvHandle,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_task_yield_now: extern "C" fn(
        ctx: *mut LvContext,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_task_cancel: extern "C" fn(
        ctx: *mut LvContext,
        task: LvHandle,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_task_scope: extern "C" fn(
        ctx: *mut LvContext,
        callable: LvHandle,
        args: *const LvHandle,
        argc: usize,
        shielded: u8,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_channel_new: extern "C" fn(
        ctx: *mut LvContext,
        capacity: usize,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_isolate_spawn: extern "C" fn(
        ctx: *mut LvContext,
        callable: LvHandle,
        args: *const LvHandle,
        argc: usize,
        out: *mut LvHandle,
    ) -> LvStatus,
    pub ctx_read_line: extern "C" fn(
        ctx: *mut LvContext,
        out: *mut LvBuffer,
    ) -> LvStatus,
    pub op_ctx_waker: extern "C" fn(ctx: *mut LvContext) -> *mut core::ffi::c_void,
    pub waker_retain: extern "C" fn(waker: *mut core::ffi::c_void) -> *mut core::ffi::c_void,
    pub waker_release: extern "C" fn(waker: *mut core::ffi::c_void),
    pub waker_wake: extern "C" fn(waker: *mut core::ffi::c_void),
    pub waker_same: extern "C" fn(
        a: *mut core::ffi::c_void,
        b: *mut core::ffi::c_void,
    ) -> u8,
    pub op_ctx_register_pending: extern "C" fn(ctx: *mut LvContext) -> LvStatus,
    pub op_ctx_schedule_wake_after: extern "C" fn(
        ctx: *mut LvContext,
        delay_secs: u64,
        delay_nanos: u32,
    ) -> LvStatus,
    pub op_ctx_unregister_pending: extern "C" fn(ctx: *mut LvContext),
    pub op_ctx_wake: extern "C" fn(ctx: *mut LvContext),
}
