use levitas_syntax::ast::*;
use levitas_syntax::snapshot::ModuleSnapshot;
use levitas_core::error::{err_kind, IResult, RuntimeError};
use levitas_core::ops::{compare_values, resolve_index, to_byte};
use levitas_core::host::{
    Callback, CallbackScope, HostAsyncDriver, HostContext, HostError,
    NativeResult, NativeModule, ProcessStdio, ScriptStdio,
};
use levitas_core::value::{validate_map_key, write_repr, Captures, ModuleVal, Value};
use levitas_core::Number;
use levitas_core::transfer::{TransferNode, TransferSnapshot};
use levitas_core::{ChannelGraph, ChannelGraphSweepReport};
use levitas_stdlib::call_builtin_with_stdio;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, OnceLock};

mod collector;
mod access;
mod host;
mod invoke;
pub(crate) use access::{descend_mut, get_attribute, set_final, short};
mod loader;
use loader::{
    absolutize_path, canonical_identity, extract_import_decls, find_project_root_from,
    loaded_module_index, strip_verbatim_prefix, validate_import_decls,
    ImportDeclInfo, LoadFrame, LoadStack, LoadedModule, ModuleEnv, ModuleInitCheckpoint,
};
pub mod vm;
pub mod transfer;
pub(crate) use transfer::ChannelTransferResolver;
pub mod isolates;

use collector::sweep_clear_task_runtime as clear_task_runtime;
static NEXT_INTERPRETER_ID: AtomicU64 = AtomicU64::new(1);

fn next_interpreter_id() -> u64 {
    NEXT_INTERPRETER_ID.fetch_add(1, AtomicOrdering::SeqCst)
}

/// Interpreter stdio (SPEC 10.6/10.7): either thread-shareable
/// (default process stdio, or a `Send` stdio installed with
/// `set_stdio_send`) so child isolates inherit the same handles
/// behind a per-call Mutex, or a plain local `Box<dyn ScriptStdio>`
/// installed with `set_stdio` (for embedders whose handles are not
/// `Send`; such stdio cannot cross to a child thread; spawning a child
/// isolate with such non-shareable stdio fails atomically with a
/// catchable host error instead of silently substituting different
/// handles (SPEC 10.7 configuration inheritance)).
pub(crate) enum StdioHandle {
    Shared(Arc<std::sync::Mutex<Box<dyn ScriptStdio + Send>>>),
    Local(Box<dyn ScriptStdio>),
}

impl StdioHandle {
    pub(crate) fn process() -> Self {
        StdioHandle::Shared(Arc::new(std::sync::Mutex::new(
            Box::new(ProcessStdio::new()) as Box<dyn ScriptStdio + Send>
        )))
    }
    pub(crate) fn from_send(stdio: Box<dyn ScriptStdio + Send>) -> Self {
        StdioHandle::Shared(Arc::new(std::sync::Mutex::new(stdio)))
    }
    pub(crate) fn shared_arc(&self) -> Option<Arc<std::sync::Mutex<Box<dyn ScriptStdio + Send>>>> {
        match self {
            StdioHandle::Shared(arc) => Some(arc.clone()),
            StdioHandle::Local(_) => None,
        }
    }
    pub(crate) fn is_shareable(&self) -> bool {
        matches!(self, StdioHandle::Shared(_))
    }
    pub(crate) fn write(&mut self, text: &str) -> Result<(), std::io::Error> {
        match self {
            StdioHandle::Shared(arc) => arc.lock().unwrap_or_else(|e| e.into_inner()).write(text),
            StdioHandle::Local(stdio) => stdio.write(text),
        }
    }
    pub(crate) fn flush(&mut self) -> Result<(), std::io::Error> {
        match self {
            StdioHandle::Shared(arc) => arc.lock().unwrap_or_else(|e| e.into_inner()).flush(),
            StdioHandle::Local(stdio) => stdio.flush(),
        }
    }
    pub(crate) fn read_line(&mut self, buf: &mut String) -> Result<usize, std::io::Error> {
        match self {
            StdioHandle::Shared(arc) => arc.lock().unwrap_or_else(|e| e.into_inner()).read_line(buf),
            StdioHandle::Local(stdio) => stdio.read_line(buf),
        }
    }
    pub(crate) fn write_stderr(&mut self, text: &str) -> Result<(), std::io::Error> {
        match self {
            StdioHandle::Shared(arc) => arc.lock().unwrap_or_else(|e| e.into_inner()).write_stderr(text),
            StdioHandle::Local(stdio) => stdio.write_stderr(text),
        }
    }
    pub(crate) fn flush_stderr(&mut self) -> Result<(), std::io::Error> {
        match self {
            StdioHandle::Shared(arc) => arc.lock().unwrap_or_else(|e| e.into_inner()).flush_stderr(),
            StdioHandle::Local(stdio) => stdio.flush_stderr(),
        }
    }
}

/// Run a builtin against whichever stdio kind this isolate holds.
/// Pure builtins (length/type/string/bytes/integer/float/boolean/abs/
/// min/max/enumerate/range/now) need no stdio or script args, so they
/// dispatch by id without locking shared stdio; impure ones still
/// resolve their id once before taking the handle lock.
pub(crate) fn call_builtin_on_stdio(
    handle: &mut StdioHandle,
    name: &str,
    args: &[Value],
    line: usize,
    script_args: &[String],
) -> IResult<Value> {
    let resolved = levitas_stdlib::BuiltinId::from_name(name);
    if let Some(id) = resolved {
        if id.is_pure() {
            return levitas_stdlib::call_builtin_id_pure(id, args, line);
        }
    }
    match handle {
        StdioHandle::Shared(arc) => {
            let mut guard = arc.lock().unwrap_or_else(|e| e.into_inner());
            match resolved {
                Some(id) => levitas_stdlib::call_builtin_id_with_stdio(
                    id,
                    args,
                    line,
                    script_args,
                    &mut **guard,
                ),
                None => call_builtin_with_stdio(name, args, line, script_args, &mut **guard),
            }
        }
        StdioHandle::Local(stdio) => match resolved {
            Some(id) => levitas_stdlib::call_builtin_id_with_stdio(
                id,
                args,
                line,
                script_args,
                &mut **stdio,
            ),
            None => call_builtin_with_stdio(name, args, line, script_args, &mut **stdio),
        },
    }
}

fn host_err(line: usize, e: &HostError) -> RuntimeError {
    err_kind(line, e.kind(), e.message())
}

/// Arguments of a call after caller-side evaluation: positional values plus
/// keyword values kept in source order (SPEC §6.3).
pub(crate) struct EvaluatedArgs {
    pub(crate) positional: Vec<Value>,
    pub(crate) keywords: Vec<(String, Value)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootKind {
    Local,
    LocalUninitialized,
    Captured,
    CapturedUninitialized,
    Global,
    Imported,
    BuiltinOnly,
    Undefined,
}

fn uninitialized_error(line: usize, name: &str) -> RuntimeError {
    err_kind(line, "undefined", format!("local variable '{}' is used before assignment", name))
}

fn captured_mutation_error(line: usize, name: &str) -> RuntimeError {
    err_kind(line, "immutable", format!("cannot mutate captured binding '{}' (captured by value; use a cell)", name))
}

/// Borrowed view of a place segment for traversal: key
/// segments borrow the compiled name (proto `SegmentDesc` metadata)
/// instead of cloning it into a fresh segment or a temporary
/// `Value::Str` map key, so map dot access allocates no temporary key
/// name. Index segments borrow the already-resolved key value. The
/// borrowed key is never stored in the traversed value.
#[derive(Clone, Copy)]
pub(crate) enum SegRef<'a> {
    Index(&'a Value),
    Key(&'a str),
}

/// One isolate's interpreter state (SPEC 10.7).
///
/// Dropping an interpreter releases every still-tracked channel
/// wrapper's counted external reference exactly once and runs a
/// guarded sweep of its channel graph (see the `Drop` impl), so
/// abandoning an isolate cannot strand channel-graph counts.
/// Prefer an explicit `collect_channel_graph()` before drop when
/// the sweep report or wakeup timing matters; values retained by
/// the embedder after drop do not keep channels alive.
pub struct Interpreter {
    id: u64,
    loader: loader::ModuleLoader,
    script_args: Vec<String>,
    /// Configured host async-operation driver/reactor (SPEC 10.6
    /// embedding config): handed to pending `HostOp`s via
    /// `HostOpContext` by the executor bridge. `None` (the default)
    /// starts no threads and costs nothing for synchronous scripts
    /// (SPEC 13.3); operations needing a driver then fail clearly.
    host_async_driver: Option<Arc<dyn HostAsyncDriver>>,
    stdio: StdioHandle,
    /// Configured isolate thread spawner (SPEC 10.6/10.7 embedding
    /// intercept). `None` (the default) uses a dedicated OS thread
    /// per isolate, created lazily on spawn.
    isolate_spawner: Option<Arc<dyn isolates::IsolateSpawner>>,
    /// Thread-safe insertion queue for cross-thread wakeups into this
    /// isolate (isolate completions land here; SPEC 10.7). Fresh per
    /// isolate; no background thread drains it - the cooperative
    /// scheduler blocks on it only while waiting for external work.
    external_queue: Arc<isolates::ExternalWakeQueue>,
    /// Parent-isolate cancellation signal for a child isolate root
    /// (SPEC 10.7): set only on the child interpreter created by a
    /// spawn, applied to its root task tree at safepoints/slices.
    external_cancel: Option<Arc<isolates::CancelSignal>>,
    external_cancel_applied: bool,
    external_root_key: Option<usize>,
    callback_scope: Rc<CallbackScope>,
    next_callback_id: u64,
    collector: collector::Collector,
    // std.channel runtime (SPEC 10.7): opaque id labels for fresh
    // channels and the lazily initialized thread-safe wake sink for
    // channel-operation completions (initialized on first channel
    // wait, so channel-free scripts pay nothing). Functions crossing
    // channels carry their defining module's stable identity string
    // in the transfer snapshot (VmFunctionVal::module_identity), so
    // rebinding needs no per-spawn interpreter-id alias registry.
    next_channel_id: u64,
    channel_wakes: OnceLock<Arc<vm::ChannelWakeQueue>>,
    /// Persistent per-interpreter canonical record/enum declarations used by
    /// all transfer resolvers so repeated materializations share one Rc.
    pub(crate) nominal_types: Rc<RefCell<transfer::NominalTypeRegistry>>,
    /// Unique scope serial for declarations compiled by dynamic REPL/source
    /// units so same-line declarations in later batches never reuse IDs.
    pub(crate) next_dynamic_compile_serial: u64,
    /// Per-module-env compile generation: recompiling an entry/root/source
    /// module in the same interpreter gets a fresh declaration ID scope.
    pub(crate) module_compile_generations: HashMap<String, u64>,
    /// Immutable encoded core bytecode protos (73-op core ISA). Functions
    /// executing these protos store their index in `VmFunctionVal::proto_id`.
    /// Freed quarantined ranges are overwritten with an empty placeholder
    /// until a later compile unit reuses their slots.
    vm_core_protos: Vec<Rc<vm::bytecode::core::CoreProto>>,
    /// Active proto slots (excluding released placeholder slots).
    active_proto_count: usize,
    /// Disjoint free ranges in `vm_core_protos` available for reuse by later
    /// compile units. Sorted by start and merged.
    free_proto_ranges: Vec<std::ops::Range<usize>>,
    /// Quarantined failed-module checkpoints keyed by module slot id. The
    /// environment and proto/nominal state stay alive while escaped values
    /// reference that module slot, and are released once unreferenced.
    quarantined_modules: HashMap<usize, ModuleInitCheckpoint>,
    /// Exclusive upper bound of proto slots already handed to another
    /// interpreter/isolate through a shared-program snapshot. Slots below
    /// this floor stay immutable; ranges at/above it remain reclaimable and
    /// reusable (repeated failed imports stay bounded even after spawning).
    shared_proto_floor: std::cell::Cell<usize>,
    /// Per-proto cached eligibility for leaf-inline call execution
    /// (parallel to vm_core_protos; lazily filled: 0 unknown, 1 trivial
    /// return, 2 leaf inline, 3 not eligible).
    core_leaf_inline: Vec<u8>,
    /// Reusable local register window for leaf-inline call execution.
    leaf_regs: [Option<Value>; 16],
    /// Lazily interned shared closure names for core protos (parallel to
    /// `vm_core_protos`; entries are created on first closure creation so
    /// each closure only bumps an Rc refcount instead of allocating a name).
    core_closure_names: Vec<Option<Rc<str>>>,
    /// Cached per-type field-order indexes for record/enum construction,
    /// built once per type allocation and keyed by that allocation
    /// (weakly, so no type is kept alive by the cache).
    construct_index_cache: vm::ConstructIndexCache,
    /// Shared empty captures (always the Empty variant) reused as the
    /// reset value for recycled frames and capture-free frames/
    /// closures, so recycling never allocates a captures box.
    empty_captures: Captures,
    /// Cached immutable program snapshot shared read-only by every
    /// child isolate spawned from this program (SPEC 10.7). Rebuilt
    /// only when the compiled program table grows; child isolates
    /// still construct their local Proto wrappers/constants.
    shared_program_cache: Option<SharedProgramCache>,
    vm_frames: Vec<Box<vm::Frame>>,
    vm_frame_pool: Vec<Box<vm::Frame>>,
    /// Sum of `registers.capacity()` over the frames currently in
    /// `vm_frame_pool`; maintained on every pool push/pop so retention
    /// decisions are O(1).
    vm_frame_pool_register_slots: usize,
    /// Sum of retained Vec-buffer bytes (registers + bound_params +
    /// try_states capacities) over the pooled frames.
    vm_frame_pool_retained_bytes: usize,
    // Single-isolate task runtime (SPEC 6.7): every task handle this
    // interpreter creates registers one runtime here, keyed by the
    // TaskVal allocation address (identity is the allocation). The
    // runtime holds the handle Value, keeping the key address stable.
    tasks: HashMap<usize, Rc<RefCell<vm::TaskRuntime>>>,
    ready_queue: std::collections::VecDeque<usize>,
    /// Thread-safe wake insertion queue for pending host operations
    /// (SPEC 10.6): wakers fired from any thread push (task key,
    /// generation) here; the scheduler drains it into the FIFO ready
    /// queue and blocks on it when no task is ready.
    host_wakes: Arc<vm::HostWakeQueue>,
    next_host_op_generation: u64,
    current_task: Option<usize>,
    active_slice_base: Option<usize>,
    driving: bool,
    /// Fast cancellation safepoint gate (the single combined
    /// flag): true iff this isolate has an external cancellation
    /// signal installed (child isolates set it at install time) or any
    /// task has recorded a sticky cancellation request (every site
    /// that flips `pending_cancelled` on a registered task sets this).
    /// While false, no safepoint can deliver: `vm_check_safepoint` and
    /// its loop/call callers skip the task-map check entirely (the
    /// common no-cancellation path). Monotonic once true.
    safepoint_checks_active: bool,
    next_task_id: u64,
    /// Deterministic VM work counters; only compiled in with `vm-counters`.
    #[cfg(feature = "vm-counters")]
    exec_counters: vm::ExecCounters,
}

/// Cached immutable compiled-program snapshot shared read-only by every
/// child isolate spawned from this program (SPEC 10.7): core proto tables
/// are mirrored to plain-data `Send` forms and rebuilt on the child thread.
#[derive(Clone)]
pub(crate) struct SharedProgramCache {
    pub(crate) core_len: usize,
    pub(crate) active_proto_count: usize,
    pub(crate) core: Arc<Vec<vm::SharedCoreProto>>,
}

impl Default for Interpreter { fn default() -> Self { Self::new() } }

/// Isolate teardown for channel-graph accounting (SPEC 10.7):
/// release each still-tracked wrapper's one counted external
/// reference (untracking the whole registry first, so no
/// double-release is possible), then sweep the shared graph if
/// any channel reached zero. This is the backstop for embedders
/// that drop an interpreter without an explicit
/// `collect_channel_graph()`; explicit collection before drop
/// remains the preferred path (it reports what was swept and
/// keeps wakeups out of teardown). Soundness: releases lock one
/// channel state at a time and the sweep follows the core fixed
/// lock order, with only the initialized graph touched (a
/// channel-free interpreter never initializes one here). The
/// sweep is wrapped in `catch_unwind` so waker/user code woken
/// by it can never abort an in-progress unwind; counters are
/// already settled before the sweep runs.
impl Drop for Interpreter {
    fn drop(&mut self) {
        // Release every task-held charged channel reference (unstarted
        // lazy channel kinds, suspended channel waits) before the
        // collector's wrapper-release + graph sweep, so a channel whose
        // last external reference was a task-held charge is swept in
        // the same teardown sweep instead of being left registered.
        let mut channel_zero = false;
        for runtime in self.tasks.values() {
            if let Ok(mut t) = runtime.try_borrow_mut() {
                channel_zero |= t.release_all_channel_charges();
            }
        }
        self.collector.teardown(channel_zero);
    }
}

impl Interpreter {
    pub fn new() -> Self {
        Interpreter {
            id: next_interpreter_id(),
            loader: loader::ModuleLoader::new(),
            script_args: Vec::new(),
            host_async_driver: None,
            stdio: StdioHandle::process(),
            isolate_spawner: None,
            external_queue: Arc::new(isolates::ExternalWakeQueue::new()),
            external_cancel: None,
            external_cancel_applied: false,
            external_root_key: None,
            callback_scope: Rc::new(RefCell::new(HashMap::new())),
            next_callback_id: 1,
            collector: collector::Collector::new(),
            next_channel_id: 1,
            channel_wakes: OnceLock::new(),
            nominal_types: Rc::new(RefCell::new(transfer::NominalTypeRegistry::default())),
            next_dynamic_compile_serial: 0,
            module_compile_generations: HashMap::new(),
            vm_core_protos: Vec::new(),
            active_proto_count: 0,
            free_proto_ranges: Vec::new(),
            quarantined_modules: HashMap::new(),
            shared_proto_floor: std::cell::Cell::new(0),
            core_leaf_inline: Vec::new(),
            leaf_regs: [const { None }; 16],
            core_closure_names: Vec::new(),
            construct_index_cache: vm::ConstructIndexCache::new(),
            empty_captures: Captures::Empty,
            shared_program_cache: None,
            vm_frames: Vec::new(),
            vm_frame_pool: Vec::new(),
            vm_frame_pool_register_slots: 0,
            vm_frame_pool_retained_bytes: 0,
            tasks: HashMap::new(),
            ready_queue: std::collections::VecDeque::new(),
            host_wakes: vm::HostWakeQueue::new(),
            next_host_op_generation: 1,
            current_task: None,
            active_slice_base: None,
            driving: false,
            safepoint_checks_active: false,
            next_task_id: 1,
            #[cfg(feature = "vm-counters")]
            exec_counters: vm::ExecCounters::default(),
        }
    }
    pub fn set_script_args(&mut self, args: Vec<String>) { self.script_args = args; }

    /// Number of active compiled core proto units currently retained.
    /// Released placeholder slots in reused ranges are not counted.
    pub fn core_proto_count(&self) -> usize {
        self.active_proto_count
    }

    /// Number of canonical nominal record/enum declarations currently retained.
    pub fn nominal_type_count(&self) -> usize {
        self.nominal_types.borrow().len()
    }

    /// Deterministic VM execution counters (`vm-counters` feature).
    #[cfg(feature = "vm-counters")]
    pub fn vm_counters(&self) -> &vm::ExecCounters {
        &self.exec_counters
    }

    /// Reset the deterministic VM execution counters to zero.
    #[cfg(feature = "vm-counters")]
    pub fn reset_vm_counters(&mut self) {
        self.exec_counters.reset();
    }

    /// Install thread-shareable stdio (SPEC 10.7): child isolates
    /// inherit these same handles, serialized per call.
    pub fn set_stdio_send(&mut self, stdio: Box<dyn ScriptStdio + Send>) {
        self.stdio = StdioHandle::from_send(stdio);
    }

    pub(crate) fn set_stdio_shared_arc(&mut self, arc: Arc<std::sync::Mutex<Box<dyn ScriptStdio + Send>>>) {
        self.stdio = StdioHandle::Shared(arc);
    }

    /// Supply the host async-operation driver/reactor (SPEC 10.6
    /// embedding configuration). Storing the handle starts no threads
    /// or background work; the executor bridge hands it to pending
    /// `HostOp`s through `HostOpContext`.
    pub fn set_host_async_driver(&mut self, driver: Option<Arc<dyn HostAsyncDriver>>) {
        self.host_async_driver = driver;
    }

    pub fn host_async_driver(&self) -> Option<&Arc<dyn HostAsyncDriver>> {
        self.host_async_driver.as_ref()
    }

    pub fn has_host_async_driver(&self) -> bool {
        self.host_async_driver.is_some()
    }

    /// Intercept isolate creation (SPEC 10.6/10.7 embedding hook):
    /// supply a spawner to enforce resource limits, choose the OS
    /// thread policy, or reject creation with a `HostError` (which
    /// makes `std.isolate.spawn` fail atomically). `None` restores
    /// the default dedicated-thread spawner. Configuration only:
    /// no thread is created until a script actually spawns.
    pub fn set_isolate_spawner(&mut self, spawner: Option<Arc<dyn isolates::IsolateSpawner>>) {
        self.isolate_spawner = spawner;
    }

    pub fn isolate_spawner(&self) -> Option<&Arc<dyn isolates::IsolateSpawner>> {
        self.isolate_spawner.as_ref()
    }

    pub fn has_isolate_spawner(&self) -> bool {
        self.isolate_spawner.is_some()
    }

    /// Engine side of std.channel construction (SPEC 10.7): a fresh
    /// shared handle whose creating reference is the core's initial
    /// external reference (1); noted (uncharged) in the tracked
    /// wrapper registry so its death releases that one reference
    /// exactly once. The channel graph
    /// initializes lazily here, on first channel adoption.
    pub(crate) fn engine_channel_new(&mut self, capacity: usize) -> Value {
        let id = self.next_channel_id;
        self.next_channel_id += 1;
        let value = Value::channel_with_capacity(id, capacity);
        self.note_channel_value(&value);
        value
    }

    /// The thread-safe channel wake sink for this isolate,
    /// initialized on first use (first channel wait) so
    /// channel-free scripts never allocate it. Wakes also notify
    /// this isolate's ExternalWakeQueue (one blocked-wait
    /// discipline for channel/host/isolate wakes).
    pub(crate) fn channel_wakes_handle(&self) -> Arc<vm::ChannelWakeQueue> {
        self.channel_wakes
            .get_or_init(|| Arc::new(vm::ChannelWakeQueue::new(self.external_queue.clone())))
            .clone()
    }

    /// Freshly initialize each native module referenced by `snapshot` and
    /// collect its destination exports, preserving first-encounter node
    /// order for deterministic initialization and error ordering.
    pub(crate) fn snapshot_native_exports(
        &mut self,
        snapshot: &TransferSnapshot,
    ) -> Result<HashMap<String, HashMap<String, Value>>, HostError> {
        let mut native_seen: HashSet<String> = HashSet::new();
        let mut native_names: Vec<String> = Vec::new();
        for node in snapshot.nodes() {
            if let levitas_core::transfer::TransferNode::NativeFunction(identity) = node {
                if native_seen.insert(identity.module.clone()) {
                    native_names.push(identity.module.clone());
                }
            }
        }
        let mut native_exports: HashMap<String, HashMap<String, Value>> = HashMap::new();
        for name in &native_names {
            let id = self.ensure_native_module(name)?;
            native_exports.insert(
                name.clone(),
                self.loader.modules[id]
                    .export_entries()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            );
        }
        Ok(native_exports)
    }

    /// Find capture-free named functions in `snapshot` that resolve to an
    /// existing binding in this isolate's module environments.
    pub(crate) fn snapshot_env_bound(
        &self,
        snapshot: &TransferSnapshot,
        mut destination_module: impl FnMut(&levitas_core::transfer::VmFunctionIdentity) -> Option<usize>,
    ) -> HashMap<(usize, String, usize), Value> {
        let mut env_bound: HashMap<(usize, String, usize), Value> = HashMap::new();
        for node in snapshot.nodes() {
            let levitas_core::transfer::TransferNode::VmFunction { identity, captures } = node else {
                continue;
            };
            if !captures.is_empty() {
                continue;
            }
            let Some(name) = &identity.name else { continue };
            let Some(dest_module) = destination_module(identity) else { continue };
            if let Some(bound) = self.env_bound_function(dest_module, name, identity.proto_id) {
                env_bound.insert((dest_module, name.clone(), identity.proto_id), bound);
            }
        }
        env_bound
    }

    /// Build the materialize-side channel resolver for one
    /// received snapshot in this isolate: freshly initialize (once)
    /// each referenced native module, resolve each snapshot
    /// function identity's defining module by its stable module
    /// identity string, and reuse this isolate's existing
    /// record/enum declarations where they match (the same
    /// destination-environment discipline as isolate results).
    pub(crate) fn channel_materialize_resolver(
        &mut self,
        snapshot: &TransferSnapshot,
    ) -> Result<ChannelTransferResolver, HostError> {
        let mut identity_modules: HashMap<String, usize> = HashMap::new();
        for node in snapshot.nodes() {
            if let levitas_core::transfer::TransferNode::VmFunction { identity, .. } = node {
                if identity.source_interpreter_id != self.id {
                    if let Some(module_identity) = &identity.module_identity {
                        if let Some(dest_module) = self.resolve_module_identity(module_identity) {
                            identity_modules.insert(module_identity.clone(), dest_module);
                        }
                    }
                }
            }
        }
        let env_bound = self.snapshot_env_bound(snapshot, |identity| {
            if identity.source_interpreter_id == self.id {
                Some(identity.module_id)
            } else {
                identity
                    .module_identity
                    .as_ref()
                    .and_then(|module_identity| identity_modules.get(module_identity).copied())
            }
        });
        let native_exports = self.snapshot_native_exports(snapshot)?;
        Ok(ChannelTransferResolver {
            dest_interpreter_id: self.id,
            identity_modules,
            native_exports,
            nominal_types: Some(self.nominal_types.clone()),
            env_bound,
        })
    }

    /// The wake sink if initialized (scheduler drains must not
    /// initialize it for channel-free scripts).
    pub(crate) fn channel_wakes_if_initialized(&self) -> Option<Arc<vm::ChannelWakeQueue>> {
        self.channel_wakes.get().cloned()
    }

    fn register_cell_value(&mut self, value: &Value) {
        self.collector.register_cell_value(value);
    }

    /// Whether any non-internal (script-visible) task is registered.
    #[cfg(test)]
    fn has_user_tasks(&self) -> bool {
        self.tasks.values().any(|r| !r.try_borrow().map(|t| t.internal).unwrap_or(false))
    }

    /// The channel graph this isolate registers adopted channels in and
    /// sweeps at collection safepoints (SPEC 10.7).
    pub fn channel_graph(&self) -> Arc<ChannelGraph> {
        self.collector.channel_graph()
    }

    /// The channel graph if this isolate has initialized one, without
    /// initializing it.
    pub fn channel_graph_if_initialized(&self) -> Option<Arc<ChannelGraph>> {
        self.collector.channel_graph_if_initialized()
    }

    /// Share an existing channel graph with this isolate (SPEC 10.7).
    pub fn set_channel_graph(&mut self, graph: Arc<ChannelGraph>) {
        self.collector.set_channel_graph(graph)
    }

    /// Record one local channel wrapper without charging an external reference.
    pub fn note_channel_value(&mut self, value: &Value) {
        self.collector.note_channel_value(value)
    }

    /// Adopt one local channel wrapper into this isolate, charging one external reference.
    pub fn adopt_channel_value(&mut self, value: &Value) {
        self.collector.adopt_channel_value(value)
    }

    /// Number of distinct channels with at least one live wrapper in this isolate.
    pub fn live_channel_count(&mut self) -> usize {
        self.collector.live_channel_count()
    }

    /// Channel-graph safepoint (SPEC 10.7): prune plainly-dead wrappers and sweep.
    pub fn collect_channel_graph(&mut self) -> ChannelGraphSweepReport {
        self.collector.collect_channel_graph()
    }

    /// Evict an internal root task whose handle never escaped to script
    /// (external sync-call wrapper, await wrapper, module-init root). Its
    /// runtime is reclaimed immediately after the drive instead of leaking
    /// until a collector sweep that internal registrations never arm.
    pub(in crate::interpreter) fn vm_evict_internal_root(&mut self, key: usize) {
        let mut channel_zero = false;
        if let Some(runtime) = self.tasks.remove(&key) {
            channel_zero = clear_task_runtime(&runtime, &self.host_async_driver);
        }
        self.collector.incomplete_owned_children.remove(&key);
        if channel_zero {
            self.collect_channel_graph();
        }
    }

    /// Run `f` with the collector and the borrowed task/scheduler world.
    fn with_sweep_world<R>(
        &mut self,
        f: impl FnOnce(&mut collector::Collector, &mut collector::SweepWorld<'_>) -> R,
    ) -> R {
        let Interpreter { collector, tasks, ready_queue, current_task, host_async_driver, .. } = self;
        let mut world = collector::SweepWorld {
            tasks,
            ready_queue,
            current_task: *current_task,
            host_async_driver,
        };
        f(collector, &mut world)
    }

    /// Deep variant used for values crossing the native boundary.
    fn scan_values_deep(&mut self, roots: &[&Value], adopt: bool, note: bool) {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut stack: Vec<Value> = Vec::new();
        let mut found_tasks: Vec<Value> = Vec::new();
        for root in roots {
            self.collector.register_values_deep_inner(root, adopt, note, &mut seen, &mut stack, &mut found_tasks);
        }
        for task in &found_tasks {
            self.ensure_task_registered(task);
        }
    }

    fn register_cells_deep(&mut self, value: &Value) {
        self.scan_values_deep(&[value], false, false);
    }

    /// Charged deep adoption of every root of one materialization.
    pub(crate) fn adopt_values_deep_roots(&mut self, roots: &[&Value]) {
        self.scan_values_deep(roots, true, true);
    }

    /// Forced deep noting for values materialized from a snapshot.
    pub(crate) fn note_values_deep(&mut self, value: &Value) {
        self.scan_values_deep(&[value], false, true);
    }

    /// Number of still-live registered cells.
    pub fn live_cell_count(&mut self) -> usize {
        self.collector.live_cell_count()
    }

    /// How many full scoped collector sweeps have actually run.
    pub fn scoped_sweep_count(&self) -> u64 {
        self.collector.scoped_sweep_count()
    }

    /// How many nursery sweeps have run.
    pub fn nursery_sweep_count(&self) -> u64 {
        self.collector.nursery_sweep_count()
    }

    /// Deterministic total of graph nodes ever inserted into the scoped collector.
    pub fn scoped_collector_nodes_visited(&self) -> u64 {
        self.collector.scoped_collector_nodes_visited()
    }

    /// Deterministic total of values popped by deep boundary scans.
    pub fn deep_registration_nodes_visited(&self) -> u64 {
        self.collector.deep_registration_nodes_visited()
    }

    /// How many garbage-task evictable checks nursery sweeps ran.
    pub fn nursery_evictable_evaluations(&self) -> u64 {
        self.collector.nursery_evictable_evaluations()
    }

    /// Deterministic work units spent inside nursery_task_evictable checks.
    pub fn nursery_evictable_owner_steps(&self) -> u64 {
        self.collector.nursery_evictable_owner_steps()
    }

    /// Number of tasks whose runtime is still registered.
    pub fn live_task_count(&mut self) -> usize {
        self.with_sweep_world(|collector, world| collector.live_task_count(world))
    }

    fn maybe_collect_scoped_cycles(&mut self) {
        self.with_sweep_world(|collector, world| collector.maybe_collect_scoped_cycles(world));
    }

    /// Collection safepoint (SPEC 10.7).
    pub(crate) fn scoped_cycle_safepoint(&mut self) {
        self.with_sweep_world(|collector, world| collector.scoped_cycle_safepoint(world));
    }

    /// Safepoint hook after host/native operation returns.
    pub(crate) fn host_return_safepoint(&mut self) {
        self.with_sweep_world(|collector, world| collector.host_return_safepoint(world));
    }

    /// Unified scoped sweep: returns cells + user tasks reclaimed.
    pub fn collect_scoped_cycles(&mut self) -> usize {
        self.with_sweep_world(|collector, world| collector.collect_scoped_cycles(world))
    }

    pub fn set_project_root(&mut self, root: PathBuf) {
        self.loader.set_project_root(root)
    }

    pub fn set_project_root_override(&mut self, root: Option<PathBuf>) {
        self.loader.set_project_root_override(root)
    }

    pub fn project_root(&self) -> &Path {
        self.loader.project_root()
    }

    /// Enable or disable dynamic native plugin loading (SPEC 10.8).
    /// Disabled by default for embedded interpreters.
    pub fn set_dynamic_plugin_loading(&mut self, enabled: bool) {
        self.loader.set_dynamic_plugin_loading(enabled);
    }

    pub fn dynamic_plugin_loading(&self) -> bool {
        self.loader.dynamic_plugins
    }

    /// Replace the ordered plugin search directories. Relative entries
    /// resolve against the interpreter's project root.
    pub fn set_plugin_search_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.loader.set_plugin_search_dirs(dirs);
    }

    pub fn add_plugin_search_dir(&mut self, dir: PathBuf) {
        self.loader.add_plugin_search_dir(dir);
    }

    pub fn plugin_search_dirs(&self) -> &[PathBuf] {
        &self.loader.plugin_search_dirs
    }

    /// This interpreter's unique identity. Values materialized for this
    /// interpreter (native functions, callbacks) are bound to it.
    pub fn interpreter_id(&self) -> u64 { self.id }

    /// Replace the standard I/O handles used by 'print', 'input', and
    /// standard-library I/O (SPEC 10.6). The default is the process
    /// stdin/stdout.
    pub fn set_stdio(&mut self, stdio: Box<dyn ScriptStdio>) {
        self.stdio = StdioHandle::Local(stdio);
    }

    /// Register a native module descriptor (SPEC 10.2/10.6).
    pub fn register_native_module(&mut self, module: NativeModule) -> Result<(), String> {
        self.loader.register_native_module(module)
    }

    fn resolve_module_identity(&self, identity: &str) -> Option<usize> {
        self.loader.resolve_module_identity(identity)
    }

    fn env_bound_function(&self, module_id: usize, name: &str, proto_id: usize) -> Option<Value> {
        self.loader.env_bound_function(module_id, name, proto_id)
    }

    /// Register a bundled native-module descriptor under the reserved std namespace.
    pub fn register_bundled_module(&mut self, module: NativeModule) -> Result<(), String> {
        self.loader.register_bundled_module(module)
    }

    /// Register every bundled native module descriptor.
    pub fn register_bundled_modules(&mut self) -> Result<(), String> {
        self.loader.register_bundled_modules()
    }

    fn module_export_value(&self, mv: &ModuleVal, name: &str, line: usize) -> IResult<Value> {
        self.loader.module_export_value(mv, name, line, self.id)
    }

    fn module_export_slot(&self, mv: &ModuleVal, slot: u32, name: &str, line: usize) -> IResult<Value> {
        self.loader.module_export_slot(mv, slot, name, line, self.id)
    }

    fn namespace_value(&self, module_id: usize) -> Value {
        self.loader.namespace_value(module_id, self.id)
    }

    fn freeze_exports(&mut self, module_id: usize) -> IResult<()> {
        match self.loader.freeze_exports(module_id) {
            Ok(()) => Ok(()),
            Err(err) => {
                let display = self.loader.modules[module_id].display.clone();
                Err(err_kind(0, "value", format!("module '{}': {}", display, err)))
            }
        }
    }

    fn bind_import_decl(&mut self, importer_id: usize, decl: &ImportDeclInfo) -> IResult<()> {
        self.loader.bind_import_decl(importer_id, decl, self.id)
    }

    fn module_identity_matches_failed(
        &self,
        interpreter_id: u64,
        module_id: usize,
        module_identity: Option<&str>,
        failed_id: usize,
        failed_identity: &str,
    ) -> bool {
        if interpreter_id == self.id {
            // Same-interpreter values carry an exact local module slot.
            // Never fall back to the canonical identity here: an escaped
            // function from an older quarantined incarnation has the same
            // canonical identity as the retried failing module.
            return module_id == failed_id;
        }
        if module_identity != Some(failed_identity) {
            return false;
        }
        // A genuinely foreign identity only resolves by module identity.
        // Do not attribute it when its numeric module id names a different
        // local quarantined incarnation.
        if module_id != failed_id
            && module_id < self.loader.modules.len()
            && self.quarantined_modules.contains_key(&module_id)
        {
            return false;
        }
        true
    }

    fn frame_references_failed_module(
        &self,
        frame: &vm::Frame,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        if frame.module_id == failed_id {
            return true;
        }
        for value in frame.registers.iter().flatten() {
            if self.value_references_failed_module(value, failed_id, failed_identity, visited) {
                return true;
            }
        }
        for value in frame.captures.iter().flatten() {
            if self.value_references_failed_module(value, failed_id, failed_identity, visited) {
                return true;
            }
        }
        for state in &frame.try_states {
            if let Some(value) = &state.value {
                if self.value_references_failed_module(value, failed_id, failed_identity, visited) {
                    return true;
                }
            }
        }
        if let Some(value) = &frame.caught_error {
            if self.value_references_failed_module(value, failed_id, failed_identity, visited) {
                return true;
            }
        }
        false
    }

    fn wait_outcome_references_failed_module(
        &self,
        outcome: &levitas_core::channel::WaitOutcome,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        match outcome {
            levitas_core::channel::WaitOutcome::Received { snapshot, .. } => self
                .snapshot_references_failed_module(
                    snapshot,
                    failed_id,
                    failed_identity,
                    visited,
                ),
            _ => false,
        }
    }

    fn task_runtime_references_failed_module(
        &self,
        runtime: &vm::TaskRuntime,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        use vm::TaskKind;
        let kind_hit = match &runtime.kind {
            TaskKind::VmFrame(frame) => {
                self.frame_references_failed_module(frame, failed_id, failed_identity, visited)
            }
            TaskKind::Invoke { callable, args } => {
                self.value_references_failed_module(callable, failed_id, failed_identity, visited)
                    || args.iter().any(|arg| {
                        self.value_references_failed_module(
                            arg,
                            failed_id,
                            failed_identity,
                            visited,
                        )
                    })
            }
            TaskKind::AwaitTask(value) => {
                self.value_references_failed_module(value, failed_id, failed_identity, visited)
            }
            TaskKind::HostOp(start) => match start {
                vm::HostOpStart::Native { args, .. } => args.iter().any(|arg| {
                    self.value_references_failed_module(arg, failed_id, failed_identity, visited)
                }),
                vm::HostOpStart::HostMethod { receiver, args, .. } => {
                    self.value_references_failed_module(
                        receiver,
                        failed_id,
                        failed_identity,
                        visited,
                    ) || args.iter().any(|arg| {
                        self.value_references_failed_module(
                            arg,
                            failed_id,
                            failed_identity,
                            visited,
                        )
                    })
                }
            },
            TaskKind::ChannelSend { channel, value, .. } => {
                self.value_references_failed_module(value, failed_id, failed_identity, visited)
                    || self.channel_shared_references_failed_module(
                        channel.shared(),
                        failed_id,
                        failed_identity,
                        visited,
                    )
            }
            TaskKind::ChannelReceive { channel, .. } => self
                .channel_shared_references_failed_module(
                    channel.shared(),
                    failed_id,
                    failed_identity,
                    visited,
                ),
            TaskKind::ModuleInit
            | TaskKind::YieldNow
            | TaskKind::Orphan
            | TaskKind::External => false,
        };
        if kind_hit {
            return true;
        }
        for frame in &runtime.frames {
            if self.frame_references_failed_module(frame, failed_id, failed_identity, visited) {
                return true;
            }
        }
        if let Some(init) = &runtime.init {
            if self.value_references_failed_module(
                &init.result,
                failed_id,
                failed_identity,
                visited,
            ) {
                return true;
            }
        }
        if let Some(pending) = &runtime.pending_await {
            if let Some(Ok(value)) = &pending.delivery {
                if self.value_references_failed_module(
                    value,
                    failed_id,
                    failed_identity,
                    visited,
                ) {
                    return true;
                }
            }
            if self.task_key_references_failed_module(
                pending.target,
                failed_id,
                failed_identity,
                visited,
            ) {
                return true;
            }
        }
        if let Some(wait) = &runtime.channel_wait {
            if self.channel_shared_references_failed_module(
                wait.channel.shared(),
                failed_id,
                failed_identity,
                visited,
            ) {
                return true;
            }
            if let Some(snapshot) = wait.token.pending_received_snapshot() {
                if self.snapshot_references_failed_module(
                    &snapshot,
                    failed_id,
                    failed_identity,
                    visited,
                ) {
                    return true;
                }
            }
        }
        if let Some(outcome) = &runtime.channel_delivery {
            if self.wait_outcome_references_failed_module(
                outcome,
                failed_id,
                failed_identity,
                visited,
            ) {
                return true;
            }
        }
        if let Some(host_op) = &runtime.host_op {
            for value in &host_op.captured_values {
                if self.value_references_failed_module(
                    value,
                    failed_id,
                    failed_identity,
                    visited,
                ) {
                    return true;
                }
            }
        }
        if let Some(Ok(value)) = &runtime.outcome {
            if self.value_references_failed_module(value, failed_id, failed_identity, visited) {
                return true;
            }
        }
        if let Some(Ok(value)) = &runtime.body_outcome {
            if self.value_references_failed_module(value, failed_id, failed_identity, visited) {
                return true;
            }
        }
        false
    }

    fn task_key_references_failed_module(
        &self,
        key: usize,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        if key == 0 || !visited.insert((7, key)) {
            return false;
        }
        let Some(runtime) = self.vm_task_runtime_opt(key) else {
            return false;
        };
        let Ok(runtime) = runtime.try_borrow() else {
            return false;
        };
        self.task_runtime_references_failed_module(
            &runtime,
            failed_id,
            failed_identity,
            visited,
        )
    }

    fn snapshot_references_failed_module(
        &self,
        snapshot: &TransferSnapshot,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        for node in snapshot.nodes() {
            match node {
                TransferNode::VmFunction { identity, .. } => {
                    if self.module_identity_matches_failed(
                        identity.source_interpreter_id,
                        identity.module_id,
                        identity.module_identity.as_deref(),
                        failed_id,
                        failed_identity,
                    ) {
                        return true;
                    }
                }
                TransferNode::Channel(shared) => {
                    if self.channel_shared_references_failed_module(
                        shared,
                        failed_id,
                        failed_identity,
                        visited,
                    ) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn channel_shared_references_failed_module(
        &self,
        shared: &Arc<levitas_core::value::ChannelShared>,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        if !visited.insert((8, Arc::as_ptr(shared) as usize)) {
            return false;
        }
        shared.queued_snapshots().iter().any(|snapshot| {
            self.snapshot_references_failed_module(
                snapshot,
                failed_id,
                failed_identity,
                visited,
            )
        })
    }

    fn value_references_failed_module(
        &self,
        value: &Value,
        failed_id: usize,
        failed_identity: &str,
        visited: &mut HashSet<(u8, usize)>,
    ) -> bool {
        match value {
            Value::VmFunction(func) => {
                if self.module_identity_matches_failed(
                    func.interpreter_id,
                    func.module_id,
                    func.module_identity.as_deref(),
                    failed_id,
                    failed_identity,
                ) {
                    return true;
                }
                let key = (0u8, Rc::as_ptr(func) as usize);
                if !visited.insert(key) {
                    return false;
                }
                func.captures.iter().flatten().any(|capture| {
                    self.value_references_failed_module(
                        capture,
                        failed_id,
                        failed_identity,
                        visited,
                    )
                })
            }
            Value::Module(module) => {
                module.interpreter_id == self.id && module.id == failed_id
            }
            Value::List(list) => {
                let key = (1u8, Rc::as_ptr(list) as usize);
                if !visited.insert(key) {
                    return false;
                }
                list.iter().any(|item| {
                    self.value_references_failed_module(item, failed_id, failed_identity, visited)
                })
            }
            Value::Map(map) => {
                let key = (2u8, Rc::as_ptr(map) as usize);
                if !visited.insert(key) {
                    return false;
                }
                map.pairs().iter().any(|(key_value, value)| {
                    self.value_references_failed_module(
                        key_value,
                        failed_id,
                        failed_identity,
                        visited,
                    ) || self.value_references_failed_module(
                        value,
                        failed_id,
                        failed_identity,
                        visited,
                    )
                })
            }
            Value::Record(record) => {
                let key = (3u8, Rc::as_ptr(record) as usize);
                if !visited.insert(key) {
                    return false;
                }
                record.fields.iter().any(|field| {
                    self.value_references_failed_module(field, failed_id, failed_identity, visited)
                })
            }
            Value::EnumValue(enum_value) => {
                let key = (4u8, Rc::as_ptr(enum_value) as usize);
                if !visited.insert(key) {
                    return false;
                }
                enum_value.iter_fields().any(|(_, field)| {
                    self.value_references_failed_module(field, failed_id, failed_identity, visited)
                })
            }
            Value::Cell(cell) => {
                let key = (5u8, Rc::as_ptr(cell) as usize);
                if !visited.insert(key) {
                    return false;
                }
                let inner = cell.get();
                self.value_references_failed_module(&inner, failed_id, failed_identity, visited)
            }
            Value::Channel(channel) => self.channel_shared_references_failed_module(
                channel.shared(),
                failed_id,
                failed_identity,
                visited,
            ),
            Value::Task(task) => {
                let key = Rc::as_ptr(task) as usize;
                self.task_key_references_failed_module(
                    key,
                    failed_id,
                    failed_identity,
                    visited,
                )
            }
            Value::None
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Str(_)
            | Value::Bytes(_)
            | Value::NativeFunction(_)
            | Value::Host(_)
            | Value::Builtin(_)
            | Value::BuiltinRef(_)
            | Value::EnumType(_)
            | Value::RecordType(_)
            | Value::HostType(_)
            | Value::Error(_) => false,
        }
    }

    fn external_state_references_failed_module(
        &self,
        skip_module_id: usize,
        failed_id: usize,
        failed_identity: &str,
    ) -> bool {
        let mut visited = HashSet::new();
        for (id, env) in self.loader.modules.iter().enumerate() {
            if id == skip_module_id || env.identity.is_empty() {
                continue;
            }
            for value in env.global_slots.iter().flatten() {
                if self.value_references_failed_module(
                    value,
                    failed_id,
                    failed_identity,
                    &mut visited,
                ) {
                    return true;
                }
            }
            for value in env.import_slots.iter().flatten() {
                if self.value_references_failed_module(
                    value,
                    failed_id,
                    failed_identity,
                    &mut visited,
                ) {
                    return true;
                }
            }
            for value in &env.export_slots {
                if self.value_references_failed_module(
                    value,
                    failed_id,
                    failed_identity,
                    &mut visited,
                ) {
                    return true;
                }
            }
        }
        levitas_core::host::drain_pending_callback_removals();
        let callbacks: Vec<Value> = self
            .callback_scope
            .try_borrow()
            .map(|scope| scope.values().cloned().collect())
            .unwrap_or_default();
        for value in &callbacks {
            if self.value_references_failed_module(
                value,
                failed_id,
                failed_identity,
                &mut visited,
            ) {
                return true;
            }
        }
        // A channel receiver may have completed its wait and been removed
        // from the channel's waiter queue, with the received snapshot now
        // parked only in its task's wait token/delivery slot. Scan those
        // internal pending payloads even when the task handle is not itself
        // stored in a module environment.
        for runtime in self.tasks.values() {
            let Ok(runtime) = runtime.try_borrow() else {
                continue;
            };
            if let Some(wait) = &runtime.channel_wait {
                if let Some(snapshot) = wait.token.pending_received_snapshot() {
                    if self.snapshot_references_failed_module(
                        &snapshot,
                        failed_id,
                        failed_identity,
                        &mut visited,
                    ) {
                        return true;
                    }
                }
            }
            if let Some(outcome) = &runtime.channel_delivery {
                if self.wait_outcome_references_failed_module(
                    outcome,
                    failed_id,
                    failed_identity,
                    &mut visited,
                ) {
                    return true;
                }
            }
            if let Some(host_op) = &runtime.host_op {
                for value in &host_op.captured_values {
                    if self.value_references_failed_module(
                        value,
                        failed_id,
                        failed_identity,
                        &mut visited,
                    ) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn module_env_has_escaped_values(&self, failed_id: usize) -> bool {
        let Some(identity) = self
            .loader
            .modules
            .get(failed_id)
            .map(|env| env.identity.clone())
        else {
            return false;
        };
        if identity.is_empty() {
            return false;
        }
        self.external_state_references_failed_module(failed_id, failed_id, &identity)
    }

    fn release_quarantined_module(&mut self, id: usize) {
        let floor = self.shared_proto_floor.get();
        if let Some(checkpoint) = self.quarantined_modules.get(&id) {
            if checkpoint.proto_len > 0 && checkpoint.proto_base < floor {
                return;
            }
        }
        let checkpoint = self.quarantined_modules.remove(&id);
        let keep_tail_free = self.quarantined_modules.values().any(|checkpoint| {
            !(checkpoint.proto_len > 0 && checkpoint.proto_base < floor)
        });
        if let Some(checkpoint) = checkpoint {
            self.release_quarantined_compile_state(&checkpoint, keep_tail_free);
        }
        if let Some(env) = self.loader.modules.get_mut(id) {
            env.quarantined = false;
            env.body_started = false;
            env.init_checkpoint = None;
        }
        self.loader.release_module_env_slot(id);
    }

    fn reclaim_unreachable_quarantined_modules(&mut self) {
        if self.quarantined_modules.is_empty() {
            return;
        }
        loop {
            let candidates: Vec<(usize, String)> = self
                .quarantined_modules
                .keys()
                .copied()
                .map(|id| {
                    let identity = self
                        .loader
                        .modules
                        .get(id)
                        .map(|env| env.identity.to_string())
                        .unwrap_or_default();
                    (id, identity)
                })
                .collect();
            let mut released = false;
            let floor = self.shared_proto_floor.get();
            for (id, identity) in candidates {
                if let Some(checkpoint) = self.quarantined_modules.get(&id) {
                    if checkpoint.proto_len > 0 && checkpoint.proto_base < floor {
                        // Frozen below the immutable shared-program floor:
                        // keep env, nominal declarations, and protos alive.
                        continue;
                    }
                }
                if identity.is_empty()
                    || !self.external_state_references_failed_module(id, id, &identity)
                {
                    self.release_quarantined_module(id);
                    released = true;
                }
            }
            if !released {
                break;
            }
        }
    }

    fn evict_uninitialized_from_module_cache(&mut self, candidate_ids: &[usize]) {
        let targets: Vec<usize> = candidate_ids
            .iter()
            .copied()
            .filter_map(|id| {
                if id == 0 {
                    return None;
                }
                let env = self.loader.modules.get(id)?;
                (!env.initialized && !env.quarantined).then_some(id)
            })
            .collect();
        for id in targets {
            let (body_started, checkpoint) = {
                let env = &self.loader.modules[id];
                (env.body_started, env.init_checkpoint.clone())
            };
            let frozen_below_floor = checkpoint
                .as_ref()
                .is_some_and(|checkpoint| self.checkpoint_is_frozen_below_shared_floor(checkpoint));
            if frozen_below_floor {
                if let Some(checkpoint) = checkpoint {
                    self.quarantined_modules.insert(id, checkpoint);
                    if let Some(env) = self.loader.modules.get_mut(id) {
                        env.quarantined = true;
                        env.body_started = false;
                        env.init_checkpoint = None;
                    }
                }
                continue;
            }
            if body_started && self.module_env_has_escaped_values(id) {
                if let Some(checkpoint) = checkpoint {
                    self.quarantined_modules.insert(id, checkpoint);
                    if let Some(env) = self.loader.modules.get_mut(id) {
                        env.quarantined = true;
                        env.body_started = false;
                        env.init_checkpoint = None;
                    }
                }
                continue;
            }
            if let Some(checkpoint) = checkpoint {
                self.rollback_module_compile(id, &checkpoint);
            }
            if let Some(env) = self.loader.modules.get_mut(id) {
                env.body_started = false;
                env.quarantined = false;
                env.init_checkpoint = None;
            }
        }
        self.loader.evict_uninitialized_from_module_cache(candidate_ids);
        self.reclaim_unreachable_quarantined_modules();
        if !self.quarantined_modules.is_empty() {
            self.loader.ensure_free_module_env_slot();
            self.ensure_quarantine_proto_headroom();
        }
    }

    // Mutating-method classification lives on the interned MethodId:
    // id.is_receiver_mutating(receiver) is the receiver-dependent table
    // and id.flags() carries the receiver-independent MUTATING_NAME
    // set, so the VM never re-matches method name strings per call.

}

#[cfg(test)]
mod tests;
