//! Module loader subsystem: owns module environments, the module cache,
//! native-module descriptors, project-root configuration, imports/exports, and
//! module path mapping.

mod loading;
mod paths;
mod plugins;
mod registry;

pub(in crate::interpreter) use loading::{
    extract_import_decls, loaded_module_index, reexport_names, validate_import_decls,
    ImportDeclInfo, ImportKind, LoadFrame, LoadStack, LoadedModule,
};
pub(in crate::interpreter) use paths::{
    absolutize_path, canonical_identity, find_project_root_from, strip_verbatim_prefix,
};
pub(in crate::interpreter) use registry::{ModuleEnv, ModuleInitCheckpoint, ModuleSlotOverflow};

use crate::interpreter::Interpreter;
use levitas_core::error::{err_kind, IResult};
use levitas_core::host::{validate_exports, HostError, NativeExport, NativeFnVal, NativeModule};
use levitas_core::value::ModuleVal;
use levitas_core::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

pub(in crate::interpreter) struct ModuleLoader {
    pub(in crate::interpreter) modules: Vec<ModuleEnv>,
    pub(in crate::interpreter) module_cache: HashMap<String, usize>,
    pub(in crate::interpreter) native_modules: HashMap<String, NativeModule>,
    pub(in crate::interpreter) project_root: PathBuf,
    /// Base project root restored when an explicit override is cleared.
    pub(in crate::interpreter) base_project_root: PathBuf,
    pub(in crate::interpreter) project_root_override: Option<PathBuf>,
    /// Whether dynamic native plugin resolution is enabled (SPEC 10.8).
    /// Disabled by default for embedded interpreters; the CLI opts in.
    pub(in crate::interpreter) dynamic_plugins: bool,
    /// Ordered plugin search directories. Relative entries resolve against
    /// the active project root; absolute entries are used as supplied.
    pub(in crate::interpreter) plugin_search_dirs: Vec<PathBuf>,
    /// Plugin-declared native modules materialized by the compile gate:
    /// display name -> (library path, descriptor name, identity, display).
    /// Inherited by child isolates so per-isolate instances can be created.
    pub(in crate::interpreter) plugin_native_artifacts: HashMap<String, (PathBuf, String, String, String)>,
    /// Module environment slots reclaimed from evicted uninitialized modules.
    free_module_slots: Vec<usize>,
}

impl ModuleLoader {
    pub(in crate::interpreter) fn new() -> Self {
        let root = ModuleEnv::new("main".to_string(), Rc::from("repl:root"));
        let base_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        ModuleLoader {
            modules: vec![root],
            module_cache: HashMap::new(),
            native_modules: HashMap::new(),
            project_root: base_root.clone(),
            base_project_root: base_root,
            project_root_override: None,
            dynamic_plugins: false,
            plugin_search_dirs: Vec::new(),
            plugin_native_artifacts: HashMap::new(),
            free_module_slots: Vec::new(),
        }
    }

    pub(in crate::interpreter) fn alloc_module_env(
        &mut self,
        display: String,
        identity: Rc<str>,
    ) -> usize {
        while let Some(id) = self.free_module_slots.pop() {
            if id != 0 && id < self.modules.len() {
                self.modules[id] = ModuleEnv::new(display, identity);
                return id;
            }
        }
        let id = self.modules.len();
        self.modules.push(ModuleEnv::new(display, identity));
        id
    }

    pub(in crate::interpreter) fn set_dynamic_plugin_loading(&mut self, enabled: bool) {
        self.dynamic_plugins = enabled;
    }

    pub(in crate::interpreter) fn set_plugin_search_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.plugin_search_dirs = dirs;
    }

    pub(in crate::interpreter) fn add_plugin_search_dir(&mut self, dir: PathBuf) {
        self.plugin_search_dirs.push(dir);
    }

    pub(in crate::interpreter) fn set_project_root(&mut self, root: PathBuf) {
        let root = absolutize_path(&root);
        self.base_project_root = root.clone();
        self.project_root_override = Some(root.clone());
        self.project_root = root;
    }

    pub(in crate::interpreter) fn set_project_root_override(&mut self, root: Option<PathBuf>) {
        match root {
            Some(root) => {
                let root = absolutize_path(&root);
                self.project_root_override = Some(root.clone());
                self.project_root = root;
            }
            None => {
                if self.project_root_override.take().is_some() {
                    self.project_root = self.base_project_root.clone();
                }
            }
        }
    }

    pub(in crate::interpreter) fn project_root(&self) -> &Path { &self.project_root }

    /// Register a native module descriptor (SPEC 10.2/10.6). Registration
    /// only records the descriptor: no namespace is allocated and no
    /// module code runs until first import. Rejected for the reserved
    /// `std` namespace, duplicate module names, and structurally invalid
    /// descriptors (bad names, duplicate exports, bad arities).
    pub(in crate::interpreter) fn register_native_module(&mut self, module: NativeModule) -> Result<(), String> {
        let name = module.name().to_string();
        if name == "std" || name.starts_with("std.") {
            return Err(format!("cannot register native module '{}': 'std' is reserved", name));
        }
        module.validate()?;
        if self.native_modules.contains_key(&name) {
            return Err(format!("cannot register native module '{}': already registered", name));
        }
        self.native_modules.insert(name, module);
        Ok(())
    }

    /// Resolve a defining module's stable identity string to this
    /// isolate's module id (SPEC 10.7 symbolic module rebinding). A
    /// loaded/copied module's identity is preserved across the spawn
    /// tree, so functions sent over channels rebind by module identity
    /// without any per-spawn interpreter-id alias registry. The
    /// module cache is consulted first (it points at the copied
    /// module when the fresh child root shares the entry identity);
    /// otherwise module 0 is preferred only when no non-root module
    /// shares the identity.
    pub(in crate::interpreter) fn resolve_module_identity(&self, identity: &str) -> Option<usize> {
        if let Some(&id) = self.module_cache.get(identity) {
            if id == 0 || self.modules.get(id).is_some_and(|env| env.initialized) {
                return Some(id);
            }
        }
        let mut matches = self
            .modules
            .iter()
            .enumerate()
            .filter(|(id, env)| {
                &*env.identity == identity && (*id == 0 || env.initialized)
            })
            .map(|(id, _)| id);
        let first = matches.next()?;
        if first == 0 {
            if let Some(copied) = matches.next() {
                return Some(copied);
            }
        }
        Some(first)
    }

    /// The destination module-environment binding for a capture-free
    /// named function: the value bound under `name` in `module_id`
    /// (global slot, export, or import) when it is a VM function with
    /// the same prototype. `None` when the destination environment
    /// does not bind that proto under that name.
    pub(in crate::interpreter) fn env_bound_function(&self, module_id: usize, name: &str, proto_id: usize) -> Option<Value> {
        let env = self.modules.get(module_id)?;
        for candidate in [env.global_get(name), env.export_get(name), env.import_get(name)] {
            if let Some(Value::VmFunction(func)) = candidate {
                if func.proto_id == proto_id {
                    return candidate.cloned();
                }
            }
        }
        None
    }

    /// Register a bundled native module descriptor (SPEC 10.5/10.6). This is
    /// the internal counterpart of register_native_module for the
    /// reserved std.* namespace: embedder-registered modules are rejected
    /// there, bundled ones are accepted here. Registration only records
    /// the descriptor; the module materializes lazily, once, on first
    /// import (see load_module_graph).
    pub(in crate::interpreter) fn register_bundled_module(&mut self, module: NativeModule) -> Result<(), String> {
        let name = module.name().to_string();
        if !name.starts_with("std.") {
            return Err(format!("cannot register bundled module '{}': bundled modules live under 'std.'", name));
        }
        module.validate()?;
        if self.native_modules.contains_key(&name) {
            return Err(format!("cannot register native module '{}': already registered", name));
        }
        self.native_modules.insert(name, module);
        Ok(())
    }

    /// Enable every bundled standard-library module (std.math, std.json, std.cell, std.task, std.isolate, std.time, std.channel, std.fs, std.env, std.process)
    /// by registering their descriptors (SPEC 10.5/10.6). The CLI enables
    /// all bundled modules this way; an embedder may instead register a
    /// subset via register_bundled_module. An interpreter created with
    /// Interpreter::new() has no bundled modules enabled, so importing
    /// std.* is a module-not-found load error until this is called
    /// (capability scoping, SPEC 10.2/10.6).
    pub(in crate::interpreter) fn register_bundled_modules(&mut self) -> Result<(), String> {
        for module in levitas_stdlib::bundled_modules() {
            self.register_bundled_module(module)?;
        }
        Ok(())
    }

    pub(in crate::interpreter) fn module_export_value(&self, mv: &ModuleVal, name: &str, line: usize, interpreter_id: u64) -> IResult<Value> {
        if mv.interpreter_id != interpreter_id {
            return Err(err_kind(line, "host", "module belongs to a different interpreter"));
        }
        if let Some(env) = self.modules.get(mv.id) {
            if &*env.identity != mv.identity.as_str() {
                return Err(err_kind(line, "host", "module belongs to a different interpreter"));
            }
            if let Some(v) = env.export_get(name) { return Ok(v.clone()); }
        } else if !mv.identity.is_empty() {
            return Err(err_kind(line, "host", "module belongs to a different interpreter"));
        }
        if name.starts_with('_') {
            Err(err_kind(line, "value", format!("name '{}' in module '{}' is private", name, mv.display)))
        } else {
            Err(err_kind(line, "key", format!("module '{}' has no exported name '{}'", mv.display, name)))
        }
    }

    /// Dense export-slot lookup for a statically linked module receiver:
    /// validates interpreter/identity exactly like `module_export_value`
    /// and returns the slot value on a hit, falling back to the name-keyed
    /// path for stale slots and exact private/missing diagnostics.
    pub(in crate::interpreter) fn module_export_slot(&self, mv: &ModuleVal, slot: u32, name: &str, line: usize, interpreter_id: u64) -> IResult<Value> {
        if mv.interpreter_id != interpreter_id {
            return Err(err_kind(line, "host", "module belongs to a different interpreter"));
        }
        if let Some(env) = self.modules.get(mv.id) {
            if &*env.identity != mv.identity.as_str() {
                return Err(err_kind(line, "host", "module belongs to a different interpreter"));
            }
            if let Some(v) = env.export_get_slot_named(slot as usize, name) {
                return Ok(v.clone());
            }
        } else if !mv.identity.is_empty() {
            return Err(err_kind(line, "host", "module belongs to a different interpreter"));
        }
        self.module_export_value(mv, name, line, interpreter_id)
    }

    pub(in crate::interpreter) fn namespace_value(&self, module_id: usize, interpreter_id: u64) -> Value {
        let env = &self.modules[module_id];
        Value::Module(Rc::new(ModuleVal {
            id: module_id,
            display: env.display.clone(),
            identity: env.identity.to_string(),
            interpreter_id: interpreter_id,
        }))
    }

    pub(in crate::interpreter) fn freeze_exports(
        &mut self,
        module_id: usize,
    ) -> Result<(), ModuleSlotOverflow> {
        let env = &mut self.modules[module_id];
        let mut exports: Vec<(String, Value)> = Vec::new();
        for (idx, name) in env.global_names.iter().enumerate() {
            if name.starts_with('_') {
                continue;
            }
            if let Some(Some(value)) = env.global_slots.get(idx) {
                exports.push((name.clone(), value.clone()));
            }
        }
        let mut reexports: Vec<String> = env.reexport_bindings.iter().cloned().collect();
        reexports.sort();
        for name in reexports {
            if name.starts_with('_') {
                continue;
            }
            if let Some(value) = env.import_get(&name) {
                exports.push((name, value.clone()));
            }
        }
        env.set_exports(exports)?;
        env.initialized = true;
        Ok(())
    }

    pub(in crate::interpreter) fn bind_import_decl(&mut self, importer_id: usize, decl: &ImportDeclInfo, interpreter_id: u64) -> IResult<()> {
        let dep_id = decl.dep_id.ok_or_else(|| err_kind(0, "value", "internal error: unresolved import"))?;
        match &decl.kind {
            ImportKind::Import { binding } => {
                let value = self.namespace_value(dep_id, interpreter_id);
                if let Err(err) = self.modules[importer_id].import_bind(binding.clone(), value) {
                    let display = self.modules[importer_id].display.clone();
                    return Err(err_kind(0, "value", format!("module '{}': {}", display, err)));
                }
                self.modules[importer_id].import_sources.insert(binding.clone(), (dep_id, None));
                Ok(())
            }
            ImportKind::From { items } => {
                let dep_display = self.modules[dep_id].display.clone();
                for (export_name, binding) in items {
                    let value = match self.modules[dep_id].export_get(export_name) {
                        Some(v) => v.clone(),
                        None => {
                            if export_name.starts_with('_') {
                                return Err(err_kind(0, "value", format!("name '{}' in module '{}' is private", export_name, dep_display)));
                            }
                            return Err(err_kind(0, "key", format!("module '{}' has no exported name '{}'", dep_display, export_name)));
                        }
                    };
                    if let Err(err) = self.modules[importer_id].import_bind(binding.clone(), value) {
                        let display = self.modules[importer_id].display.clone();
                        return Err(err_kind(0, "value", format!("module '{}': {}", display, err)));
                    }
                    self.modules[importer_id].import_sources.insert(binding.clone(), (dep_id, Some(export_name.clone())));
                }
                Ok(())
            }
        }
    }

    /// Drop cache entries for modules among `candidate_ids` that never
    /// finished initializing, in one pass over the cache: build the
    /// failed-id set once instead of scanning the whole cache per
    /// failed module. Root module 0 is never evicted (the VM REPL
    /// guards already skip it; load-path callers never pass it).
    /// Final cache contents are identical to the per-id scans.
    pub(in crate::interpreter) fn evict_uninitialized_from_module_cache(&mut self, candidate_ids: &[usize]) {
        let targets: HashSet<usize> = candidate_ids
            .iter()
            .copied()
            .filter(|id| *id != 0 && !self.modules[*id].initialized)
            .collect();
        if targets.is_empty() {
            return;
        }
        let stale: Vec<String> = self.module_cache.iter()
            .filter(|(_, v)| targets.contains(v))
            .map(|(k, _)| k.clone())
            .collect();
        for key in stale {
            self.module_cache.remove(&key);
        }
        let mut freed: Vec<usize> = targets.into_iter().collect();
        freed.sort_unstable();
        for id in freed {
            if id == 0 {
                continue;
            }
            let Some(env) = self.modules.get(id) else {
                continue;
            };
            // Executed, checkpointed, or quarantined modules may have escaped
            // values bound to this module id; keep their environment alive
            // instead of overwriting the slot.
            if env.quarantined || env.body_started || env.init_checkpoint.is_some() {
                continue;
            }
            self.release_module_env_slot(id);
        }
    }

    /// Keep one tombstoned slot ready for the next retry while any
    /// quarantined incarnation is alive, so repeated escaping retries do not
    /// grow the module table from the first failure onward.
    pub(in crate::interpreter) fn ensure_free_module_env_slot(&mut self) {
        if !self.free_module_slots.is_empty() {
            return;
        }
        let id = self.modules.len();
        self.modules.push(ModuleEnv::new(String::new(), Rc::from("")));
        self.free_module_slots.push(id);
    }

    /// Tombstone one non-root environment slot and return it to the free
    /// list. Used after all values referencing it have been verified
    /// unreachable (failed non-escaping init or an unreferenced quarantine).
    pub(in crate::interpreter) fn release_module_env_slot(&mut self, id: usize) {
        if id == 0 || id >= self.modules.len() || self.free_module_slots.contains(&id) {
            return;
        }
        self.modules[id] = ModuleEnv::new(String::new(), Rc::from(""));
        self.module_cache.retain(|_, target| *target != id);
        self.free_module_slots.push(id);
    }
}

impl Interpreter {
    /// Materialize the declared exports of one native module descriptor for
    /// this interpreter (running its init hook once if present).
    pub(in crate::interpreter) fn native_module_exports(
        &mut self,
        dotted: &str,
        module: &NativeModule,
    ) -> Result<levitas_core::fast_hash::FastHashMap<String, Value>, HostError> {
        let declared: Vec<NativeExport> = match module.init_hook() {
            Some(hook) => {
                let mut ctx = self.host_context(0);
                let produced = hook(&mut ctx)?;
                validate_exports(dotted, &produced).map_err(HostError::host)?;
                produced
            }
            None => module.exports().to_vec(),
        };
        let mut exports: levitas_core::fast_hash::FastHashMap<String, Value> =
            levitas_core::fast_hash::FastHashMap::default();
        for export in declared {
            match export {
                NativeExport::Function { name, arity, params, func, sig } => {
                    let value = Value::NativeFunction(Rc::new(
                        NativeFnVal::new_sync(dotted.to_string(), name.clone(), arity, func, self.id)
                            .with_params(params)
                            .with_result_type(sig.map(|sig| sig.ret)),
                    ));
                    exports.insert(name, value);
                }
                // Async native values materialize as ordinary native function
                // values (SPEC 10.6); calling them returns a lazy task via the
                // executor bridge.
                NativeExport::AsyncFunction { name, arity, params, func, sig } => {
                    let value = Value::NativeFunction(Rc::new(
                        NativeFnVal::new_async(dotted.to_string(), name.clone(), arity, func, self.id)
                            .with_params(params)
                            .with_result_type(sig.map(|sig| sig.ret)),
                    ));
                    exports.insert(name, value);
                }
                NativeExport::Constant { name, value, .. } => {
                    exports.insert(name, value);
                }
            }
        }
        // Expose real runtime descriptor values for plugin-declared host
        // types carried on native descriptors (the defining module is set on
        // their HostDescriptor templates). Built-in static host types have no
        // defining module and remain type-name-only.
        for descriptor in module.host_types() {
            let Some(defining_module) = descriptor.module() else { continue };
            if descriptor.name().starts_with('_') {
                continue;
            }
            exports
                .entry(descriptor.name().to_string())
                .or_insert_with(|| {
                    Value::HostType(Rc::new(levitas_core::value::HostTypeVal::new(
                        defining_module.to_string(),
                        descriptor.name().to_string(),
                    )))
                });
        }
        Ok(exports)
    }

    /// Register a freshly materialized native module environment and its
    /// cache entry, registering any returned cells/channels deeply first.
    /// Forced noting (no charge) is required for constants that hold a
    /// channel nested inside a container: the epoch-gated boundary scan
    /// may skip a compound value on a fresh isolate, and the descriptor
    /// value's producer charge (creation or child adoption) then still
    /// needs its exactly-once release at interpreter teardown.
    pub(in crate::interpreter) fn install_native_module_env(
        &mut self,
        dotted: &str,
        identity: String,
        exports: levitas_core::fast_hash::FastHashMap<String, Value>,
    ) -> Result<usize, ModuleSlotOverflow> {
        if exports.len() > levitas_ir::MAX_MODULE_SLOTS {
            return Err(ModuleSlotOverflow::new("export"));
        }
        for value in exports.values() {
            self.note_values_deep(value);
        }
        let id = self
            .loader
            .alloc_module_env(dotted.to_string(), Rc::from(identity.as_str()));
        let entries: Vec<(String, Value)> = exports
            .into_iter()
            .filter(|(name, _)| !name.starts_with('_'))
            .collect();
        if let Err(err) = self.loader.modules[id].set_exports(entries) {
            self.loader.release_module_env_slot(id);
            return Err(err);
        }
        self.loader.modules[id].initialized = true;
        self.loader.module_cache.insert(identity, id);
        Ok(id)
    }
}
