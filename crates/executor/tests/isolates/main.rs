#![forbid(unsafe_code)]

//! Parallel isolates (SPEC 10.7): `std.isolate.spawn` on dedicated OS
//! threads with fresh heaps/module environments, atomic transfer
//! validation, cross-thread result delivery, cancellation, and the
//! embedding spawner intercept. Synchronization uses shared-host
//! condvars/counters only (no sleeps); every blocking host wait has
//! a bounded timeout that fails the test instead of hanging.

use levitas_core::host::{
    AsyncNativeStart, Callback, HostContext, HostDescriptor, HostError, HostType, NativeExport,
    NativeModule, NativeResult,
};

use levitas_core::value::CellVal;

use levitas_core::{
    materialize_snapshot_internal_edges, register_snapshot_internal_edges,
    release_snapshot_internal_edges, Arity, ChannelGraph, ChannelShared, TransferSnapshot,
    TryReceive, Value,
};

use levitas_executor::{DedicatedThreadIsolateSpawner, Interpreter, IsolateSpawner};

use levitas_syntax::{lexer, parser};

use std::any::Any;

use std::cell::RefCell;

use std::rc::Rc;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use std::sync::{Arc, Condvar, Mutex};

use std::time::{Duration, Instant};


#[path = "../common/mod.rs"]
pub mod common;

use common::{serial_lock, TempProject};


// ---- shared counter host type ------------------------------------------------

struct SharedCounter {
    value: Mutex<i64>,
    changed: Condvar,
}


fn counter_get(_ctx: &mut dyn HostContext, c: &SharedCounter, _args: &[Value]) -> NativeResult {
    Ok(Value::int(*c.value.lock().unwrap()))
}

fn counter_inc(_ctx: &mut dyn HostContext, c: &SharedCounter, _args: &[Value]) -> NativeResult {
    let mut v = c.value.lock().unwrap();
    *v += 1;
    let now = *v;
    c.changed.notify_all();
    Ok(Value::int(now))
}

fn counter_set(_ctx: &mut dyn HostContext, c: &SharedCounter, args: &[Value]) -> NativeResult {
    let mut v = c.value.lock().unwrap();
    *v = args[0].as_i64()?;
    c.changed.notify_all();
    Ok(Value::None)
}

fn counter_wait_until_timeout(_ctx: &mut dyn HostContext, c: &SharedCounter, args: &[Value]) -> NativeResult {
    let target = args[0].as_i64()?;
    let millis = args[1].as_i64()?.max(0) as u64;
    let deadline = Instant::now() + Duration::from_millis(millis);
    let mut v = c.value.lock().unwrap();
    while *v < target {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(Value::Bool(false));
        }
        let (guard, _) = c.changed.wait_timeout(v, remaining).unwrap();
        v = guard;
    }
    Ok(Value::Bool(true))
}

fn counter_wait_until(_ctx: &mut dyn HostContext, c: &SharedCounter, args: &[Value]) -> NativeResult {
    let target = args[0].as_i64()?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut v = c.value.lock().unwrap();
    while *v < target {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(HostError::host("wait_until timeout"));
        }
        let (guard, _) = c.changed.wait_timeout(v, remaining).unwrap();
        v = guard;
    }
    Ok(Value::Bool(true))
}

fn shared_counter_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<SharedCounter>::new("isocounter")
        .shared()
        .display(|c: &SharedCounter| format!("<isocounter {}>", c.value.lock().unwrap()))
        .read_only_method("get", Arity::exact(0), counter_get)
        .mutating_method("inc", Arity::exact(0), counter_inc)
        .mutating_method("set", Arity::exact(1), counter_set)
        .read_only_method("wait_until", Arity::exact(1), counter_wait_until)
        .read_only_method("wait_until_timeout", Arity::exact(2), counter_wait_until_timeout)
        .async_method("fetch_now", Arity::exact(0), counter_fetch_now)
        .build()
}

fn counter_fetch_now(_ctx: &mut dyn HostContext, c: &SharedCounter, _args: &[Value]) -> Result<AsyncNativeStart, HostError> {
    Ok(AsyncNativeStart::Ready(Ok(Value::int(*c.value.lock().unwrap()))))
}fn make_shared_counter(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let n = if args.is_empty() { 0 } else { args[0].as_i64()? };
    let desc = shared_counter_descriptor()?;
    desc.wrap_shared_arc(Arc::new(SharedCounter { value: Mutex::new(n), changed: Condvar::new() }))
}


// ---- shared host callback holder --------------------------------------------

struct SharedCallbackHolder {
    callback: Mutex<Option<Callback>>,
}

fn holder_store_callback(ctx: &mut dyn HostContext, h: &SharedCallbackHolder, args: &[Value]) -> NativeResult {
    let cb = ctx.callback(&args[0]);
    *h.callback.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    Ok(Value::None)
}

fn holder_invoke(ctx: &mut dyn HostContext, h: &SharedCallbackHolder, _args: &[Value]) -> NativeResult {
    let cb = h.callback.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match cb {
        Some(cb) => ctx.invoke(&cb, &[]),
        None => Err(HostError::host("no callback stored")),
    }
}

fn shared_callback_holder_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<SharedCallbackHolder>::new("isocallbacks")
        .shared()
        .display(|_| "<isocallbacks>".to_string())
        .mutating_method("store", Arity::exact(1), holder_store_callback)
        .read_only_method("invoke", Arity::exact(0), holder_invoke)
        .build()
}

fn make_callback_holder(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    shared_callback_holder_descriptor()?
        .wrap_shared_arc(Arc::new(SharedCallbackHolder { callback: Mutex::new(None) }))
}


// ---- local / transfer counters ----------------------------------------------

struct LocalCounter {
    value: RefCell<i64>,
}

fn local_get(_ctx: &mut dyn HostContext, c: &LocalCounter, _args: &[Value]) -> NativeResult {
    Ok(Value::int(*c.value.borrow()))
}

fn local_inc(_ctx: &mut dyn HostContext, c: &LocalCounter, _args: &[Value]) -> NativeResult {
    *c.value.borrow_mut() += 1;
    Ok(Value::int(*c.value.borrow()))
}

fn local_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<LocalCounter>::new("localcounter")
        .display(|c: &LocalCounter| format!("<localcounter {}>", c.value.borrow()))
        .read_only_method("get", Arity::exact(0), local_get)
        .mutating_method("inc", Arity::exact(0), local_inc)
        .build()
}

fn make_local_counter(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let n = if args.is_empty() { 0 } else { args[0].as_i64()? };
    local_descriptor()?.wrap(LocalCounter { value: RefCell::new(n) })
}


struct TransferPayload {
    value: i64,
}

fn transfer_ok(c: &LocalCounter) -> Result<Arc<dyn Any + Send + Sync>, HostError> {
    Ok(Arc::new(TransferPayload { value: *c.value.borrow() }))
}

fn transfer_failing(_c: &LocalCounter) -> Result<Arc<dyn Any + Send + Sync>, HostError> {
    Err(HostError::value("transfer boom"))
}

fn restore_ok(payload: &dyn Any) -> Result<LocalCounter, HostError> {
    let p = payload
        .downcast_ref::<TransferPayload>()
        .ok_or_else(|| HostError::host("bad transfer payload"))?;
    Ok(LocalCounter { value: RefCell::new(p.value) })
}

fn transfer_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<LocalCounter>::new("transfercounter")
        .display(|c: &LocalCounter| format!("<transfercounter {}>", c.value.borrow()))
        .read_only_method("get", Arity::exact(0), local_get)
        .mutating_method("inc", Arity::exact(0), local_inc)
        .transfer(transfer_ok, restore_ok)
        .build()
}

fn make_transfer_counter(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let n = if args.is_empty() { 0 } else { args[0].as_i64()? };
    transfer_descriptor()?.wrap(LocalCounter { value: RefCell::new(n) })
}

fn failing_transfer_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<LocalCounter>::new("failingtransfer")
        .transfer(transfer_failing, restore_ok)
        .build()
}

fn make_failing_transfer(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    failing_transfer_descriptor()?.wrap(LocalCounter { value: RefCell::new(1) })
}


fn restore_failing(_payload: &dyn Any) -> Result<LocalCounter, HostError> {
    Err(HostError::value("restore boom"))
}

fn restorefail_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<LocalCounter>::new("restorefail")
        .display(|c: &LocalCounter| format!("<restorefail {}>", c.value.borrow()))
        .read_only_method("get", Arity::exact(0), local_get)
        .mutating_method("inc", Arity::exact(0), local_inc)
        .transfer(transfer_ok, restore_failing)
        .build()
}

fn make_restorefail_counter(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let n = if args.is_empty() { 0 } else { args[0].as_i64()? };
    restorefail_descriptor()?.wrap(LocalCounter { value: RefCell::new(n) })
}

fn panicker_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    panic!("child boom");
}


// ---- panic-on-drop teardown fixture -----------------------------------------

struct TeardownPayload {
    restores: Arc<AtomicUsize>,
}

struct TeardownPanicker {
    restores: Arc<AtomicUsize>,
    armed: bool,
}

impl Drop for TeardownPanicker {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // Panic once even if unwinding drops another armed copy; a
        // second panic during unwind would abort the test process.
        static PANICKED: AtomicBool = AtomicBool::new(false);
        if !PANICKED.swap(true, Ordering::SeqCst) {
            panic!("child teardown boom");
        }
    }
}

fn teardown_transfer(value: &TeardownPanicker) -> Result<Arc<dyn Any + Send + Sync>, HostError> {
    Ok(Arc::new(TeardownPayload { restores: value.restores.clone() }))
}

fn teardown_restore(payload: &dyn Any) -> Result<TeardownPanicker, HostError> {
    let payload = payload
        .downcast_ref::<TeardownPayload>()
        .ok_or_else(|| HostError::host("bad teardown payload"))?;
    let restore_index = payload.restores.fetch_add(1, Ordering::SeqCst);
    Ok(TeardownPanicker {
        restores: payload.restores.clone(),
        // Spawn validation probe-materializes and drops one copy before
        // creating the child; only the real child restore is armed to
        // panic during child teardown (after real completion delivery).
        armed: restore_index > 0,
    })
}

fn teardown_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<TeardownPanicker>::new("teardownpanicker")
        .display(|_| "<teardownpanicker>".to_string())
        .transfer(teardown_transfer, teardown_restore)
        .build()
}

fn make_teardown_panicker(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    teardown_descriptor()?.wrap(TeardownPanicker {
        restores: Arc::new(AtomicUsize::new(0)),
        armed: false,
    })
}

fn async_inc_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> Result<AsyncNativeStart, HostError> {
    Ok(AsyncNativeStart::Ready(Ok(Value::int(args[0].as_i64()? + 1))))
}

fn cell_consts_module() -> NativeModule {
    NativeModule::new("myapp.cellconsts").constant(
        "box",
        Value::Cell(Rc::new(CellVal::new(Value::int(5)))),
    )
}

fn bad_consts_module() -> NativeModule {
    let thing = local_descriptor()
        .expect("local descriptor")
        .wrap(LocalCounter { value: RefCell::new(41) })
        .expect("local constant wrap");
    NativeModule::new("myapp.badconsts")
        .constant("thing", thing)
        .constant("box", Value::Cell(Rc::new(CellVal::new(Value::int(5)))))
}

static CHANNEL_IDS: AtomicUsize = AtomicUsize::new(7000);

static CREATED_CHANNELS: Mutex<Vec<Arc<ChannelShared>>> = Mutex::new(Vec::new());

fn make_channel_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    let id = CHANNEL_IDS.fetch_add(1, Ordering::SeqCst) as u64;
    let shared = Arc::new(ChannelShared::new_with_capacity(id, 1));
    CREATED_CHANNELS.lock().unwrap_or_else(|e| e.into_inner()).push(shared.clone());
    Ok(Value::channel_with_shared(shared))
}


fn created_channel_at(index: usize) -> Arc<ChannelShared> {
    CREATED_CHANNELS.lock().unwrap_or_else(|e| e.into_inner())[index].clone()
}


fn clear_created_channels() {
    CREATED_CHANNELS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}


fn iso_module() -> NativeModule {
    NativeModule::new("myapp.iso")
        .function("make_shared_counter", Arity::Range(0, Some(1)), make_shared_counter)
        .function("make_local_counter", Arity::Range(0, Some(1)), make_local_counter)
        .function("make_transfer_counter", Arity::Range(0, Some(1)), make_transfer_counter)
        .function("make_failing_transfer", Arity::exact(0), make_failing_transfer)
        .function("make_restorefail_counter", Arity::Range(0, Some(1)), make_restorefail_counter)
        .function("panicker", Arity::exact(0), panicker_fn)
        .function("make_teardown_panicker", Arity::exact(0), make_teardown_panicker)
        .async_function("async_inc", Arity::exact(1), async_inc_fn)
        .function("make_channel", Arity::exact(0), make_channel_fn)
        .function("make_callback_holder", Arity::exact(0), make_callback_holder)
        .host_type(local_descriptor().expect("local descriptor"))
        .host_type(transfer_descriptor().expect("transfer descriptor"))
        .host_type(restorefail_descriptor().expect("restorefail descriptor"))
        .host_type(teardown_descriptor().expect("teardown descriptor"))
}


// ---- fresh native state module ----------------------------------------------

static BOOT_CALLS: AtomicUsize = AtomicUsize::new(0);

static INSTANCE_CALLS: AtomicUsize = AtomicUsize::new(0);


fn bump_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    let n = BOOT_CALLS.fetch_add(1, Ordering::SeqCst) + 1;
    Ok(Value::int(n as i64))
}

fn add1_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(args[0].as_i64()? + 1))
}

fn state_init_hook(_ctx: &mut dyn HostContext) -> Result<Vec<NativeExport>, HostError> {
    let n = INSTANCE_CALLS.fetch_add(1, Ordering::SeqCst) + 1;
    Ok(vec![
        NativeExport::constant("instance", Value::int(n as i64)),
        NativeExport::function("bump", Arity::exact(0), bump_fn),
        NativeExport::function("add1", Arity::exact(1), add1_fn),
    ])
}

fn state_module() -> NativeModule {
    NativeModule::new("myapp.isostate").init(state_init_hook)
}


// ---- spawner fixtures ---------------------------------------------------------

struct FailSpawner {
    calls: Arc<AtomicUsize>,
}

    impl IsolateSpawner for FailSpawner {
        fn spawn_isolate_thread(
            &self,
            _job: Box<dyn FnOnce() + Send + 'static>,
        ) -> Result<levitas_executor::IsolateJoinHandle, HostError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(HostError::host("failed to create isolate thread"))
        }
        fn name(&self) -> &str {
            "fail-spawner"
        }
    }

struct CountingSpawner {
    calls: Arc<AtomicUsize>,
}

impl IsolateSpawner for CountingSpawner {
    fn spawn_isolate_thread(
        &self,
        job: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<levitas_executor::IsolateJoinHandle, HostError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        DedicatedThreadIsolateSpawner::new().spawn_isolate_thread(job)
    }
    fn name(&self) -> &str {
        "counting-spawner"
    }
}


struct GateState {
    open: Mutex<bool>,
    cv: Condvar,
}


static SPAWN_GATE: Mutex<Option<Arc<GateState>>> = Mutex::new(None);


fn gate_release_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    if let Some(gate) = SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let mut open = gate.open.lock().unwrap_or_else(|e| e.into_inner());
        *open = true;
        gate.cv.notify_all();
    }
    Ok(Value::None)
}


fn gate_module() -> NativeModule {
    NativeModule::new("myapp.gate").function("release", Arity::exact(0), gate_release_fn)
}


struct GatedSpawner {
    gate: Arc<GateState>,
}

impl IsolateSpawner for GatedSpawner {
    fn spawn_isolate_thread(
        &self,
        job: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<levitas_executor::IsolateJoinHandle, HostError> {
        let gate = self.gate.clone();
        DedicatedThreadIsolateSpawner::new().spawn_isolate_thread(Box::new(move || {
            let mut open = gate.open.lock().unwrap_or_else(|e| e.into_inner());
            while !*open {
                open = gate.cv.wait(open).unwrap_or_else(|e| e.into_inner());
            }
            drop(open);
            job();
        }))
    }
    fn name(&self) -> &str {
        "gated-spawner"
    }
}


// ---- harness ------------------------------------------------------------------

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}


fn repl_interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp.register_native_module(iso_module()).expect("iso module");
    interp.register_native_module(state_module()).expect("state module");
    interp
}


fn eval_repr(interp: &mut Interpreter, src: &str) -> String {
    let stmts = parse(src);
    interp
        .run_repl(&stmts)
        .expect("script should run")
        .expect("expected trailing value")
        .repr()
}


fn run_project(name: &str, files: &[(&str, &str)]) -> (TempProject, Interpreter) {
    let project = TempProject::new(name);
    for (rel, contents) in files {
        project.write(rel, contents);
    }
    let mut interp = repl_interp();
    interp.run_entry_file(&project.entry()).expect("entry should run");
    (project, interp)
}


const LEAF: &str = "\
from myapp.isostate import bump, instance\n\
from std.cell import cell\n\
boots = bump()\n\
g = 10\n\
cellbox = cell(0)\n\
function info() { return [boots, instance, g, cellbox.get()] }\n\
function set_g(v) { g = v }\n\
function cell_set(v) { cellbox.set(v) }\n";

mod spawn_transfer;
mod cancel_errors;
mod env_process;
