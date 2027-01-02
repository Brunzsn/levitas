//! Dynamic native plugin resolution and materialization (SPEC 10.8).
//!
//! Resolution order for a non-`std` single-identifier module name is:
//! native registry (handled by the caller), project source mapping (handled
//! by the caller), then enabled plugin search directories in order. Relative
//! search directories are resolved against the project root; absolute ones
//! are used as supplied.

use crate::interpreter::Interpreter;
use levitas_core::host::{HostError, NativeFnVal};
use levitas_core::Value;
use levitas_plugin_loader::{PluginExport, PluginModule, library_filename};
use std::path::{Path, PathBuf};
use std::rc::Rc;

impl super::ModuleLoader {
    /// Resolve a candidate plugin library path for `dotted` in the enabled
    /// search directories, using `root` as the project root for relative
    /// directory entries. Returns the first existing library file.
    pub(in crate::interpreter) fn resolve_plugin_path(&self, dotted: &str, root: &Path) -> Option<PathBuf> {
        if !self.dynamic_plugins {
            return None;
        }
        if dotted.is_empty() || dotted.contains('.') || dotted == "std" {
            return None;
        }
        let filename = library_filename(dotted);
        if filename.is_empty() {
            return None;
        }
        for dir in &self.plugin_search_dirs {
            let base = if dir.is_absolute() { dir.clone() } else { root.join(dir) };
            let candidate = base.join(&filename);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }
}

impl Interpreter {
    /// Open, validate, and materialize one dynamic plugin module for this
    /// interpreter/isolate. Failure leaves no module environment or cache
    /// entry behind; the library remains process-resident if it loaded.
    pub(in crate::interpreter) fn materialize_dynamic_plugin(
        &mut self,
        dotted: &str,
        path: &Path,
    ) -> Result<usize, HostError> {
        let plugin = PluginModule::load(path, dotted)
            .map_err(|e| HostError::new(e.kind(), e.message()))?;
        let identity = format!("native:{}", dotted);
        self.materialize_loaded_plugin(dotted, &identity, plugin)
    }

    /// Materialize a plugin-declared native module resolved by the compile
    /// gate (canonical display name and stable identity supplied by the
    /// snapshot).
    pub(in crate::interpreter) fn materialize_plugin_native(
        &mut self,
        display: &str,
        identity: &str,
        descriptor_name: &str,
        path: &Path,
    ) -> Result<usize, HostError> {
        let plugin = PluginModule::load(path, descriptor_name)
            .map_err(|e| HostError::new(e.kind(), e.message()))?;
        self.loader.plugin_native_artifacts.insert(
            display.to_string(),
            (
                path.to_path_buf(),
                descriptor_name.to_string(),
                identity.to_string(),
                display.to_string(),
            ),
        );
        self.materialize_loaded_plugin(display, identity, plugin)
    }

    fn materialize_loaded_plugin(
        &mut self,
        display: &str,
        identity: &str,
        plugin: PluginModule,
    ) -> Result<usize, HostError> {
        // Read the host-context borrow only while instantiating constants and
        // building closures; drop it before mutating module loader state.
        let instantiated = {
            let mut ctx = self.host_context(0);
            plugin.instantiate(&mut ctx)?
        };
        let typed_results: std::collections::HashMap<String, levitas_core::host::NativeType> =
            plugin
                .exports()
                .into_iter()
                .filter_map(|info| info.sig.map(|sig| (info.name, sig.ret)))
                .collect();
        let mut exports: levitas_core::fast_hash::FastHashMap<String, Value> =
            levitas_core::fast_hash::FastHashMap::default();
        for export in instantiated {
            match export {
                PluginExport::Function { name, arity, params, closure } => {
                    let result_type = typed_results.get(&name).cloned();
                    let value = Value::NativeFunction(Rc::new(
                        NativeFnVal::new_sync_closure(display.to_string(), name.clone(), arity, closure, self.id)
                            .with_params(params)
                            .with_result_type(result_type),
                    ));
                    exports.insert(name, value);
                }
                PluginExport::AsyncFunction { name, arity, params, closure } => {
                    let result_type = typed_results.get(&name).cloned();
                    let value = Value::NativeFunction(Rc::new(
                        NativeFnVal::new_async_closure(display.to_string(), name.clone(), arity, closure, self.id)
                            .with_params(params)
                            .with_result_type(result_type),
                    ));
                    exports.insert(name, value);
                }
                PluginExport::Constant { name, value } => {
                    exports.insert(name, value);
                }
            }
        }
        // Host types are compile-time type members and runtime descriptor
        // values: runtime type-test paths can resolve them through normal
        // namespace/from-import slots while the check interface keeps them
        // type-only for value expressions.
        for host in plugin.host_types() {
            if host.name.starts_with('_') {
                continue;
            }
            exports.entry(host.name.clone()).or_insert_with(|| {
                Value::HostType(Rc::new(levitas_core::value::HostTypeVal::new(
                    display.to_string(),
                    host.name,
                )))
            });
        }
        self.install_native_module_env(display, identity.to_string(), exports)
            .map_err(|err| HostError::host(format!("module '{}': {}", display, err)))
    }
}
