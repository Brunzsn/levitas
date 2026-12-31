//! HostContext/HostOpContext bridge traits and callback scope/value types.

use super::*;

/// Context handed to `HostOp::poll`. It exposes the task waker and the
/// optional configured `HostAsyncDriver`, plus the engine
/// `HostContext` while the runtime polls the operation on the owning
/// isolate thread (SPEC 10.6). Through `host()` a pending operation can
/// call script code, create/invoke callbacks, and use the rest of the
/// native host API exactly like a synchronous native call, subject to
/// the same reentrancy rule. The context is `!Send + !Sync` because of
/// the borrowed host context.
pub struct HostOpContext<'a> {
    waker: HostWaker,
    driver: Option<Arc<dyn HostAsyncDriver>>,
    host: Option<&'a mut dyn HostContext>,
}

impl HostOpContext<'static> {
    pub fn new(waker: HostWaker) -> Self {
        HostOpContext { waker, driver: None, host: None }
    }
    pub fn with_driver(waker: HostWaker, driver: Option<Arc<dyn HostAsyncDriver>>) -> Self {
        HostOpContext { waker, driver, host: None }
    }
}

impl<'a> HostOpContext<'a> {
    /// Build a poll context that also carries a live engine host context.
    /// The executor uses this when polling pending operations; the host
    /// reference is only valid for that poll call.
    pub fn with_host(
        waker: HostWaker,
        driver: Option<Arc<dyn HostAsyncDriver>>,
        host: &'a mut dyn HostContext,
    ) -> Self {
        HostOpContext { waker, driver, host: Some(host) }
    }
    pub fn waker(&self) -> &HostWaker {
        &self.waker
    }
    pub fn wake(&self) {
        self.waker.wake();
    }
    /// True when this poll was invoked with a live engine host context.
    pub fn has_host(&self) -> bool {
        self.host.is_some()
    }
    /// Borrow the live engine host context for the duration of this poll.
    /// Returns `None` only when the operation is driven manually without
    /// an engine (tests); the executor always supplies one. The returned
    /// reference cannot outlive the poll call.
    pub fn host(&mut self) -> Option<&mut dyn HostContext> {
        match self.host {
            Some(ref mut host) => Some(&mut **host),
            None => None,
        }
    }
    pub fn driver(&self) -> Option<&Arc<dyn HostAsyncDriver>> {
        self.driver.as_ref()
    }
    pub fn has_driver(&self) -> bool {
        self.driver.is_some()
    }
    /// Hand this task's waker to the configured driver. Called by an
    /// operation during `poll` when it has arranged its external
    /// prerequisite with that driver.
    pub fn register_pending(&self) -> Result<(), HostError> {
        match &self.driver {
            Some(d) => d.register_waker(&self.waker),
            None => Err(no_driver_error()),
        }
    }
    /// Ask the configured driver to wake this task after `delay`.
    pub fn schedule_wake_after(&self, delay: Duration) -> Result<(), HostError> {
        match &self.driver {
            Some(d) => d.schedule_wake(delay, self.waker.clone()),
            None => Err(no_driver_error()),
        }
    }
    /// Detach this task's waker from the configured driver, if any.
    pub fn unregister_pending(&self) {
        if let Some(d) = &self.driver {
            d.unregister_waker(&self.waker);
        }
    }
}

/// The only window from native code back into the engine (SPEC 10.6).
pub trait HostContext {
    fn call(&mut self, callee: &Value, args: &[Value]) -> NativeResult;
    fn callback(&mut self, callee: &Value) -> Callback;
    fn invoke(&mut self, callback: &Callback, args: &[Value]) -> NativeResult;
    /// Let the engine track a newly created std.cell handle in its live-cell
    /// registry so the scoped Cell-rooted cycle collector (SPEC 10.5) can
    /// reclaim unreachable cycles through it.
    fn register_cell(&mut self, cell: &Value);
    /// Start an unstarted task as an owned child of the currently
    /// executing task (SPEC 6.7 `std.task.spawn`): the engine attaches
    /// it and appends it to the isolate FIFO ready queue, returning the
    /// same handle.
    fn task_spawn(&mut self, task: &Value) -> NativeResult;
    /// Create the unstarted lazy task behind `std.task.yield_now()`
    /// (SPEC 6.7): awaiting it requeues the awaiting task at the ready
    /// tail.
    fn task_yield_now(&mut self) -> NativeResult;
    /// Report whether cooperative cancellation is currently deliverable
    /// to the executing task (SPEC 6.7/10.6 `check_cancelled`): `Ok(())`
    /// when no request is pending or the task is shielded, and
    /// `Err(HostError)` (kind `"cancelled"`, message `task cancelled`)
    /// when an unmasked request is pending. Long-running synchronous
    /// native functions call this at safe points and return the error.
    fn check_cancelled(&mut self) -> Result<(), HostError>;
    /// Record a sticky cooperative cancellation request on a task and
    /// all its owned descendants (SPEC 6.7 `std.task.cancel`): the
    /// engine records the request through `vm_cancel_task_tree`,
    /// returning `none`; a direct request on an unstarted task
    /// completes it cancelled without running it.
    fn task_cancel(&mut self, task: &Value) -> NativeResult;
    /// Create an unstarted structured-scope task bound to `callable`
    /// and positional `args` (SPEC 6.7 `std.task.scope`/`std.task.shield`):
    /// `shielded` is true for `shield`, false for `scope`.
    fn task_scope(&mut self, callable: &Value, args: &[Value], shielded: bool) -> NativeResult;
    /// Create a fresh `std.channel` channel with the exact capacity
    /// (SPEC 10.7): the engine allocates the shared handle (its first
    /// external reference) and registers it with its channel graph.
    fn channel_new(&mut self, capacity: usize) -> NativeResult;
    /// Create a parallel isolate running `callable(args...)` on its own
    /// thread and return the already-running parent task handle
    /// (SPEC 10.7 `std.isolate.spawn`): the engine transfers the whole
    /// graph atomically before creating the isolate, attaches the task
    /// as an owned child of the current task, and delivers the child's
    /// result/error through the parent's thread-safe insertion queue.
    fn isolate_spawn(&mut self, callable: &Value, args: &[Value]) -> NativeResult;
    fn interpreter_id(&self) -> u64;
    /// Write text to the interpreter's configured standard output
    /// (SPEC 10.6 embedding standard I/O).
    fn write_stdout(&mut self, text: &str) -> Result<(), HostError>;
    /// Flush the interpreter's configured standard output.
    fn flush_stdout(&mut self) -> Result<(), HostError>;
    /// Write text to the interpreter's configured standard error
    /// (SPEC 10.6 embedding standard I/O, 10.5 std.fs).
    fn write_stderr(&mut self, text: &str) -> Result<(), HostError>;
    /// Flush the interpreter's configured standard error.
    fn flush_stderr(&mut self) -> Result<(), HostError>;
    /// Read one line (including any trailing newline) from the
    /// interpreter's configured standard input into 'buf', returning the
    /// number of bytes read (0 at EOF).
    fn read_line(&mut self, buf: &mut String) -> Result<usize, HostError>;
}

pub type CallbackScope = RefCell<HashMap<u64, Value>>;

thread_local! {
    /// Thread-local registry of callback scopes created on this thread.
    /// A Callback is a Send + Sync token so it may be stored inside a
    /// Shared host value (SPEC 10.6/10.7), while the actual script
    /// callees stay isolate-thread-local values: resolve() looks the
    /// token up only on the originating thread, and callbacks invoked
    /// from another thread/isolate fail with a catchable host error.
    static CALLBACK_SCOPES: RefCell<HashMap<u64, Weak<CallbackScope>>> =
        RefCell::new(HashMap::new());
}

static NEXT_CALLBACK_SCOPE_TOKEN: AtomicU64 = AtomicU64::new(1);

fn register_callback_scope(scope: Weak<CallbackScope>) -> u64 {
    let token = NEXT_CALLBACK_SCOPE_TOKEN.fetch_add(1, Ordering::SeqCst);
    CALLBACK_SCOPES.with(|cell| {
        let mut map = cell.borrow_mut();
        map.retain(|_, weak| weak.upgrade().is_some());
        map.insert(token, scope);
    });
    token
}

fn callback_scope_dead() -> HostError {
    HostError::host("callback scope is no longer alive")
}

struct PendingCallbackRemoval {
    scope_thread: std::thread::ThreadId,
    scope_token: u64,
    id: u64,
}

fn pending_callback_removals() -> &'static std::sync::Mutex<Vec<PendingCallbackRemoval>> {
    static PENDING: std::sync::OnceLock<std::sync::Mutex<Vec<PendingCallbackRemoval>>> =
        std::sync::OnceLock::new();
    PENDING.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

fn enqueue_callback_removal(
    scope_thread: std::thread::ThreadId,
    scope_token: u64,
    id: u64,
) {
    let queue = pending_callback_removals();
    let mut queue = queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    queue.push(PendingCallbackRemoval {
        scope_thread,
        scope_token,
        id,
    });
}

/// Drain callback-scope removals queued by the last drop of a Callback,
/// including drops that happened on a different thread or while a scope was
/// borrowed. Must be called on a thread before it inspects or mutates its
/// callback scope; safe to call from any thread.
pub fn drain_pending_callback_removals() {
    let current = std::thread::current().id();
    let candidates: Vec<(u64, u64)> = {
        let queue = pending_callback_removals();
        let mut queue = queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut mine = Vec::new();
        queue.retain(|entry| {
            if entry.scope_thread == current {
                mine.push((entry.scope_token, entry.id));
                false
            } else {
                true
            }
        });
        mine
    };
    if candidates.is_empty() {
        return;
    }
    let mut retry: Vec<(u64, u64)> = Vec::new();
    let _ = CALLBACK_SCOPES.try_with(|cell| {
        let map = match cell.try_borrow() {
            Ok(map) => map,
            Err(_) => {
                retry = candidates.clone();
                return;
            }
        };
        for (scope_token, id) in &candidates {
            let Some(scope) = map.get(scope_token).and_then(|weak| weak.upgrade()) else {
                continue;
            };
            match scope.try_borrow_mut() {
                Ok(mut values) => {
                    values.remove(id);
                }
                Err(_) => retry.push((*scope_token, *id)),
            }
        }
    });
    if retry.is_empty() {
        return;
    }
    let queue = pending_callback_removals();
    let mut queue = queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for (scope_token, id) in retry {
        queue.push(PendingCallbackRemoval {
            scope_thread: current,
            scope_token,
            id,
        });
    }
}

#[derive(Debug)]
pub struct Callback {
    /// Thread-local scope token registered on the scope-owning thread; no
    /// local Rc/RefCell reference lives in the Callback itself.
    scope_token: u64,
    interpreter_id: u64,
    id: u64,
    origin_thread: std::thread::ThreadId,
    /// Thread whose CALLBACK_SCOPES table owns scope_token (the creating
    /// thread for both constructors; may differ from origin_thread).
    scope_thread: std::thread::ThreadId,
    /// Number of live clones of this callback token. The last clone queues
    /// removal from the owning callback scope regardless of which thread
    /// drops it, or whether the scope is currently borrowed.
    owners: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Clone for Callback {
    fn clone(&self) -> Self {
        self.owners.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Callback {
            scope_token: self.scope_token,
            interpreter_id: self.interpreter_id,
            id: self.id,
            origin_thread: self.origin_thread,
            scope_thread: self.scope_thread,
            owners: self.owners.clone(),
        }
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        if self.owners.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) != 1 {
            return;
        }
        enqueue_callback_removal(self.scope_thread, self.scope_token, self.id);
    }
}

impl Callback {
    #[doc(hidden)]
    pub fn scope_owned(scope: Weak<CallbackScope>, interpreter_id: u64, id: u64) -> Callback {
        let current = std::thread::current().id();
        Callback {
            scope_token: register_callback_scope(scope),
            interpreter_id,
            id,
            origin_thread: current,
            scope_thread: current,
            owners: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(1)),
        }
    }
    #[doc(hidden)]
    pub fn scope_owned_with_thread(scope: Weak<CallbackScope>, interpreter_id: u64, id: u64, origin_thread: std::thread::ThreadId) -> Callback {
        Callback {
            scope_token: register_callback_scope(scope),
            interpreter_id,
            id,
            origin_thread,
            scope_thread: std::thread::current().id(),
            owners: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(1)),
        }
    }
    pub fn interpreter_id(&self) -> u64 { self.interpreter_id }
    pub fn origin_thread_id(&self) -> std::thread::ThreadId { self.origin_thread }
    pub fn check_origin_interpreter(&self, interpreter_id: u64) -> Result<(), HostError> {
        if self.interpreter_id != interpreter_id {
            return Err(HostError::host("callback belongs to a different interpreter"));
        }
        Ok(())
    }
    pub fn check_origin_thread(&self) -> Result<(), HostError> {
        if self.origin_thread != std::thread::current().id() {
            return Err(HostError::host("callback belongs to a different thread"));
        }
        Ok(())
    }
    pub fn check_origin(&self, interpreter_id: u64) -> Result<(), HostError> {
        self.check_origin_interpreter(interpreter_id)?;
        self.check_origin_thread()
    }
    pub fn resolve(&self) -> Result<Value, HostError> {
        if self.origin_thread != std::thread::current().id() {
            return Err(HostError::host("callback belongs to a different thread"));
        }
        drain_pending_callback_removals();
        let resolved = CALLBACK_SCOPES.try_with(|cell| -> Result<Value, HostError> {
            let map = cell.try_borrow().map_err(|_| callback_scope_dead())?;
            let weak = map.get(&self.scope_token).ok_or_else(callback_scope_dead)?;
            let scope = weak.upgrade().ok_or_else(callback_scope_dead)?;
            let borrowed = scope.try_borrow().map_err(|_| callback_scope_dead())?;
            borrowed.get(&self.id).cloned().ok_or_else(callback_scope_dead)
        });
        drain_pending_callback_removals();
        match resolved {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(callback_scope_dead()),
        }
    }
}
