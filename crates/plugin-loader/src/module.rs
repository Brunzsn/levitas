//! Plugin library loading, descriptor validation, and per-interpreter
//! export instantiation (SPEC 10.8).

use crate::host;
use crate::platform::Library;
use levitas_abi::*;
use levitas_core::host::{
    is_valid_export_name, Arity, HostContext, HostDescriptor, HostError, NativeAsyncClosure,
    NativeClosure,
};
use levitas_core::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Error returned while opening or validating a dynamic plugin library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLoadError {
    kind: &'static str,
    message: String,
}

impl PluginLoadError {
    pub(crate) fn new(kind: &'static str, message: impl Into<String>) -> Self {
        PluginLoadError { kind, message: message.into() }
    }
    pub fn kind(&self) -> &'static str {
        self.kind
    }
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for PluginLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}
impl std::error::Error for PluginLoadError {}

/// The platform file name for a single-identifier plugin module, matching
/// Cargo's default cdylib output names (SPEC 10.8).
pub fn library_filename(module_name: &str) -> String {
    #[cfg(windows)]
    {
        format!("{module_name}.dll")
    }
    #[cfg(all(unix, target_os = "macos"))]
    {
        format!("lib{module_name}.dylib")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        format!("lib{module_name}.so")
    }
}

/// One materialized export for an interpreter instance.
#[derive(Clone, Debug)]
pub enum PluginExport {
    Function {
        name: String,
        arity: Arity,
        params: Vec<String>,
        closure: NativeClosure,
    },
    AsyncFunction {
        name: String,
        arity: Arity,
        params: Vec<String>,
        closure: NativeAsyncClosure,
    },
    Constant {
        name: String,
        value: Value,
    },
}

/// Public export kind metadata reported by a loaded plugin module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginExportKind {
    Function,
    AsyncFunction,
    Constant,
}

/// Public metadata for one declared plugin export (name, kind, arity, and
/// declared parameter names for keyword argument binding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginExportInfo {
    pub name: String,
    pub kind: PluginExportKind,
    pub arity: Arity,
    pub params: Vec<String>,
}

/// Classification of a plugin host type method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginHostMethodKind {
    ReadOnly,
    Mutating,
    Async,
}

/// One member signature reported by a plugin host type descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHostMethodInfo {
    pub name: String,
    pub arity: Arity,
    pub kind: PluginHostMethodKind,
}

/// Public metadata for one plugin-declared host type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHostTypeInfo {
    pub name: String,
    pub methods: Vec<PluginHostMethodInfo>,
    pub properties: Vec<String>,
    /// Protocol iterator step hook is available (`.next()`).
    pub is_iterator: bool,
    /// Protocol close hook is available (`.close()`).
    pub has_close: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum PluginExportImplKind {
    Function(LvNativeFn),
    AsyncFunction(LvAsyncNativeFn),
    Constant(LvConstFn),
}

pub(crate) struct PluginExportDef {
    pub(crate) name: String,
    pub(crate) arity: Arity,
    pub(crate) params: Vec<String>,
    pub(crate) kind: PluginExportImplKind,
}

pub(crate) struct HostMethodDef {
    pub(crate) name: String,
    pub(crate) kind: u32,
    pub(crate) arity: Arity,
    pub(crate) op_id: u64,
}

pub(crate) struct HostPropertyDef {
    pub(crate) name: String,
    pub(crate) op_id: u64,
}

pub(crate) struct HostTypeDef {
    pub(crate) type_id: u64,
    pub(crate) name: String,
    pub(crate) policy: u32,
    pub(crate) state_drop: LvStateDropFn,
    pub(crate) dispatch: LvHostTypeDispatchFn,
    pub(crate) methods: Vec<HostMethodDef>,
    pub(crate) properties: Vec<HostPropertyDef>,
    pub(crate) display_op: u64,
    pub(crate) eq_op: u64,
    pub(crate) hash_op: u64,
    pub(crate) step_op: u64,
    pub(crate) close_op: u64,
    pub(crate) transfer_op: u64,
    pub(crate) restore_op: u64,
}

pub(crate) struct HostTypeRuntime {
    pub(crate) type_id: u64,
    pub(crate) template: Arc<HostDescriptor>,
}

pub(crate) struct PluginModuleInner {
    pub(crate) module_id: u64,
    _library: Arc<Library>,
    pub(crate) name: String,
    pub(crate) exports: Vec<PluginExportDef>,
    host_types: OnceLock<Vec<HostTypeRuntime>>,
}

impl PluginModuleInner {
    pub(crate) fn host_type(&self, type_id: u64) -> Option<&HostTypeRuntime> {
        self.host_types
            .get()
            .and_then(|types| types.iter().find(|runtime| runtime.type_id == type_id))
    }
}

/// A loaded, validated plugin module description. Cheap to clone; the
/// underlying library is loaded once per canonical path and stays resident.
#[derive(Clone)]
pub struct PluginModule {
    pub(crate) inner: Arc<PluginModuleInner>,
}

impl std::fmt::Debug for PluginModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginModule")
            .field("name", &self.inner.name)
            .field(
                "exports",
                &self.inner.exports.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

struct Registry {
    modules: HashMap<PathBuf, Arc<PluginModuleInner>>,
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry { modules: HashMap::new() }))
}

fn next_module_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

unsafe fn slice_from_raw<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: descriptor slices come from plugin-static metadata and are
        // checked non-null before this helper is called.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

fn descriptor_text(ptr: *const u8, len: usize) -> Result<String, ()> {
    if len > 0 && ptr.is_null() {
        return Err(());
    }
    // SAFETY: length checked; descriptor memory is plugin-static and valid
    // while the library remains loaded (process lifetime).
    let bytes = unsafe { slice_from_raw(ptr, len) };
    std::str::from_utf8(bytes).map(str::to_string).map_err(|_| ())
}

fn validate_plugin_type_namespaces<'a>(
    module_name: &str,
    export_names: impl Iterator<Item = &'a str>,
    host_type_names: impl Iterator<Item = &'a str>,
) -> Result<(), PluginLoadError> {
    let mut values: HashSet<&str> = HashSet::new();
    for name in export_names {
        values.insert(name);
    }
    for host in host_type_names {
        if values.contains(host) {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' declares host type '{}' with the same name as a value export",
                    module_name, host
                ),
            ));
        }
    }
    Ok(())
}

fn arity_from_abi(
    module_name: &str,
    export_name: &str,
    arity: LvArity,
) -> Result<Arity, PluginLoadError> {
    let invalid = || {
        PluginLoadError::new(
            "host",
            format!(
                "native module '{}' has invalid arity for export '{}'",
                module_name, export_name
            ),
        )
    };
    if !arity.is_valid() {
        return Err(invalid());
    }
    match arity.kind {
        LV_ARITY_EXACT => Ok(Arity::Exact(arity.min)),
        LV_ARITY_RANGE if arity.unbounded != 0 => Ok(Arity::Range(arity.min, None)),
        LV_ARITY_RANGE => Ok(Arity::Range(arity.min, Some(arity.max))),
        LV_ARITY_ANY => Ok(Arity::Any),
        _ => Err(invalid()),
    }
}

fn read_export_params(
    module_name: &str,
    export_name: &str,
    arity: Arity,
    raw: &LvExportDesc,
) -> Result<Vec<String>, PluginLoadError> {
    if raw.params_len == 0 {
        return Ok(Vec::new());
    }
    if raw.params_ptr.is_null() {
        return Err(PluginLoadError::new(
            "host",
            format!("native module '{}' export '{}' has null parameter table", module_name, export_name),
        ));
    }
    // SAFETY: plugin-static parameter array; validated entry-by-entry below.
    let raw_params = unsafe { std::slice::from_raw_parts(raw.params_ptr, raw.params_len) };
    let mut params = Vec::with_capacity(raw_params.len());
    for param in raw_params {
        let name = descriptor_text(param.name_ptr, param.name_len).map_err(|_| {
            PluginLoadError::new(
                "host",
                format!("native module '{}' export '{}' has invalid parameter name bytes", module_name, export_name),
            )
        })?;
        params.push(name);
    }
    levitas_core::host::validate_export_params(arity, &params).map_err(|msg| {
        PluginLoadError::new(
            "host",
            format!("native module '{}' export '{}' has invalid parameters: {}", module_name, export_name, msg),
        )
    })?;
    Ok(params)
}

fn read_host_type_def(
    module_name: &str,
    raw: &LvHostTypeDesc,
) -> Result<HostTypeDef, PluginLoadError> {
    let type_name = descriptor_text(raw.name_ptr, raw.name_len).map_err(|_| {
        PluginLoadError::new(
            "host",
            format!("native module '{}' has a host type with invalid name bytes", module_name),
        )
    })?;
    if type_name.is_empty() {
        return Err(PluginLoadError::new(
            "host",
            format!("native module '{}' declares a host type with an empty name", module_name),
        ));
    }
    if !is_valid_export_name(&type_name) {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' has invalid host type name '{}'",
                module_name, type_name
            ),
        ));
    }
    match raw.policy {
        LV_HOST_POLICY_TRANSFER | LV_HOST_POLICY_LOCAL | LV_HOST_POLICY_SHARED => {}
        other => {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' host type '{}' has invalid transfer policy {}",
                    module_name, type_name, other
                ),
            ));
        }
    }
    let mut methods = Vec::new();
    if raw.methods_len > 0 {
        if raw.methods_ptr.is_null() {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' host type '{}' has null method table",
                    module_name, type_name
                ),
            ));
        }
        // SAFETY: plugin metadata array supplied by the trusted plugin;
        // validated entry-by-entry below.
        let raws = unsafe { std::slice::from_raw_parts(raw.methods_ptr, raw.methods_len) };
        for method in raws {
            let name = descriptor_text(method.name_ptr, method.name_len).map_err(|_| {
                PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' has invalid method name bytes",
                        module_name, type_name
                    ),
                )
            })?;
            if method.kind > LV_HOST_METHOD_ASYNC {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' method '{}' has invalid kind {}",
                        module_name, type_name, name, method.kind
                    ),
                ));
            }
            if method.op_id == LV_OP_NONE {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' method '{}' has no operation id",
                        module_name, type_name, name
                    ),
                ));
            }
            let arity = arity_from_abi(module_name, &format!("{}.{}", type_name, name), method.arity)?;
            methods.push(HostMethodDef { name, kind: method.kind, arity, op_id: method.op_id });
        }
    }
    let mut properties = Vec::new();
    if raw.properties_len > 0 {
        if raw.properties_ptr.is_null() {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' host type '{}' has null property table",
                    module_name, type_name
                ),
            ));
        }
        // SAFETY: plugin metadata array supplied by the trusted plugin.
        let raws = unsafe { std::slice::from_raw_parts(raw.properties_ptr, raw.properties_len) };
        for property in raws {
            let name = descriptor_text(property.name_ptr, property.name_len).map_err(|_| {
                PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' has invalid property name bytes",
                        module_name, type_name
                    ),
                )
            })?;
            if property.op_id == LV_OP_NONE {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' property '{}' has no operation id",
                        module_name, type_name, name
                    ),
                ));
            }
            properties.push(HostPropertyDef { name, op_id: property.op_id });
        }
    }
    if raw.step_op != LV_OP_NONE && methods.iter().any(|m| m.name == "next") {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' host type '{}' declares method 'next' which collides with its iterator hook",
                module_name, type_name
            ),
        ));
    }
    if raw.close_op != LV_OP_NONE && methods.iter().any(|m| m.name == "close") {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' host type '{}' declares method 'close' which collides with its close hook",
                module_name, type_name
            ),
        ));
    }
    let has_eq = raw.eq_op != LV_OP_NONE;
    let has_hash = raw.hash_op != LV_OP_NONE;
    if has_eq != has_hash {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' host type '{}' declares incomplete value equality",
                module_name, type_name
            ),
        ));
    }
    let has_transfer = raw.transfer_op != LV_OP_NONE;
    let has_restore = raw.restore_op != LV_OP_NONE;
    match raw.policy {
        LV_HOST_POLICY_TRANSFER => {
            if !has_transfer || !has_restore {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' declares Transfer policy without transfer and restore operations",
                        module_name, type_name
                    ),
                ));
            }
        }
        LV_HOST_POLICY_LOCAL | LV_HOST_POLICY_SHARED => {
            if has_transfer || has_restore {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}' declares transfer operations without Transfer policy",
                        module_name, type_name
                    ),
                ));
            }
        }
        _ => unreachable!("transfer policy was validated above"),
    }
    Ok(HostTypeDef {
        type_id: raw.type_id,
        name: type_name,
        policy: raw.policy,
        state_drop: raw.state_drop,
        dispatch: raw.dispatch,
        methods,
        properties,
        display_op: raw.display_op,
        eq_op: raw.eq_op,
        hash_op: raw.hash_op,
        step_op: raw.step_op,
        close_op: raw.close_op,
        transfer_op: raw.transfer_op,
        restore_op: raw.restore_op,
    })
}

impl PluginModule {
    /// Load and validate a plugin shared library for module_name.
    pub fn load(path: &Path, module_name: &str) -> Result<PluginModule, PluginLoadError> {
        if module_name == "std"
            || module_name.contains('.')
            || !is_valid_export_name(module_name)
        {
            return Err(PluginLoadError::new(
                "host",
                format!("invalid dynamic plugin module name '{}'", module_name),
            ));
        }
        let canonical = std::fs::canonicalize(path).map_err(|e| {
            PluginLoadError::new(
                "io",
                format!(
                    "cannot load native module '{}' ({}): {}",
                    module_name,
                    path.display(),
                    e
                ),
            )
        })?;
        let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.modules.get(&canonical) {
            if existing.name != module_name {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' descriptor declares module name '{}'",
                        module_name, existing.name
                    ),
                ));
            }
            return Ok(PluginModule { inner: existing.clone() });
        }

        let library = Arc::new(Library::open(&canonical).map_err(|e| {
            PluginLoadError::new(
                "io",
                format!(
                    "cannot load native module '{}' ({}): {}",
                    module_name,
                    path.display(),
                    e
                ),
            )
        })?);

        let symbol = unsafe { library.symbol(LV_PLUGIN_ENTRY_SYMBOL) }.map_err(|e| {
            PluginLoadError::new(
                "host",
                format!(
                    "cannot load native module '{}' ({}): {}",
                    module_name,
                    path.display(),
                    e
                ),
            )
        })?;
        // SAFETY: the symbol is the plugin's documented entry point with
        // signature LvEntryFn (SPEC 10.8).
        let entry: LvEntryFn =
            unsafe { std::mem::transmute::<*mut core::ffi::c_void, LvEntryFn>(symbol) };

        // SAFETY: zeroed is a valid initial state for the raw C descriptor
        // fields. The plugin entry fills it before returning LV_OK.
        let mut desc: LvModuleDesc = unsafe { std::mem::zeroed() };
        // SAFETY: HOST_API is a static table valid for process lifetime.
        let status = entry(&host::HOST_API as *const LvHostApi, &mut desc);
        if status != LV_OK {
            if status == LV_ERR_ABI {
                let plugin_abi = desc.abi_version;
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' has incompatible ABI (plugin ABI {}, host ABI {})",
                        module_name, plugin_abi, LV_ABI_VERSION
                    ),
                ));
            }
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' entry point failed (status {})",
                    module_name, status
                ),
            ));
        }

        if desc.struct_size < std::mem::size_of::<LvModuleDesc>() {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' has incompatible ABI (descriptor size {}, expected at least {})",
                    module_name,
                    desc.struct_size,
                    std::mem::size_of::<LvModuleDesc>()
                ),
            ));
        }
        if desc.abi_version != LV_ABI_VERSION {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' has incompatible ABI (plugin ABI {}, host ABI {})",
                    module_name, desc.abi_version, LV_ABI_VERSION
                ),
            ));
        }

        let declared_name = descriptor_text(desc.name_ptr, desc.name_len).map_err(|_| {
            PluginLoadError::new(
                "host",
                format!("native module '{}' has invalid module name bytes", module_name),
            )
        })?;
        if declared_name != module_name {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' descriptor declares module name '{}'",
                    module_name, declared_name
                ),
            ));
        }

        let mut exports = Vec::new();
        if desc.exports_len > 0 {
            if desc.exports_ptr.is_null() {
                return Err(PluginLoadError::new(
                    "host",
                    format!("native module '{}' has invalid export table", module_name),
                ));
            }
            // SAFETY: plugin-static export array validated entry-by-entry.
            let raw_exports = unsafe { std::slice::from_raw_parts(desc.exports_ptr, desc.exports_len) };
            let mut seen: HashSet<String> = HashSet::with_capacity(raw_exports.len());
            for export in raw_exports {
                let export_name = descriptor_text(export.name_ptr, export.name_len).map_err(|_| {
                    PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' has an export with invalid name bytes",
                            module_name
                        ),
                    )
                })?;
                if !is_valid_export_name(&export_name) {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' has invalid export name '{}'",
                            module_name, export_name
                        ),
                    ));
                }
                if !seen.insert(export_name.clone()) {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' has duplicate export '{}'",
                            module_name, export_name
                        ),
                    ));
                }
                match export.kind {
                    LV_EXPORT_FUNCTION => {
                        let Some(func) = export.func else {
                            return Err(PluginLoadError::new(
                                "host",
                                format!(
                                    "native module '{}' function export '{}' has no entry point",
                                    module_name, export_name
                                ),
                            ));
                        };
                        let arity = arity_from_abi(module_name, &export_name, export.arity)?;
                        let params = read_export_params(module_name, &export_name, arity, export)?;
                        exports.push(PluginExportDef {
                            name: export_name,
                            arity,
                            params,
                            kind: PluginExportImplKind::Function(func),
                        });
                    }
                    LV_EXPORT_ASYNC_FUNCTION => {
                        let Some(func) = export.async_func else {
                            return Err(PluginLoadError::new(
                                "host",
                                format!(
                                    "native module '{}' async function export '{}' has no producer",
                                    module_name, export_name
                                ),
                            ));
                        };
                        let arity = arity_from_abi(module_name, &export_name, export.arity)?;
                        let params = read_export_params(module_name, &export_name, arity, export)?;
                        exports.push(PluginExportDef {
                            name: export_name,
                            arity,
                            params,
                            kind: PluginExportImplKind::AsyncFunction(func),
                        });
                    }
                    LV_EXPORT_CONSTANT => {
                        let Some(maker) = export.make_constant else {
                            return Err(PluginLoadError::new(
                                "host",
                                format!(
                                    "native module '{}' constant export '{}' has no factory",
                                    module_name, export_name
                                ),
                            ));
                        };
                        exports.push(PluginExportDef {
                            name: export_name,
                            arity: Arity::Any,
                            params: Vec::new(),
                            kind: PluginExportImplKind::Constant(maker),
                        });
                    }
                    other => {
                        return Err(PluginLoadError::new(
                            "host",
                            format!(
                                "native module '{}' export '{}' has unsupported kind {}",
                                module_name, export_name, other
                            ),
                        ));
                    }
                }
            }
        }

        let mut host_type_defs: Vec<HostTypeDef> = Vec::new();
        if desc.host_types_len > 0 {
            if desc.host_types_ptr.is_null() {
                return Err(PluginLoadError::new(
                    "host",
                    format!("native module '{}' has invalid host type table", module_name),
                ));
            }
            // SAFETY: plugin-static host type array validated during copying.
            let raw_types =
                unsafe { std::slice::from_raw_parts(desc.host_types_ptr, desc.host_types_len) };
            let mut seen_ids = HashSet::new();
            let mut seen_names = HashSet::new();
            for raw in raw_types {
                let def = read_host_type_def(module_name, raw)?;
                if !seen_ids.insert(def.type_id) {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' declares duplicate host type id {}",
                            module_name, def.type_id
                        ),
                    ));
                }
                if !seen_names.insert(def.name.clone()) {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' declares duplicate host type '{}'",
                            module_name, def.name
                        ),
                    ));
                }
                host_type_defs.push(def);
            }
        }
        validate_plugin_type_namespaces(
            module_name,
            exports.iter().map(|export| export.name.as_str()),
            host_type_defs.iter().map(|def| def.name.as_str()),
        )?;

        let inner = Arc::new(PluginModuleInner {
            module_id: next_module_id(),
            _library: library,
            name: module_name.to_string(),
            exports,
            host_types: OnceLock::new(),
        });
        let mut runtimes = Vec::with_capacity(host_type_defs.len());
        for def in &host_type_defs {
            let runtime = host::build_host_type_template(&inner, def).map_err(|e| {
                PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' host type '{}': {}",
                        module_name, def.name, e.message()
                    ),
                )
            })?;
            runtimes.push(runtime);
        }
        let _ = inner.host_types.set(runtimes);
        guard.modules.insert(canonical, inner.clone());
        Ok(PluginModule { inner })
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    pub fn export_names(&self) -> Vec<String> {
        self.inner.exports.iter().map(|export| export.name.clone()).collect()
    }

    /// Typed export metadata in declaration order (used by the compile gate to
    /// build checked native-module interfaces without executing plugin code).
    pub fn exports(&self) -> Vec<PluginExportInfo> {
        self.inner
            .exports
            .iter()
            .map(|export| PluginExportInfo {
                name: export.name.clone(),
                kind: match export.kind {
                    PluginExportImplKind::Function(_) => PluginExportKind::Function,
                    PluginExportImplKind::AsyncFunction(_) => PluginExportKind::AsyncFunction,
                    PluginExportImplKind::Constant(_) => PluginExportKind::Constant,
                },
                arity: export.arity,
                params: export.params.clone(),
            })
            .collect()
    }

    /// Declared host type metadata in declaration order.
    pub fn host_types(&self) -> Vec<PluginHostTypeInfo> {
        self.inner
            .host_types
            .get()
            .map(|types| {
                types
                    .iter()
                    .map(|runtime| {
                        let template = &runtime.template;
                        let methods = template
                            .method_names()
                            .into_iter()
                            .filter_map(|name| {
                                template.method(&name).map(|info| PluginHostMethodInfo {
                                    name: info.name,
                                    arity: info.arity,
                                    kind: match info.kind {
                                        levitas_core::host::MethodKind::ReadOnly => {
                                            PluginHostMethodKind::ReadOnly
                                        }
                                        levitas_core::host::MethodKind::Mutating => {
                                            PluginHostMethodKind::Mutating
                                        }
                                        levitas_core::host::MethodKind::Async => {
                                            PluginHostMethodKind::Async
                                        }
                                    },
                                })
                            })
                            .collect();
                        PluginHostTypeInfo {
                            name: template.name().to_string(),
                            methods,
                            properties: template.property_names(),
                            is_iterator: template.is_iterator(),
                            has_close: template.has_close(),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Materialize this module's exports once for one interpreter/isolate.
    pub fn instantiate(
        &self,
        host_ctx: &mut dyn HostContext,
    ) -> Result<Vec<PluginExport>, HostError> {
        let mut out = Vec::with_capacity(self.inner.exports.len());
        for export in &self.inner.exports {
            let qualified = format!("{}.{}", self.inner.name, export.name);
            match export.kind {
                PluginExportImplKind::Function(func) => {
                    let module: Arc<PluginModuleInner> = self.inner.clone();
                    let qualified_for_closure = qualified.clone();
                    let closure = NativeClosure::new(move |ctx, args| {
                        host::invoke_native_export(
                            func,
                            &qualified_for_closure,
                            module.as_ref(),
                            ctx,
                            args,
                        )
                    });
                    out.push(PluginExport::Function {
                        name: export.name.clone(),
                        arity: export.arity,
                        params: export.params.clone(),
                        closure,
                    });
                }
                PluginExportImplKind::AsyncFunction(func) => {
                    let module: Arc<PluginModuleInner> = self.inner.clone();
                    let qualified_for_closure = qualified.clone();
                    let closure = NativeAsyncClosure::new(move |ctx, args| {
                        host::invoke_async_export(
                            func,
                            &qualified_for_closure,
                            &module,
                            ctx,
                            args,
                        )
                    });
                    out.push(PluginExport::AsyncFunction {
                        name: export.name.clone(),
                        arity: export.arity,
                        params: export.params.clone(),
                        closure,
                    });
                }
                PluginExportImplKind::Constant(maker) => {
                    let value =
                        host::invoke_const_export(maker, &qualified, self.inner.clone(), host_ctx)?;
                    out.push(PluginExport::Constant { name: export.name.clone(), value });
                }
            }
        }
        Ok(out)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_type_and_value_export_names_must_not_collide() {
        let err = validate_plugin_type_namespaces(
            "plug",
            ["make", "counter"].into_iter(),
            ["counter"].into_iter(),
        )
        .expect_err("colliding names must be rejected");
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("host type 'counter'"), "{}", err.message());
        assert!(err.message().contains("same name as a value export"), "{}", err.message());
        validate_plugin_type_namespaces(
            "plug",
            ["make"].into_iter(),
            ["counter"].into_iter(),
        )
        .expect("distinct names are valid");
    }

    extern "C" fn dummy_drop(_: *mut core::ffi::c_void) {}
    extern "C" fn dummy_dispatch(
        _: *mut LvContext,
        _: u32,
        _: u64,
        _: u64,
        _: *mut core::ffi::c_void,
        _: *mut core::ffi::c_void,
        _: *const LvHandle,
        _: usize,
        _: *mut core::ffi::c_void,
    ) -> LvStatus {
        LV_OK
    }

    fn raw_type(
        name: &'static [u8],
        methods: &[LvHostMethodDesc],
        step_op: u64,
        close_op: u64,
    ) -> LvHostTypeDesc {
        LvHostTypeDesc {
            type_id: 1,
            name_ptr: name.as_ptr(),
            name_len: name.len(),
            policy: LV_HOST_POLICY_LOCAL,
            _reserved: 0,
            state_drop: dummy_drop,
            dispatch: dummy_dispatch,
            methods_ptr: methods.as_ptr(),
            methods_len: methods.len(),
            properties_ptr: std::ptr::null(),
            properties_len: 0,
            display_op: LV_OP_NONE,
            eq_op: LV_OP_NONE,
            hash_op: LV_OP_NONE,
            step_op,
            close_op,
            transfer_op: LV_OP_NONE,
            restore_op: LV_OP_NONE,
        }
    }

    fn raw_method(name: &'static [u8], op_id: u64) -> LvHostMethodDesc {
        LvHostMethodDesc {
            name_ptr: name.as_ptr(),
            name_len: name.len(),
            kind: LV_HOST_METHOD_READ_ONLY,
            _reserved: 0,
            arity: LvArity::exact(0),
            op_id,
        }
    }

    #[test]
    fn host_type_protocol_method_collisions_are_rejected_by_metadata_validation() {
        let methods = [raw_method(b"next", 1)];
        let raw = raw_type(b"thing", &methods, 2, LV_OP_NONE);
        let err = match read_host_type_def("plug", &raw) {
            Ok(_) => panic!("iterator+next collision must be rejected"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("method 'next'"), "{}", err.message());
        assert!(err.message().contains("iterator hook"), "{}", err.message());

        let methods = [raw_method(b"close", 3)];
        let raw = raw_type(b"thing", &methods, LV_OP_NONE, 4);
        let err = match read_host_type_def("plug", &raw) {
            Ok(_) => panic!("close+close collision must be rejected"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("method 'close'"), "{}", err.message());
        assert!(err.message().contains("close hook"), "{}", err.message());
    }
}
