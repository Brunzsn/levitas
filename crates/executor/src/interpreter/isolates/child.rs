//! Child-isolate configuration, native descriptors, spawned child execution,
//! and return-result materialization.

use super::*;
use std::cell::RefCell;
use crate::interpreter::transfer::{
    named_module_binding, native_export_or_missing, vm_function_value, NominalTypeRegistry,
};
use crate::interpreter::SharedProgramCache;

/// Thread-shareable form of a `NativeModule` descriptor: function
/// exports are fn pointers, host descriptors are `Arc`s, init hooks
/// are fn pointers, and constant exports travel as transfer
/// snapshots (materialized fresh in the child).
pub(crate) enum SharedNativeExport {
    Function {
        name: String,
        arity: Arity,
        params: Vec<String>,
        sig: Option<levitas_core::host::NativeCallableSig>,
        func: NativeFn,
    },
    AsyncFunction {
        name: String,
        arity: Arity,
        params: Vec<String>,
        sig: Option<levitas_core::host::NativeCallableSig>,
        func: AsyncNativeFn,
    },
    Constant {
        name: String,
        ty: Option<levitas_core::host::NativeType>,
        snapshot: Result<TransferSnapshot, (String, String)>,
    },
}

pub(crate) struct SharedNativeDescriptor {
    name: String,
    exports: Vec<SharedNativeExport>,
    host_types: Vec<Arc<HostDescriptor>>,
    init: Option<NativeInitFn>,
}

impl SharedNativeDescriptor {
    fn from_native(module: &NativeModule) -> Self {
        let exports = module
            .exports()
            .iter()
            .map(|export| match export {
                NativeExport::Function { name, arity, params, sig, func } => SharedNativeExport::Function {
                    name: name.clone(),
                    arity: *arity,
                    params: params.clone(),
                    sig: sig.clone(),
                    func: *func,
                },
                NativeExport::AsyncFunction { name, arity, params, sig, func } => SharedNativeExport::AsyncFunction {
                    name: name.clone(),
                    arity: *arity,
                    params: params.clone(),
                    sig: sig.clone(),
                    func: *func,
                },
                NativeExport::Constant { name, value, ty } => SharedNativeExport::Constant {
                    name: name.clone(),
                    ty: ty.clone(),
                    snapshot: TransferSnapshot::from_value(value)
                        .map_err(|e| (e.kind().to_string(), e.message().to_string())),
                },
            })
            .collect();
        SharedNativeDescriptor {
            name: module.name().to_string(),
            exports,
            host_types: module.host_types().iter().map(|d| Arc::new((**d).clone())).collect(),
            init: module.init_hook(),
        }
    }

    fn into_native_module(self) -> Result<NativeModule, HostError> {
        let mut module = NativeModule::new(self.name);
        for descriptor in &self.host_types {
            let descriptor = Rc::new((**descriptor).clone());
            // Preserve the descriptor kind across isolates: built-in
            // type-name-only descriptors stay module-less, while nominal
            // module host types keep their defining module identity.
            module = if descriptor.module().is_some() {
                module.host_type(descriptor)
            } else {
                module.host_type_builtin(descriptor)
            };
        }
        if let Some(hook) = self.init {
            return Ok(module.init(hook));
        }
        for export in self.exports {
            module = match export {
                SharedNativeExport::Function { name, arity, params, sig, func } => match sig {
                    Some(sig) => module.function_typed_with_params(name, arity, params, sig, func),
                    None => module.function_with_params(name, arity, params, func),
                },
                SharedNativeExport::AsyncFunction { name, arity, params, sig, func } => match sig {
                    Some(sig) => module.async_function_typed_with_params(name, arity, params, sig, func),
                    None => module.async_function_with_params(name, arity, params, func),
                },
                SharedNativeExport::Constant { name, ty, snapshot } => {
                    let snapshot = snapshot.map_err(|(kind, message)| HostError::new(kind, message))?;
                    let value = snapshot.materialize_default()?;
                    match ty {
                        Some(ty) => module.constant_typed(name, ty, value),
                        None => module.constant(name, value),
                    }
                }
            };
        }
        Ok(module)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_core::host::{HostType, NativeModule};

    #[test]
    fn shared_native_descriptor_preserves_builtin_host_type_identity() {
        let builtin = HostType::<u8>::new("process").build().expect("builtin descriptor");
        let nominal = HostType::<u8>::new("handle").build().expect("nominal descriptor");
        let module = NativeModule::new("myapp.mixed")
            .host_type_builtin(builtin)
            .host_type(nominal);
        let rebuilt = SharedNativeDescriptor::from_native(&module)
            .into_native_module()
            .expect("rebuild native module");
        assert_eq!(
            rebuilt.host_types()[0].module(),
            None,
            "built-in descriptor must remain module-less in child isolates"
        );
        assert_eq!(
            rebuilt.host_types()[1].module(),
            Some("myapp.mixed"),
            "nominal host type must keep its defining module identity"
        );
        rebuilt.validate().expect("rebuilt module validates");
    }
}

/// Parent configuration inherited by a child isolate (SPEC 10.7):
/// bundled/native descriptors, script args, stdio, project root, and
/// the host async driver. All per-isolate mutable state stays fresh.
pub(crate) struct IsolateChildConfig {
    script_args: Vec<String>,
    project_root: PathBuf,
    project_root_override: Option<PathBuf>,
    native_modules: Vec<SharedNativeDescriptor>,
    dynamic_plugins: bool,
    plugin_search_dirs: Vec<PathBuf>,
    plugin_native_artifacts: Vec<(String, String, String, String)>,
    host_async_driver: Option<Arc<dyn HostAsyncDriver>>,
    stdio: Option<Arc<std::sync::Mutex<Box<dyn levitas_core::host::ScriptStdio + Send>>>>,
    isolate_spawner: Option<Arc<dyn IsolateSpawner>>,
    /// The parent's thread-safe channel graph (SPEC 10.7): child
    /// isolates register adopted channels in the same registry so
    /// cross-isolate channel cycles mark/sweep against one graph
    /// no matter which isolate releases the last external reference.
    channel_graph: Arc<ChannelGraph>,
}


impl Interpreter {
    pub(crate) fn build_child_config(&self, native_names: &[String]) -> IsolateChildConfig {
        IsolateChildConfig {
            script_args: self.script_args.clone(),
            project_root: self.loader.project_root.clone(),
            project_root_override: self.loader.project_root_override.clone(),
            native_modules: native_names
                .iter()
                .filter_map(|name| self.loader.native_modules.get(name))
                .map(SharedNativeDescriptor::from_native)
                .collect(),
            dynamic_plugins: self.loader.dynamic_plugins,
            plugin_search_dirs: self.loader.plugin_search_dirs.clone(),
            plugin_native_artifacts: self
                .loader
                .plugin_native_artifacts
                .values()
                .map(|(path, descriptor, identity, display)| {
                    (
                        path.display().to_string(),
                        descriptor.clone(),
                        identity.clone(),
                        display.clone(),
                    )
                })
                .collect(),
            host_async_driver: self.host_async_driver.clone(),
            stdio: self.stdio.shared_arc(),
            isolate_spawner: self.isolate_spawner.clone(),
            channel_graph: self.channel_graph(),
        }
    }

    pub(crate) fn configure_child(config: IsolateChildConfig, dest: &mut Interpreter) -> Result<(), HostError> {
        dest.set_script_args(config.script_args);
        if let Some(root) = &config.project_root_override {
            dest.set_project_root(root.clone());
        } else {
            dest.set_project_root(config.project_root.clone());
        }
        match config.stdio {
            Some(arc) => dest.set_stdio_shared_arc(arc),
            // Spawn validates that the parent stdio is thread-shareable
            // before creating the child; this fallback is unreachable for
            // normal spawns and only guards custom in-process configuration.
            None => dest.stdio = StdioHandle::process(),
        }
        dest.set_dynamic_plugin_loading(config.dynamic_plugins);
        dest.set_plugin_search_dirs(config.plugin_search_dirs);
        for (path, descriptor, identity, display) in config.plugin_native_artifacts {
            dest.loader.plugin_native_artifacts.insert(
                display.clone(),
                (PathBuf::from(path), descriptor, identity, display),
            );
        }
        dest.set_host_async_driver(config.host_async_driver);
        dest.set_isolate_spawner(config.isolate_spawner);
        dest.set_channel_graph(config.channel_graph);
        for shared in config.native_modules {
            let module = shared.into_native_module()?;
            // Constant exports were freshly materialized from the
            // parent's transfer snapshots: each channel wrapper is a
            // new local handle sharing the parent's core, but snapshot
            // materialization never charges an external reference.
            // Adopt them deeply NOW, while the wrapper is still
            // untracked: lazy module installation notes exports
            // without charging, and first tracking wins, so charging
            // later would be ignored. Without this charge the child's
            // teardown release would steal the parent's creation
            // reference and sweep a live parent channel.
            let constants: Vec<Value> = module
                .exports()
                .iter()
                .filter_map(|export| match export {
                    NativeExport::Constant { value, .. } => Some(value.clone()),
                    _ => None,
                })
                .collect();
            if module.name().starts_with("std.") {
                dest.register_bundled_module(module).map_err(HostError::host)?;
            } else {
                dest.register_native_module(module).map_err(HostError::host)?;
            }
            if !constants.is_empty() {
                let roots: Vec<&Value> = constants.iter().collect();
                dest.adopt_values_deep_roots(&roots);
            }
        }
        Ok(())
    }
}

/// Deliver this isolate's single completion event to the parent queue.
/// The single-delivery claim is shared with the panic-containment
/// fallback in run_child_isolate: a panic during child teardown after
/// the real outcome was already pushed must not enqueue a second stale
/// error event. If a fallback ever loses the claim while holding a
/// result snapshot, release the snapshot's registered internal edges
/// exactly once (same rule as any discarded stale event).
fn push_completion_once(queue: &ExternalWakeQueue, event: ExternalEvent) {
    if !event.shared.claim_completion() {
        if let ExternalOutcome::Value(snapshot) = &event.outcome {
            release_snapshot_internal_edges(snapshot);
        }
        return;
    }
    queue.push_completion(event);
}

#[cfg(test)]
mod completion_tests {
    use super::*;

    fn error_event(task_key: usize, shared: Arc<IsolateShared>, message: &str) -> ExternalEvent {
        ExternalEvent {
            task_key,
            shared,
            outcome: ExternalOutcome::Error {
                kind: "host".to_string(),
                message: message.to_string(),
            },
            reverse_modules: HashMap::new(),
        }
    }

    #[test]
    fn duplicate_fallback_completion_after_real_delivery_is_suppressed() {
        let queue = ExternalWakeQueue::new();
        let child_queue = Arc::new(ExternalWakeQueue::new());
        let signal = Arc::new(CancelSignal::new(child_queue));
        let shared = Arc::new(IsolateShared::new(signal));
        queue.register_pending(7);

        push_completion_once(&queue, error_event(7, shared.clone(), "real outcome"));
        assert_eq!(queue.pending_count(), 1, "real delivery releases only on pop");

        // Teardown panic fallback for the same isolate after the real
        // outcome was delivered must not enqueue a second stale event.
        push_completion_once(&queue, error_event(7, shared, "isolate panicked"));
        let first = queue.pop_event().expect("real completion");
        assert_eq!(first.task_key, 7);
        assert!(queue.pop_event().is_none(), "stale fallback must not be enqueued");
        assert_eq!(queue.pending_count(), 0);
    }
}

/// Child-thread entry: build a fresh interpreter, materialize the
/// prepared transfer, drive the root invoke task to completion, and
/// deliver the outcome snapshot/error to the parent queue.
///
/// A panic anywhere in child execution (a panicking native function,
/// a panicking host transfer/restore hook, or runtime code reached
/// from them) must never hang the parent: without containment the
/// thread would unwind out of the job, no completion would ever be
/// delivered, and the parent task would block on its insertion queue
/// forever. The wrapper catches the unwind and delivers a catchable
/// "host" error outcome instead; if the panic landed after the real
/// outcome was already queued (e.g. during child teardown), the shared
/// single-delivery claim suppresses the fallback so no duplicate event
/// is enqueued.
/// Native code is still expected to return HostError rather than
/// panic (SPEC 10.6); this is containment, not a panic API.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_child_isolate(
    prepared: crate::interpreter::transfer::PreparedModuleTransfer,
    shared_program: SharedProgramCache,
    config: IsolateChildConfig,
    parent_queue: Arc<ExternalWakeQueue>,
    parent_task_key: usize,
    shared: Arc<IsolateShared>,
    child_queue: Arc<ExternalWakeQueue>,
    signal: Arc<CancelSignal>,
    initial_shielded: bool,
    initial_masked_pending: bool,
    child_interpreter_id: u64,
) {
    let fallback_queue = parent_queue.clone();
    let fallback_shared = shared.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_child_isolate_inner(
            prepared,
            shared_program,
            config,
            parent_queue,
            parent_task_key,
            shared,
            child_queue,
            signal,
            initial_shielded,
            initial_masked_pending,
            child_interpreter_id,
        )
    }));
    if result.is_err() {
        push_completion_once(
            &fallback_queue,
            ExternalEvent {
                task_key: parent_task_key,
                shared: fallback_shared,
                outcome: ExternalOutcome::Error {
                    kind: "host".to_string(),
                    message: "isolate panicked".to_string(),
                },
                reverse_modules: HashMap::new(),
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn run_child_isolate_inner(
    prepared: crate::interpreter::transfer::PreparedModuleTransfer,
    shared_program: SharedProgramCache,
    config: IsolateChildConfig,
    parent_queue: Arc<ExternalWakeQueue>,
    parent_task_key: usize,
    shared: Arc<IsolateShared>,
    child_queue: Arc<ExternalWakeQueue>,
    signal: Arc<CancelSignal>,
    initial_shielded: bool,
    initial_masked_pending: bool,
    child_interpreter_id: u64,
) {
    let mut child = Interpreter::new();
    child.id = child_interpreter_id;
    if let Err(e) = Interpreter::configure_child(config, &mut child) {
        push_completion_once(
            &parent_queue,
            ExternalEvent {
                task_key: parent_task_key,
                shared,
                outcome: ExternalOutcome::Error {
                    kind: e.kind().to_string(),
                    message: e.message().to_string(),
                },
                reverse_modules: HashMap::new(),
            },
        );
        return;
    }
    child.vm_core_protos = shared_program
        .core
        .iter()
        .map(|proto| Rc::new(proto.clone().into_proto()))
        .collect();
    child.active_proto_count = shared_program.active_proto_count;
    child.shared_proto_floor.set(shared_program.core_len);
    child.external_queue = child_queue;
    child.external_cancel = Some(signal);
    // Installing the parent signal arms the single safepoint gate:
    // every loop/call boundary must poll apply_external_cancel
    // until the request is consumed.
    child.safepoint_checks_active = true;
    let prepared_result = prepared.materialize_into(&mut child);
    let transfer = match prepared_result {
        Ok(transfer) => transfer,
        Err(e) => {
            push_completion_once(
                &parent_queue,
                ExternalEvent {
                    task_key: parent_task_key,
                    shared,
                    outcome: ExternalOutcome::Error {
                        kind: e.kind().to_string(),
                        message: e.message().to_string(),
                    },
                    reverse_modules: HashMap::new(),
                },
            );
            return;
        }
    };
    let mut reverse_modules: HashMap<usize, usize> = HashMap::new();
    for (source_id, dest_id) in transfer.module_map() {
        reverse_modules.insert(*dest_id, *source_id);
    }
    let (callable, args) = transfer.into_parts();
    let handle = child.vm_make_task(
        TaskKind::Invoke { callable, args },
        true,
    );
    let root_key = Interpreter::vm_task_key_of(&handle);
    child.external_root_key = Some(root_key);
    if initial_shielded || initial_masked_pending {
        if let Some(runtime) = child.tasks.get(&root_key) {
            let mut t = runtime.borrow_mut();
            t.shielded = initial_shielded;
            t.pending_cancelled = initial_masked_pending;
            if initial_masked_pending {
                child.safepoint_checks_active = true;
            }
        }
    }
    child.vm_enqueue_task(root_key);
    let result = child.vm_drive_scheduler(root_key);
    let outcome = match result {
        Ok(value) => match TransferSnapshot::from_value(&value) {
            Ok(snapshot) => {
                // Protect snapshot channels across the handoff
                // (SPEC 10.7): register one internal edge per
                // distinct channel in the result snapshot BEFORE
                // delivery. The child interpreter drops (and its
                // Drop releases wrapper externals + sweeps the
                // shared graph) before the parent materializes;
                // the guarded sweep then refuses these channels
                // (internal count exceeds edges enumerated from
                // candidate queues) instead of sweeping a channel
                // the parent is about to adopt. The parent converts
                // the edges on materialize, or releases them on
                // stale/error/drop paths — exactly once either way.
                register_snapshot_internal_edges(&snapshot);
                ExternalOutcome::Value(snapshot)
            }
            Err(e) => ExternalOutcome::Error {
                kind: e.kind().to_string(),
                message: e.message().to_string(),
            },
        },
        Err(err) => {
            let (kind, message, _line) = err.into_parts();
            ExternalOutcome::Error { kind, message }
        }
    };
    push_completion_once(
        &parent_queue,
        ExternalEvent {
            task_key: parent_task_key,
            shared,
            outcome,
            reverse_modules,
        },
    );
}

/// Probe every Transfer host payload in a spawn transfer snapshot
/// before any child isolate/thread is created (SPEC 10.7 atomic
/// transfer). The default resolver's restore path is the same one the
/// destination materializer uses, so a restore failure surfaces here
/// with the host's exact HostError kind and message.
pub(crate) fn validate_spawn_host_restores(snapshot: &TransferSnapshot) -> Result<(), HostError> {
    let resolver = DefaultTransferResolver;
    for node in snapshot.nodes() {
        if let TransferNode::Host(host @ HostTransferSnapshot::Transferred(_)) = node {
            let probe = resolver.resolve_host(host)?;
            drop(probe);
        }
    }
    Ok(())
}

/// Parent-side resolver for values returned from a child isolate:
/// user functions rebind to the parent's source module ids, native
/// functions to the parent's freshly initialized exports.
pub(crate) struct ReturnResolver {
    pub(crate) dest_interpreter_id: u64,
    pub(crate) reverse_modules: HashMap<usize, usize>,
    /// Destination (parent) module-environment bindings for
    /// capture-free named functions, keyed by (parent module id,
    /// name, proto id): materializing such a function returns this
    /// very value, so the returned handle is identical to the
    /// parent's own binding.
    pub(crate) env_bound: HashMap<(usize, String, usize), Value>,
    pub(crate) native_exports: HashMap<String, HashMap<String, Value>>,
    pub(crate) nominal_types: Rc<RefCell<NominalTypeRegistry>>,
}

impl TransferResolver for ReturnResolver {
    fn resolve_record_type(&self, key: &RecordTypeKey) -> Result<Rc<RecordTypeVal>, HostError> {
        Ok(self.nominal_types.borrow_mut().resolve_record(key))
    }

    fn resolve_enum_type(&self, key: &EnumTypeKey) -> Result<Rc<EnumTypeVal>, HostError> {
        Ok(self.nominal_types.borrow_mut().resolve_enum(key))
    }

    fn resolve_named_module_function(
        &self,
        identity: &VmFunctionIdentity,
        captures: &[Option<Value>],
    ) -> Result<Option<Value>, HostError> {
        let dest_module = self.reverse_modules.get(&identity.module_id).copied();
        Ok(named_module_binding(&self.env_bound, captures, identity, dest_module))
    }

    fn resolve_vm_function(
        &self,
        identity: &VmFunctionIdentity,
        captures: Vec<Option<Value>>,
    ) -> Result<Value, HostError> {
        let module_id = self
            .reverse_modules
            .get(&identity.module_id)
            .copied()
            .ok_or_else(|| {
                HostError::host("returned function refers to a module outside the transfer graph")
            })?;
        Ok(vm_function_value(self.dest_interpreter_id, module_id, identity, captures))
    }

    fn resolve_native_function(&self, identity: &NativeFunctionIdentity) -> Result<Value, HostError> {
        native_export_or_missing(&self.native_exports, identity)
    }
}
