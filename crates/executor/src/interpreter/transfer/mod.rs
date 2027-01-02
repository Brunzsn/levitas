//! Reachable module-environment transfer for isolate spawns (SPEC 10.7,
//! "Module environment transfer"): snapshot/prepare in the source isolate
//! and materialize into a fresh destination isolate (child thread or
//! in-process destination).
//!
//! Model: `prepare_module_transfer` runs in the source isolate before any
//! child exists. It computes the transfer closure (callable + arguments,
//! every user function/closure reachable from them contributes its
//! defining module, and included modules recursively contribute every
//! user module they import), then snapshots, in ONE
//! `TransferSnapshot` universe: each included module's global slots and
//! frozen exports, followed by the callable and arguments. One universe
//! means identity/aliasing is preserved across the whole spawn graph
//! (a function that is a module global, an export, an importer's
//! `from` binding and the callable itself materializes as one
//! destination value; cells likewise copy once).
//!
//! `materialize_into` runs in the destination isolate. It allocates fresh
//! destination module environments under the copied display/identity/
//! global-slot layout (top-level statements are NOT re-executed), freshly
//! initializes each referenced native module in the destination (init hook
//! once per destination interpreter, lazily: only modules the graph
//! references), materializes the snapshot with `DestResolver`, then
//! rebuilds import/export wiring symbolically: namespace imports become
//! fresh frozen namespace aliases over the destination copies, `from`
//! imports read the destination dependency's copied exports (or its fresh
//! native exports), and frozen exports keep their as-frozen values distinct
//! from later global state.
//!
//! Failure is atomic at the prepare step: any non-transferable value
//! reachable through the callable, arguments, captures, or any included
//! module environment (Local host value, task, or a module namespace used
//! as data - exact SPEC messages from core) aborts before a snapshot
//! exists and before any destination is touched. Prepare takes
//! `&Interpreter` and mutates nothing; unrelated loaded modules are never
//! inspected. Materialize failures return `Err` and the destination must be
//! discarded.
//!
//! Compiled program sharing: snapshot identities carry source `proto_id`s
//! into the shared immutable core program. The child isolate receives plain
//! `SharedCoreProto` snapshots and rebuilds local core protos on its thread;
//! `PreparedModuleTransfer` itself is `Send` (snapshot + plain metadata
//! only) and `materialize_into` verifies the destination shares a program
//! of the recorded length.


use resolver::DestResolver;
use walk::*;
use super::{Interpreter, ModuleEnv};
use levitas_core::host::{HostError, NativeExport, NativeFnVal};
use levitas_core::transfer::{
    DefaultTransferResolver, NativeFunctionIdentity, TransferNode, TransferResolver,
    TransferSnapshot, VmFunctionIdentity,
};
use levitas_core::value::{Captures, Value, VmFunctionVal};
use levitas_core::{register_snapshot_internal_edges, release_snapshot_internal_edges};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

mod materialize;
mod resolver;
mod walk;

pub(crate) use resolver::{
    named_module_binding, native_export_or_missing, vm_function_value,
    ChannelTransferResolver, NominalTypeRegistry,
};

/// One symbolic import binding of an included module, rebuilt in the
/// destination by module/export identity (never copied as a value).
#[derive(Debug, Clone)]
struct ImportEntry {
    binding: String,
    /// Dense import slot in the source module environment. Transfer
    /// preserves this slot so compiled protos shared with the destination
    /// resolve import slot operands to the same binding.
    slot: Option<u32>,
    /// Source module id of the dependency.
    dep: usize,
    /// `Some(name)` for a `from ... import` binding; `None` for a
    /// namespace (`import a.b`) binding.
    export: Option<String>,
    /// Dotted name when the dependency is a native module.
    native_name: Option<String>,
}

/// Copy plan for one included user module.
#[derive(Debug, Clone)]
struct ModuleEntry {
    source_id: usize,
    display: String,
    identity: String,
    global_names: Vec<String>,
    /// Root index into the snapshot per global slot (`None` = the slot
    /// was uninitialized in the source and stays uninitialized).
    global_roots: Vec<Option<usize>>,
    /// (export name, snapshot root) for frozen exports, when the
    /// source module had finished initializing.
    export_roots: Vec<(String, usize)>,
    source_initialized: bool,
    imports: Vec<ImportEntry>,
}

/// A prepared, not-yet-materialized spawn transfer: an isolate-neutral
/// snapshot plus the module copy plan. Produced by
/// `Interpreter::prepare_module_transfer`; consumed by
/// `materialize_into`. `Send` by construction (see module docs).
#[derive(Debug)]
pub struct PreparedModuleTransfer {
    snapshot: TransferSnapshot,
    modules: Vec<ModuleEntry>,
    callable_root: usize,
    arg_roots: Vec<usize>,
    /// Dotted names of native modules the graph references, sorted.
    native_modules: Vec<String>,
    core_proto_count: usize,
    /// `(source module id, binding name, proto id)` triples whose
    /// function values are module-environment bindings (a global slot
    /// or frozen export holding a function of that name). The
    /// destination resolver binds these through the copied
    /// environment, preserving handle identity.
    env_bound: HashSet<(usize, String, usize)>,
    /// True once `register_channel_edges` has added this snapshot's
    /// channel handles as internal edges in the shared channel graph
    /// for an isolate spawn handoff. Drop releases any still-registered
    /// edges exactly once; successful materialization releases them
    /// after the destination has adopt-charged its external wrappers.
    channel_edges_registered: bool,
}

impl Drop for PreparedModuleTransfer {
    fn drop(&mut self) {
        self.release_channel_edges();
    }
}

/// The destination-side result of a materialized transfer.
#[derive(Debug)]
pub struct MaterializedModuleTransfer {
    callable: Value,
    args: Vec<Value>,
    /// Source module id -> destination module id.
    module_map: HashMap<usize, usize>,
    /// Native dotted name -> destination module id.
    native_map: HashMap<String, usize>,
    /// Source module id -> fresh destination namespace alias.
    namespaces: HashMap<usize, Value>,
    /// (source module id, display) for `namespace_by_display`.
    displays: Vec<(usize, String)>,
}

/// A fresh in-process destination interpreter plus its materialized
/// transfer, from `Interpreter::transfer_call_to_fresh_interpreter`:
/// a test/embedding harness using the same preparation and
/// materialization pipeline as threaded isolate spawns.
pub struct FreshInterpreterTransfer {
    interpreter: Interpreter,
    transfer: MaterializedModuleTransfer,
}

impl FreshInterpreterTransfer {
    pub fn interpreter(&mut self) -> &mut Interpreter {
        &mut self.interpreter
    }
    pub fn transfer(&self) -> &MaterializedModuleTransfer {
        &self.transfer
    }
    pub fn callable(&self) -> &Value {
        &self.transfer.callable
    }
    pub fn args(&self) -> &[Value] {
        &self.transfer.args
    }
}

impl MaterializedModuleTransfer {
    pub fn callable(&self) -> &Value {
        &self.callable
    }
    pub fn args(&self) -> &[Value] {
        &self.args
    }
    /// Split into `(callable, args)` for the child root invocation.
    pub fn into_parts(self) -> (Value, Vec<Value>) {
        (self.callable, self.args)
    }
    pub(crate) fn module_map(&self) -> &HashMap<usize, usize> { &self.module_map }
    pub fn dest_module_id(&self, source_id: usize) -> Option<usize> {
        self.module_map.get(&source_id).copied()
    }
    pub fn native_module_id(&self, dotted: &str) -> Option<usize> {
        self.native_map.get(dotted).copied()
    }
    pub fn source_module_ids(&self) -> Vec<usize> {
        let mut ids: Vec<usize> = self.module_map.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
    /// Fresh frozen namespace alias over the destination copy of a
    /// source module (`None` if the module was not in the graph).
    pub fn namespace_for(&self, source_id: usize) -> Option<&Value> {
        self.namespaces.get(&source_id)
    }
    /// The destination namespace alias for the included module with
    /// this display name (first match), if any.
    pub fn namespace_by_display(&self, display: &str) -> Option<&Value> {
        self.displays
            .iter()
            .find(|(_, d)| d == display)
            .and_then(|(id, _)| self.namespaces.get(id))
    }
}


impl PreparedModuleTransfer {
    /// Number of included user modules.
    pub fn module_count(&self) -> usize {
        self.modules.len()
    }
    /// Source module ids in the transfer closure, sorted.
    pub fn source_module_ids(&self) -> Vec<usize> {
        self.modules.iter().map(|m| m.source_id).collect()
    }
    /// Display names of included modules, in source-id order.
    pub fn included_displays(&self) -> Vec<&str> {
        self.modules.iter().map(|m| m.display.as_str()).collect()
    }
    /// Native modules the destination must freshly initialize.
    pub fn native_modules(&self) -> &[String] {
        &self.native_modules
    }
    /// Total length of the source interpreter's compiled core program table.
    pub fn proto_count(&self) -> usize {
        self.core_proto_count
    }

    /// The underlying isolate-neutral snapshot.
    pub fn snapshot(&self) -> &TransferSnapshot {
        &self.snapshot
    }

    /// Register this snapshot's channel handles as internal strong
    /// edges in the shared channel graph before an isolate-spawn handoff
    /// (SPEC 10.7). A channel handle stored in a transfer snapshot is an
    /// internal edge while the snapshot is in flight to the destination;
    /// without this, a parent-isolate graph sweep could close a channel
    /// the child has not yet adopted. Drop releases any edges still
    /// registered, so spawner failure, materialization error, or panic
    /// before adoption cannot strand zero-external-reference channels.
    pub(crate) fn register_channel_edges(&mut self) {
        if !self.channel_edges_registered {
            register_snapshot_internal_edges(&self.snapshot);
            self.channel_edges_registered = true;
        }
    }

    fn release_channel_edges(&mut self) {
        if self.channel_edges_registered {
            self.channel_edges_registered = false;
            release_snapshot_internal_edges(&self.snapshot);
        }
    }

}

impl Interpreter {
    /// Validate and snapshot the whole spawn transfer graph for
    /// `callable(args...)` (SPEC 10.7 isolation pre-transfer): the
    /// callable, arguments, and every reachable user module
    /// environment, without creating any destination and without
    /// mutating this interpreter. Callable-kind errors are `"type"`
    /// `std.isolate.spawn() first argument must be callable, got TYPE`;
    /// non-transferable reachable values propagate the core snapshot
    /// `HostError` (kind/message unchanged, catchable). Unrelated
    /// loaded modules are not inspected and cannot fail this call.
    pub fn prepare_module_transfer(
        &self,
        callable: &Value,
        args: &[Value],
    ) -> Result<PreparedModuleTransfer, HostError> {
        match callable {
            Value::VmFunction(_) | Value::NativeFunction(_) | Value::Builtin(_) | Value::BuiltinRef(_) => {}
            other => {
                return Err(HostError::type_error(format!(
                    "std.isolate.spawn() first argument must be callable, got {}",
                    other.type_name()
                )));
            }
        }

        let mut st = WalkState {
            included: BTreeSet::new(),
            module_stack: Vec::new(),
            natives: BTreeSet::new(),
            visited: HashSet::new(),
        };
        walk_value(self, &mut st, callable)?;
        for arg in args {
            walk_value(self, &mut st, arg)?;
        }
        while let Some(id) = st.module_stack.pop() {
            process_module(self, &mut st, id)?;
        }

        // Snapshot roots: included modules' globals + frozen exports,
        // then callable, then args - one builder, one identity universe.
        let mut roots: Vec<Value> = Vec::new();
        let mut modules: Vec<ModuleEntry> = Vec::new();
        let mut env_bound: HashSet<(usize, String, usize)> = HashSet::new();
        for &source_id in &st.included {
            let env = &self.loader.modules[source_id];
            for binding in env.import_names() {
                if !env.import_sources.contains_key(binding) {
                    return Err(HostError::host(format!(
                        "module '{}' import binding '{}' has no symbolic source",
                        env.display, binding
                    )));
                }
            }
            let mut global_roots: Vec<Option<usize>> = Vec::with_capacity(env.global_slots.len());
            for (idx, slot) in env.global_slots.iter().enumerate() {
                match slot {
                    Some(value) => {
                        global_roots.push(Some(roots.len()));
                        roots.push(value.clone());
                        if let Value::VmFunction(func) = value {
                            if func.name.as_deref() == Some(env.global_names[idx].as_str()) {
                                env_bound.insert((source_id, env.global_names[idx].clone(), func.proto_id));
                            }
                        }
                    }
                    None => global_roots.push(None),
                }
            }
            let mut export_roots: Vec<(String, usize)> = Vec::new();
            if env.initialized {
                let mut names: Vec<String> = env.export_names().cloned().collect();
                names.sort();
                for name in names {
                    let value = env.export_get(&name).expect("listed export exists").clone();
                    export_roots.push((name.clone(), roots.len()));
                    roots.push(value.clone());
                    if let Value::VmFunction(func) = &value {
                        if func.name.as_deref() == Some(name.as_str()) {
                            env_bound.insert((source_id, name, func.proto_id));
                        }
                    }
                }
            }
            let mut imports: Vec<ImportEntry> = Vec::new();
            let mut bindings: Vec<String> = env.import_sources.keys().cloned().collect();
            bindings.sort();
            for binding in bindings {
                let (dep, export) = env.import_sources[&binding].clone();
                let native_name = if is_native_module(self, dep) {
                    Some(self.loader.modules[dep].display.clone())
                } else {
                    None
                };
                let slot = env.import_index.get(&binding).copied();
                imports.push(ImportEntry {
                    binding,
                    slot,
                    dep,
                    export,
                    native_name,
                });
            }
            modules.push(ModuleEntry {
                source_id,
                display: env.display.clone(),
                // ModuleEntry stays plain String (PreparedModuleTransfer is Send to a child thread); convert the shared Rc<str> once per spawn here.
                identity: env.identity.to_string(),
                global_names: env.global_names.clone(),
                global_roots,
                export_roots,
                source_initialized: env.initialized,
                imports,
            });
        }

        let callable_root = roots.len();
        roots.push(callable.clone());
        let mut arg_roots: Vec<usize> = Vec::with_capacity(args.len());
        for arg in args {
            arg_roots.push(roots.len());
            roots.push(arg.clone());
        }

        let snapshot = TransferSnapshot::from_roots_with(&roots, &DefaultTransferResolver)?;

        let mut natives = st.natives;
        for node in snapshot.nodes() {
            match node {
                TransferNode::NativeFunction(identity) => {
                    natives.insert(identity.module.clone());
                }
                TransferNode::VmFunction { identity, .. } => {
                    if identity.proto_id >= self.vm_core_protos.len() {
                        return Err(HostError::host(format!(
                            "function '{}' refers to missing compiled program proto {}",
                            identity.name.clone().unwrap_or_default(),
                            identity.proto_id
                        )));
                    }
                }
                _ => {}
            }
        }

        // Native constant atomicity (SPEC 10.7): a declared constant of
        // a referenced native module reaches the child through a
        // transfer snapshot of the descriptor (see
        // SharedNativeDescriptor). A constant that cannot snapshot or
        // restore (a Local host value, a task, a restore failure) must
        // fail the spawn HERE, atomically and with the snapshot's exact
        // error, instead of being silently dropped from the child's
        // descriptor and surfacing later as a missing-export host
        // error after the isolate was created. Modules with an init
        // hook are exempt: their exports are produced fresh inside the
        // destination isolate and never cross a snapshot. Embedders
        // that need a per-isolate Local constant should produce it
        // from an init hook rather than declaring it as a constant.
        for name in &natives {
            let Some(module) = self.loader.native_modules.get(name) else { continue };
            if module.init_hook().is_some() {
                continue;
            }
            for export in module.exports() {
                if let NativeExport::Constant { value, .. } = export {
                    let constant_snapshot = TransferSnapshot::from_value(value)?;
                    constant_snapshot.materialize_default()?;
                }
            }
        }

        Ok(PreparedModuleTransfer {
            snapshot,
            modules,
            callable_root,
            arg_roots,
            native_modules: natives.into_iter().collect(),
            core_proto_count: self.vm_core_protos.len(),
            env_bound,
            channel_edges_registered: false,
        })
    }

    fn install_compiled_program_from(&mut self, source: &Interpreter) -> Result<(), HostError> {
        if self.vm_core_protos.is_empty() {
            self.vm_core_protos = source.vm_core_protos.clone();
            self.active_proto_count = source.active_proto_count;
            self.shared_program_cache = None;
            return Ok(());
        }
        let same_core = self.vm_core_protos.len() == source.vm_core_protos.len()
            && self
                .vm_core_protos
                .iter()
                .zip(source.vm_core_protos.iter())
                .all(|(a, b)| Rc::ptr_eq(a, b));
        if same_core {
            Ok(())
        } else {
            Err(HostError::host(
                "destination interpreter already has a different compiled program",
            ))
        }
    }

    /// Install this interpreter's compiled program table from `source`
    /// for an in-process destination. Idempotent when the same program is
    /// already installed.
    pub fn share_compiled_program_from(&mut self, source: &Interpreter) -> Result<(), HostError> {
        self.install_compiled_program_from(source)?;
        let floor = self.vm_core_protos.len().max(source.vm_core_protos.len());
        source.mark_proto_program_shared(floor);
        self.mark_proto_program_shared(floor);
        Ok(())
    }

    /// Full in-process spawn preparation: snapshot `callable(args...)`
    /// and its reachable module environments, create a fresh
    /// destination interpreter sharing the compiled program, run
    /// `configure` on it (child factory configuration: native module
    /// descriptors, script args, stdio, project root), and materialize
    /// the transfer into it. Threaded isolate spawns use the same
    /// preparation and materialization with a child-thread interpreter.
    pub fn transfer_call_to_fresh_interpreter(
        &self,
        callable: &Value,
        args: &[Value],
        configure: impl FnMut(&mut Interpreter),
    ) -> Result<FreshInterpreterTransfer, HostError> {
        let prepared = self.prepare_module_transfer(callable, args)?;
        let mut dest = Interpreter::new();
        dest.install_compiled_program_from(self)?;
        let mut configure = configure;
        configure(&mut dest);
        let transfer = prepared.materialize_into(&mut dest)?;
        let shared_len = self.vm_core_protos.len();
        self.mark_proto_program_shared(shared_len);
        dest.mark_proto_program_shared(shared_len);
        Ok(FreshInterpreterTransfer {
            interpreter: dest,
            transfer,
        })
    }

    /// Freshly initialize (once) and return the destination module id
    /// of a native module in this interpreter, mirroring the lazy
    /// materialization in module loading (SPEC 10.6): descriptors are
    /// immutable, the init hook runs here per interpreter, and one
    /// function value per export is created bound to this interpreter.
    pub(crate) fn ensure_native_module(&mut self, dotted: &str) -> Result<usize, HostError> {
        let identity = format!("native:{}", dotted);
        if let Some(id) = self.loader.module_cache.get(&identity) {
            return Ok(*id);
        }
        let Some(module) = self.loader.native_modules.get(dotted).cloned() else {
            if let Some((path, descriptor, identity, display)) =
                self.loader.plugin_native_artifacts.get(dotted).cloned()
            {
                return self.materialize_plugin_native(
                    &display,
                    &identity,
                    &descriptor,
                    &path,
                );
            }
            // Dynamic plugin modules are not pre-registered: resolve them in
            // the destination isolate under its inherited plugin policy and
            // project root, materializing fresh per-isolate exports (SPEC 10.8).
            let root = self.loader.project_root.clone();
            if let Some(path) = self.loader.resolve_plugin_path(dotted, &root) {
                return self.materialize_dynamic_plugin(dotted, &path);
            }
            return Err(HostError::host(format!(
                "native module '{}' is not registered in the destination isolate",
                dotted
            )));
        };
        let exports = self.native_module_exports(dotted, &module)?;
        self.install_native_module_env(dotted, identity, exports)
            .map_err(|err| HostError::host(format!("module '{}': {}", dotted, err)))
    }
}
