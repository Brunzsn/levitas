use crate::*;
use crate::host_api::{host_api, host_api_raw};
use levitas_abi::*;
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::null_mut;
use std::time::Duration;

/// Owned cloneable waker handle. Sent to external completion sources and
/// woken from any thread; dropping releases the host reference.
pub struct Waker {
    pub(crate) raw: *mut c_void,
}

impl Clone for Waker {
    fn clone(&self) -> Self {
        let api = host_api_raw();
        let raw = if api.is_null() || self.raw.is_null() {
            self.raw
        } else {
            unsafe { ((*(api as *const LvHostApi)).waker_retain)(self.raw) }
        };
        Waker { raw }
    }
}
impl Drop for Waker {
    fn drop(&mut self) {
        let api = host_api_raw();
        if !api.is_null() && !self.raw.is_null() {
            unsafe { ((*(api as *const LvHostApi)).waker_release)(self.raw) };
        }
    }
}
// SAFETY: host wakers are Arc-backed Send + Sync handles; the raw pointer is
// only passed to thread-safe host retain/release/wake table functions.
unsafe impl Send for Waker {}
unsafe impl Sync for Waker {}

impl Waker {
    pub fn wake(&self) {
        if !self.raw.is_null() {
            (host_api().waker_wake)(self.raw);
        }
    }
    pub fn same(&self, other: &Waker) -> bool {
        if self.raw.is_null() || other.raw.is_null() {
            return false;
        }
        (host_api().waker_same)(self.raw, other.raw) != 0
    }
}

/// Weak, scope-bound script callback token. Cloneable and storable in host
/// state; invocation requires an active Context.
pub struct Callback {
    pub(crate) raw: *mut c_void,
}

impl Clone for Callback {
    fn clone(&self) -> Self {
        let raw = (host_api().callback_retain)(self.raw);
        Callback { raw }
    }
}
impl Drop for Callback {
    fn drop(&mut self) {
        let api = host_api_raw();
        if !api.is_null() && !self.raw.is_null() {
            unsafe { ((*(api as *const LvHostApi)).callback_release)(self.raw) };
        }
    }
}
unsafe impl Send for Callback {}
unsafe impl Sync for Callback {}

/// Result of polling a plugin host operation.
pub enum Poll<T> {
    Ready(T),
    Pending,
}

/// Plugin-side async operation trait (mirrors the core HostOp contract).
/// `poll` runs on the owning isolate thread with a live host context
/// ([`HostOpContext`] dereferences to [`Context`], exposing `call`,
/// `callback`/`invoke`, task/channel/stdio APIs, and so on), so a pending
/// operation may call back into script code under the normal native
/// reentrancy rule: never hold host-state borrows/locks across a call
/// into the engine or across returning `Pending`. The operation may keep
/// owned `Value` handles in its state across polls; they are released
/// when the operation completes, is cancelled, or is dropped. External
/// threads may only keep a cloned `Waker` (and converted `Send + Sync`
/// data), never `Value` or `Context` handles.
pub trait HostOp {
    /// Poll the operation once with a live host context. The context and
    /// anything reachable from it are only valid during this call.
    fn poll(&mut self, context: &mut HostOpContext) -> Poll<NativeResult>;
    /// Cancellation hook. Runs without a host context; release host
    /// resources only and do not call back into the engine.
    fn cancel(&mut self);
}

/// Start result of an async plugin export producer or async host method.
pub enum AsyncNativeStart {
    Ready(NativeResult),
    Pending(Box<dyn HostOp>),
}

impl AsyncNativeStart {
    pub fn ready(value: Value) -> Self {
        AsyncNativeStart::Ready(Ok(value))
    }
    pub fn pending(op: impl HostOp + 'static) -> Self {
        AsyncNativeStart::Pending(Box::new(op))
    }
}

/// Context passed to [`HostOp::poll`]. The waker/driver hooks are always
/// available; while the runtime polls the operation on the owning isolate
/// thread it also carries the live host context, so `HostOpContext`
/// dereferences to [`Context`] for `call`, `callback`/`invoke`, task,
/// channel, stdio, and value-bridge operations (SPEC 10.6). These
/// references are valid only for the duration of the poll call; only the
/// `Waker` and `Send + Sync` external data may outlive it or cross threads.
pub struct HostOpContext {
    pub(crate) context: Context,
}

impl HostOpContext {
    pub fn waker(&self) -> Waker {
        let raw = if self.context.raw.is_null() {
            null_mut()
        } else {
            (host_api().op_ctx_waker)(self.context.raw)
        };
        Waker { raw }
    }
    pub fn wake(&self) {
        if !self.context.raw.is_null() {
            (host_api().op_ctx_wake)(self.context.raw);
        }
    }
    pub fn register_pending(&self) -> std::result::Result<(), Error> {
        let status = if self.context.raw.is_null() {
            LV_ERR_INVALID
        } else {
            (host_api().op_ctx_register_pending)(self.context.raw)
        };
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.context.raw, status, "host operation registration failed"))
        }
    }
    pub fn schedule_wake_after(&self, delay: Duration) -> std::result::Result<(), Error> {
        let status = if self.context.raw.is_null() {
            LV_ERR_INVALID
        } else {
            (host_api().op_ctx_schedule_wake_after)(self.context.raw, delay.as_secs(), delay.subsec_nanos())
        };
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.context.raw, status, "host wake scheduling failed"))
        }
    }
    pub fn unregister_pending(&self) {
        if !self.context.raw.is_null() {
            (host_api().op_ctx_unregister_pending)(self.context.raw);
        }
    }
    /// Full host context for this poll, exposing the same operations as a
    /// synchronous export (`call`, `callback`, `invoke`, task/channel,
    /// stdio, cells, host values). Valid only during the poll call.
    pub fn host(&mut self) -> &mut Context {
        &mut self.context
    }
    /// Construct a checked map during a poll.
    pub fn map(&mut self, pairs: Vec<(Value, Value)>) -> Result<Value> {
        self.context.map(pairs)
    }
}

impl std::ops::Deref for HostOpContext {
    type Target = Context;
    fn deref(&self) -> &Context {
        &self.context
    }
}

impl std::ops::DerefMut for HostOpContext {
    fn deref_mut(&mut self) -> &mut Context {
        &mut self.context
    }
}

struct ErasedOp {
    pub(crate) op: Box<dyn HostOp>,
}

static SDK_OP_VTABLE: LvHostOpVtable = LvHostOpVtable {
    poll: sdk_op_poll,
    cancel: sdk_op_cancel,
    drop: sdk_op_drop,
};

extern "C" fn sdk_op_poll(
    op: *mut LvHostOp,
    ctx: *mut LvContext,
    out: *mut LvHostOpPollOut,
) -> LvStatus {
    if op.is_null() || out.is_null() {
        return LV_ERR_INVALID;
    }
    unsafe {
        (*out).kind = LV_POLL_PENDING;
        (*out)._reserved = 0;
        (*out).value = null_mut();
    }
    let state = unsafe { (*op).state };
    if state.is_null() {
        report_error(ctx, &Error::host("plugin host operation has no state"));
        return LV_ERR_PLUGIN;
    }
    let holder = unsafe { &mut *(state as *mut ErasedOp) };
    let mut op_ctx = HostOpContext { context: Context { raw: ctx } };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| holder.op.poll(&mut op_ctx)));
    match outcome {
        Ok(Poll::Pending) => LV_OK,
        Ok(Poll::Ready(Ok(value))) => {
            unsafe {
                (*out).kind = LV_POLL_READY;
                (*out).value = value.into_raw();
            }
            LV_OK
        }
        Ok(Poll::Ready(Err(error))) => {
            report_error(ctx, &error);
            LV_ERR_PLUGIN
        }
        Err(_) => {
            report_panic(ctx);
            LV_ERR_PLUGIN
        }
    }
}

extern "C" fn sdk_op_cancel(op: *mut LvHostOp) {
    if op.is_null() {
        return;
    }
    unsafe {
        let state = (*op).state;
        if !state.is_null() {
            let holder = &mut *(state as *mut ErasedOp);
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| holder.op.cancel()));
        }
    }
}

extern "C" fn sdk_op_drop(op: *mut LvHostOp) {
    if op.is_null() {
        return;
    }
    unsafe {
        let state = (*op).state;
        if !state.is_null() {
            // Dropping the erased operation runs the plugin's HostOp Drop
            // impl, which may panic; contain it so it cannot unwind across
            // the C ABI boundary and abort the host. The outer LvHostOp box
            // is still released below even when the state destructor panics.
            let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
                drop(Box::from_raw(state as *mut ErasedOp));
            }));
        }
        drop(Box::from_raw(op));
    }
}

pub(crate) fn box_sdk_op(op: Box<dyn HostOp>) -> *mut LvHostOp {
    let state = Box::into_raw(Box::new(ErasedOp { op })) as *mut c_void;
    Box::into_raw(Box::new(LvHostOp {
        state,
        vtable: &SDK_OP_VTABLE as *const LvHostOpVtable,
    }))
}

pub(crate) fn write_async_start(
    ctx: *mut LvContext,
    out: *mut LvAsyncStartOut,
    start: AsyncNativeStart,
) -> LvStatus {
    match start {
        AsyncNativeStart::Ready(Ok(value)) => {
            unsafe {
                (*out).kind = LV_ASYNC_READY;
                (*out)._reserved = 0;
                (*out).value = value.into_raw();
                (*out).op = null_mut();
            }
            LV_OK
        }
        AsyncNativeStart::Ready(Err(error)) => {
            unsafe {
                (*out).kind = LV_ASYNC_READY;
                (*out)._reserved = 0;
                (*out).value = null_mut();
                (*out).op = null_mut();
            }
            report_error(ctx, &error);
            LV_ERR_PLUGIN
        }
        AsyncNativeStart::Pending(op) => {
            let raw_op = box_sdk_op(op);
            unsafe {
                (*out).kind = LV_ASYNC_PENDING;
                (*out)._reserved = 0;
                (*out).value = null_mut();
                (*out).op = raw_op;
            }
            LV_OK
        }
    }
}

/// Releases the transferred argument handles when a shim scope ends,
/// including on panic unwinding; avoids materializing a `Vec<Value>` per call.
struct ReleasedArgs {
    pub(crate) ptr: *const LvHandle,
    pub(crate) len: usize,
}

impl Drop for ReleasedArgs {
    fn drop(&mut self) {
        if self.len == 0 || self.ptr.is_null() {
            return;
        }
        let api = host_api_raw();
        if api.is_null() {
            return;
        }
        // SAFETY: the host supplied `len` argument handles for this call;
        // ownership was transferred to the callee (this shim).
        unsafe {
            let handles = std::slice::from_raw_parts(self.ptr, self.len);
            for &handle in handles {
                if !handle.is_null() {
                    ((*api).value_release)(handle);
                }
            }
        }
    }
}

/// Borrow the transferred host handles directly as `&[Value]`. `Value` is
/// `#[repr(transparent)]` over `LvHandle`, so this is layout-identical; the
/// slice is never dropped, and `ReleasedArgs` releases the owning handles
/// exactly once when the call/panic scope ends.
pub(crate) fn borrowed_arg_values<'a>(args: *const LvHandle, argc: usize) -> &'a [Value] {
    if argc == 0 {
        &[]
    } else {
        // SAFETY: caller checked args is non-null, every handle is non-null,
        // and Value has the identical single-pointer layout.
        unsafe { std::slice::from_raw_parts(args as *const Value, argc) }
    }
}

#[doc(hidden)]
pub fn __shim_async_call<F>(
    ctx: *mut LvContext,
    args: *const LvHandle,
    argc: usize,
    out: *mut LvAsyncStartOut,
    func: F,
) -> LvStatus
where
    F: FnOnce(&mut Context, &[Value]) -> AsyncNativeResult,
{
    if ctx.is_null() || out.is_null() || (argc > 0 && args.is_null()) {
        return LV_ERR_INVALID;
    }
    unsafe {
        (*out).kind = LV_ASYNC_READY;
        (*out)._reserved = 0;
        (*out).value = null_mut();
        (*out).op = null_mut();
    }
    if argc > 0 {
        let handles = unsafe { std::slice::from_raw_parts(args, argc) };
        if handles.iter().any(|handle| handle.is_null()) {
            return LV_ERR_INVALID;
        }
    }
    let _release = ReleasedArgs { ptr: args, len: argc };
    let values = borrowed_arg_values(args, argc);
    let mut context = Context { raw: ctx };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| func(&mut context, values)));
    match outcome {
        Ok(Ok(start)) => write_async_start(ctx, out, start),
        Ok(Err(error)) => {
            report_error(ctx, &error);
            LV_ERR_PLUGIN
        }
        Err(_) => {
            report_panic(ctx);
            LV_ERR_PLUGIN
        }
    }
}

/// Hidden helper called by macro-generated synchronous export shims.
#[doc(hidden)]
pub fn __shim_call<F>(
    ctx: *mut LvContext,
    args: *const LvHandle,
    argc: usize,
    out: *mut LvHandle,
    func: F,
) -> LvStatus
where
    F: FnOnce(&mut Context, &[Value]) -> NativeResult,
{
    if ctx.is_null() || out.is_null() || (argc > 0 && args.is_null()) {
        return LV_ERR_INVALID;
    }
    unsafe { *out = null_mut() };
    if argc > 0 {
        let handles = unsafe { std::slice::from_raw_parts(args, argc) };
        if handles.iter().any(|handle| handle.is_null()) {
            return LV_ERR_INVALID;
        }
    }
    let _release = ReleasedArgs { ptr: args, len: argc };
    let values = borrowed_arg_values(args, argc);
    let mut context = Context { raw: ctx };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| func(&mut context, values)));
    match outcome {
        Ok(Ok(value)) => {
            let raw = value.into_raw();
            unsafe { *out = raw };
            LV_OK
        }
        Ok(Err(error)) => {
            report_error(ctx, &error);
            LV_ERR_PLUGIN
        }
        Err(_) => {
            report_panic(ctx);
            LV_ERR_PLUGIN
        }
    }
}

#[doc(hidden)]
pub fn __shim_const<F>(ctx: *mut LvContext, out: *mut LvHandle, func: F) -> LvStatus
where
    F: FnOnce(&mut Context) -> NativeResult,
{
    if ctx.is_null() || out.is_null() {
        return LV_ERR_INVALID;
    }
    unsafe { *out = null_mut() };
    let mut context = Context { raw: ctx };
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| func(&mut context)));
    match outcome {
        Ok(Ok(value)) => {
            let raw = value.into_raw();
            unsafe { *out = raw };
            LV_OK
        }
        Ok(Err(error)) => {
            report_error(ctx, &error);
            LV_ERR_PLUGIN
        }
        Err(_) => {
            report_panic(ctx);
            LV_ERR_PLUGIN
        }
    }
}

// ---------------------------------------------------------------------------
// Host context and value utilities
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static OP_DROPS: AtomicUsize = AtomicUsize::new(0);

    struct PanicOnDropOp;

    impl HostOp for PanicOnDropOp {
        fn poll(&mut self, _context: &mut HostOpContext) -> Poll<NativeResult> {
            Poll::Pending
        }
        fn cancel(&mut self) {}
    }

    impl Drop for PanicOnDropOp {
        fn drop(&mut self) {
            OP_DROPS.fetch_add(1, Ordering::SeqCst);
            panic!("plugin host operation drop panic");
        }
    }

    #[test]
    fn sdk_op_drop_contains_panicking_operation_destructors() {
        OP_DROPS.store(0, Ordering::SeqCst);
        let raw = box_sdk_op(Box::new(PanicOnDropOp));
        sdk_op_drop(raw);
        assert_eq!(OP_DROPS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn sdk_op_drop_ignores_null_operation() {
        sdk_op_drop(std::ptr::null_mut());
    }
}
