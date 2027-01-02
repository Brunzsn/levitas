//! Plugin library loading, descriptor validation, and per-interpreter
//! export instantiation (SPEC 10.8).

use crate::host;
use crate::platform::Library;
use levitas_abi::*;
use levitas_core::host::{
    is_builtin_host_type_name, is_valid_export_name, Arity, HostContext, HostDescriptor, HostError,
    NativeAsyncClosure, NativeCallableSig, NativeClosure, NativeFunctionType, NativeParam,
    NativeType, NativeVariadic,
};
use levitas_core::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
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
    /// Checked function signature for function/async exports; None = any.
    pub sig: Option<NativeCallableSig>,
    /// Checked value type for constant exports; None = any.
    pub ty: Option<NativeType>,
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
    /// Checked method signature; None = any.
    pub sig: Option<NativeCallableSig>,
}

/// Public metadata for one plugin-declared host type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginHostTypeInfo {
    pub name: String,
    pub methods: Vec<PluginHostMethodInfo>,
    pub properties: Vec<String>,
    /// Checked property value types (absent entries remain any).
    pub property_types: BTreeMap<String, NativeType>,
    /// Checked iterator element type; None = any.
    pub iterator_item: Option<NativeType>,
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
    pub(crate) sig: Option<NativeCallableSig>,
    pub(crate) ty: Option<NativeType>,
    pub(crate) kind: PluginExportImplKind,
}

pub(crate) struct HostMethodDef {
    pub(crate) name: String,
    pub(crate) kind: u32,
    pub(crate) arity: Arity,
    pub(crate) op_id: u64,
    pub(crate) sig: Option<NativeCallableSig>,
}

pub(crate) struct HostPropertyDef {
    pub(crate) name: String,
    pub(crate) op_id: u64,
    pub(crate) ty: Option<NativeType>,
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
    pub(crate) iterator_item: Option<NativeType>,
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
    let parsed = match arity.kind {
        LV_ARITY_EXACT => Arity::Exact(arity.min),
        LV_ARITY_RANGE if arity.unbounded != 0 => Arity::Range(arity.min, None),
        LV_ARITY_RANGE => Arity::Range(arity.min, Some(arity.max)),
        LV_ARITY_ANY => Arity::Any,
        _ => return Err(invalid()),
    };
    parsed.validate().map_err(|err| {
        PluginLoadError::new(
            "host",
            format!(
                "native module '{}' has invalid arity for export '{}': {}",
                module_name,
                export_name,
                err.message()
            ),
        )
    })?;
    Ok(parsed)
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
    if raw.params_len > levitas_core::host::MAX_ARITY {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' export '{}' declares {} parameter name(s) (maximum supported arity {})",
                module_name,
                export_name,
                raw.params_len,
                levitas_core::host::MAX_ARITY
            ),
        ));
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

fn read_type_desc(
    module_name: &str,
    context: &str,
    raw: *const LvTypeDesc,
    depth: usize,
) -> Result<NativeType, PluginLoadError> {
    if depth > 64 {
        return Err(PluginLoadError::new(
            "host",
            format!("native module '{}' {} type metadata is too deeply nested", module_name, context),
        ));
    }
    if raw.is_null() {
        return Err(PluginLoadError::new(
            "host",
            format!("native module '{}' {} has a null type descriptor", module_name, context),
        ));
    }
    // SAFETY: trusted plugin descriptor memory validated recursively below.
    let desc = unsafe { &*raw };
    let child = |what: &str, ptr: *const LvTypeDesc| {
        if ptr.is_null() {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' {} type '{}' is missing its {} type",
                    module_name, context, desc.kind, what
                ),
            ));
        }
        read_type_desc(module_name, context, ptr, depth + 1)
    };
    let ty = match desc.kind {
        LV_TYPE_NONE => NativeType::None,
        LV_TYPE_BOOL => NativeType::Bool,
        LV_TYPE_INT => NativeType::Int,
        LV_TYPE_FLOAT => NativeType::Float,
        LV_TYPE_STRING => NativeType::String,
        LV_TYPE_BYTES => NativeType::Bytes,
        LV_TYPE_ERROR => NativeType::Error,
        LV_TYPE_NEVER => NativeType::Never,
        LV_TYPE_ANY => NativeType::Any,
        LV_TYPE_LIST => NativeType::list(child("element", desc.elem)?),
        LV_TYPE_TASK => NativeType::task(child("element", desc.elem)?),
        LV_TYPE_CHANNEL => NativeType::channel(child("element", desc.elem)?),
        LV_TYPE_CELL => NativeType::cell(child("element", desc.elem)?),
        LV_TYPE_ITERATOR => NativeType::iterator(child("element", desc.elem)?),
        LV_TYPE_OPTIONAL => NativeType::optional(child("element", desc.elem)?),
        LV_TYPE_MAP => NativeType::map(
            child("key", desc.key)?,
            child("value", desc.value)?,
        ),
        LV_TYPE_HOST => {
            let name = descriptor_text(desc.name_ptr, desc.name_len).map_err(|_| {
                PluginLoadError::new(
                    "host",
                    format!("native module '{}' {} has invalid host type name bytes", module_name, context),
                )
            })?;
            if !is_valid_export_name(&name) {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' {} has invalid host type name '{}'",
                        module_name, context, name
                    ),
                ));
            }
            NativeType::host(name)
        }
        LV_TYPE_FUNCTION => {
            let unknown_flags =
                desc.flags & !(LV_TYPE_FLAG_ASYNC | LV_TYPE_FLAG_ALLOW_KEYWORDS);
            if unknown_flags != 0 {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' {} function type has unknown flags {}",
                        module_name, context, unknown_flags
                    ),
                ));
            }
            let mut params = Vec::new();
            if desc.params_len > levitas_core::host::MAX_ARITY {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' {} function type declares {} parameter type(s) (maximum supported arity {})",
                        module_name,
                        context,
                        desc.params_len,
                        levitas_core::host::MAX_ARITY
                    ),
                ));
            }
            if desc.params_len > 0 {
                if desc.params.is_null() {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' {} function type has a null parameter type table",
                            module_name, context
                        ),
                    ));
                }
                if desc.required > desc.params_len {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' {} function type requires {} of {} parameter types",
                            module_name, context, desc.required, desc.params_len
                        ),
                    ));
                }
                // SAFETY: plugin-static array validated entry-by-entry.
                let raw_params =
                    unsafe { std::slice::from_raw_parts(desc.params, desc.params_len) };
                params.reserve(raw_params.len());
                for (index, param) in raw_params.iter().enumerate() {
                    let ty = read_type_desc(
                        module_name,
                        context,
                        param as *const LvTypeDesc,
                        depth + 1,
                    )?;
                    params.push(NativeParam {
                        name: None,
                        ty,
                        optional: index >= desc.required,
                    });
                }
            } else if desc.required != 0 {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' {} function type requires parameters without types",
                        module_name, context
                    ),
                ));
            }
            let variadic = if desc.variadic.is_null() {
                None
            } else {
                if desc.variadic_min > levitas_core::host::MAX_ARITY {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' {} function type has invalid variadic minimum {} (maximum supported arity {})",
                            module_name,
                            context,
                            desc.variadic_min,
                            levitas_core::host::MAX_ARITY
                        ),
                    ));
                }
                let ty = read_type_desc(module_name, context, desc.variadic, depth + 1)?;
                Some(NativeVariadic {
                    name: None,
                    ty,
                    min: desc.variadic_min,
                })
            };
            let ret = if desc.ret.is_null() {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' {} function type is missing its return type",
                        module_name, context
                    ),
                ));
            } else {
                read_type_desc(module_name, context, desc.ret, depth + 1)?
            };
            NativeType::function(NativeFunctionType {
                params,
                ret,
                is_async: desc.flags & LV_TYPE_FLAG_ASYNC != 0,
                variadic,
                allow_keywords: desc.flags & LV_TYPE_FLAG_ALLOW_KEYWORDS != 0,
            })
        }
        other => {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' {} has unknown type descriptor kind {}",
                    module_name, context, other
                ),
            ));
        }
    };
    Ok(ty)
}

fn read_optional_value_type(
    module_name: &str,
    context: &str,
    raw: *const LvTypeDesc,
) -> Result<Option<NativeType>, PluginLoadError> {
    if raw.is_null() {
        return Ok(None);
    }
    let ty = read_type_desc(module_name, context, raw, 0)?;
    Ok(Some(ty))
}

fn callable_sig_from_function(
    module_name: &str,
    context: &str,
    ft: &NativeFunctionType,
) -> Result<NativeCallableSig, PluginLoadError> {
    let invalid = |msg: &str| {
        PluginLoadError::new(
            "host",
            format!("native module '{}' {} has invalid type signature: {}", module_name, context, msg),
        )
    };
    if ft.variadic.is_some() && !ft.params.is_empty() {
        return Err(invalid(
            "cannot combine fixed parameter types with a variadic type",
        ));
    }
    let sig = NativeCallableSig {
        params: ft.params.iter().map(|p| p.ty.clone()).collect(),
        variadic: ft.variadic.as_ref().map(|v| v.ty.clone()),
        ret: ft.ret.clone(),
    };
    sig.validate().map_err(|msg| invalid(&msg))?;
    Ok(sig)
}

fn read_callable_signature(
    module_name: &str,
    context: &str,
    raw: *const LvTypeDesc,
    arity: Arity,
) -> Result<Option<NativeCallableSig>, PluginLoadError> {
    if raw.is_null() {
        return Ok(None);
    }
    let ty = read_type_desc(module_name, context, raw, 0)?;
    let NativeType::Function(ft) = ty else {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' {} type signature must be a function type",
                module_name, context
            ),
        ));
    };
    let sig = callable_sig_from_function(module_name, context, &ft)?;
    sig.validate_for_arity(arity).map_err(|msg| {
        PluginLoadError::new(
            "host",
            format!("native module '{}' {} has invalid type signature: {}", module_name, context, msg),
        )
    })?;
    Ok(Some(sig))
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
    // Built-in host type names are reserved for the language's built-in host
    // types: a plugin host type reusing one would collide with the built-in
    // type when unqualified typed metadata resolves `LV_TYPE_HOST` names.
    if is_builtin_host_type_name(&type_name) {
        return Err(PluginLoadError::new(
            "host",
            format!(
                "native module '{}' host type '{}' is reserved for a built-in host type",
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
            let context = format!("{}.{}", type_name, name);
            let arity = arity_from_abi(module_name, &context, method.arity)?;
            let sig = read_callable_signature(module_name, &context, method.signature, arity)?;
            methods.push(HostMethodDef {
                name,
                kind: method.kind,
                arity,
                op_id: method.op_id,
                sig,
            });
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
            let context = format!("{}.{} property", type_name, name);
            let ty = read_optional_value_type(module_name, &context, property.ty)?;
            properties.push(HostPropertyDef { name, op_id: property.op_id, ty });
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
    let iterator_item = read_optional_value_type(
        module_name,
        &format!("{} iterator item", type_name),
        raw.iterator_item,
    )?;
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
        iterator_item,
    })
}

impl PluginModule {
    /// Load and validate a plugin shared library for module_name.
    pub fn load(path: &Path, module_name: &str) -> Result<PluginModule, PluginLoadError> {
        Self::load_impl(path, module_name, Some(module_name))
    }

    /// Load and validate a plugin shared library without requiring the ABI
    /// descriptor module name up front. `display_name` is used in load error
    /// messages (for plugin-qualified module names such as `json._sys`).
    pub fn load_with_display(
        path: &Path,
        display_name: &str,
    ) -> Result<PluginModule, PluginLoadError> {
        Self::load_impl(path, display_name, None)
    }

    fn load_impl(
        path: &Path,
        module_name: &str,
        expected: Option<&str>,
    ) -> Result<PluginModule, PluginLoadError> {
        if let Some(expected) = expected {
            if expected == "std"
                || expected.contains('.')
                || !is_valid_export_name(expected)
            {
                return Err(PluginLoadError::new(
                    "host",
                    format!("invalid dynamic plugin module name '{}'", expected),
                ));
            }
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
            if let Some(expected) = expected {
                if existing.name != expected {
                    return Err(PluginLoadError::new(
                        "host",
                        format!(
                            "native module '{}' descriptor declares module name '{}'",
                            expected, existing.name
                        ),
                    ));
                }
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
        // Catch any unwind escaping a non-SDK entry implementation so a
        // plugin setup panic becomes a load error instead of unwinding host
        // loading code.
        let status = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            entry(&host::HOST_API as *const LvHostApi, &mut desc)
        })) {
            Ok(status) => status,
            Err(_) => {
                return Err(PluginLoadError::new(
                    "host",
                    format!("native module '{}' entry point panicked", module_name),
                ));
            }
        };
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
        if declared_name == "std" || !is_valid_export_name(&declared_name) {
            return Err(PluginLoadError::new(
                "host",
                format!(
                    "native module '{}' descriptor declares invalid module name '{}'",
                    module_name, declared_name
                ),
            ));
        }
        if let Some(expected) = expected {
            if declared_name != expected {
                return Err(PluginLoadError::new(
                    "host",
                    format!(
                        "native module '{}' descriptor declares module name '{}'",
                        expected, declared_name
                    ),
                ));
            }
        }
        let module_name = declared_name.as_str();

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
                        let sig = read_callable_signature(module_name, &export_name, export.ty, arity)?;
                        exports.push(PluginExportDef {
                            name: export_name,
                            arity,
                            params,
                            sig,
                            ty: None,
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
                        let sig = read_callable_signature(module_name, &export_name, export.ty, arity)?;
                        exports.push(PluginExportDef {
                            name: export_name,
                            arity,
                            params,
                            sig,
                            ty: None,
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
                        let ty = read_optional_value_type(
                            module_name,
                            &format!("constant export '{}'", export_name),
                            export.ty,
                        )?;
                        exports.push(PluginExportDef {
                            name: export_name,
                            arity: Arity::Any,
                            params: Vec::new(),
                            sig: None,
                            ty,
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
                sig: export.sig.clone(),
                ty: export.ty.clone(),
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
                                    sig: info.sig,
                                })
                            })
                            .collect();
                        PluginHostTypeInfo {
                            name: template.name().to_string(),
                            methods,
                            properties: template.property_names(),
                            property_types: template.property_types(),
                            iterator_item: template.iterator_item().cloned(),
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
    fn arity_metadata_bounds_are_validated() {
        use levitas_core::host::MAX_ARITY;

        assert_eq!(
            arity_from_abi("plug", "f", LvArity::exact(2)).expect("valid exact arity"),
            Arity::Exact(2)
        );
        assert_eq!(
            arity_from_abi("plug", "f", LvArity::range(0, Some(1))).expect("valid bounded range"),
            Arity::Range(0, Some(1))
        );
        assert_eq!(
            arity_from_abi("plug", "f", LvArity::range(1, None)).expect("valid open range"),
            Arity::Range(1, None)
        );
        assert_eq!(
            arity_from_abi("plug", "f", LvArity::any()).expect("valid variadic arity"),
            Arity::Any
        );
        assert_eq!(
            arity_from_abi("plug", "f", LvArity::exact(MAX_ARITY)).expect("boundary exact arity"),
            Arity::Exact(MAX_ARITY)
        );

        let oversized = [
            LvArity::exact(1_000_000_000),
            LvArity::range(0, Some(usize::MAX)),
            LvArity::range(MAX_ARITY + 1, None),
        ];
        for arity in oversized {
            let err = arity_from_abi("plug", "huge", arity).expect_err("oversized arity must fail");
            assert_eq!(err.kind(), "host");
            assert!(err.message().contains("invalid arity for export 'huge'"), "{}", err.message());
            assert!(err.message().contains("exceeds maximum supported arity"), "{}", err.message());
        }

        // Host type methods go through the same arity validation.
        let mut method = raw_method(b"bad", 1);
        method.arity = LvArity::range(0, Some(usize::MAX));
        let methods = [method];
        let raw = raw_type(b"thing", &methods, LV_OP_NONE, LV_OP_NONE);
        let err = match read_host_type_def("plug", &raw) {
            Ok(_) => panic!("oversized method arity must fail"),
            Err(err) => err,
        };
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("thing.bad"), "{}", err.message());
        assert!(err.message().contains("exceeds maximum supported arity"), "{}", err.message());

        // Variadic minimum metadata in function type descriptors is bounded too.
        let int_ty = LvTypeDesc::leaf(LV_TYPE_INT);
        let mut fn_ty = LvTypeDesc::leaf(LV_TYPE_FUNCTION);
        fn_ty.variadic = &int_ty;
        fn_ty.variadic_min = MAX_ARITY + 1;
        fn_ty.ret = &int_ty;
        let err = read_type_desc("plug", "callback", &fn_ty, 0)
            .expect_err("oversized variadic minimum must fail");
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("variadic minimum"), "{}", err.message());
        assert!(err.message().contains("maximum supported arity"), "{}", err.message());
        fn_ty.variadic_min = MAX_ARITY;
        assert!(read_type_desc("plug", "callback", &fn_ty, 0).is_ok());

        // Parameter-name/type counts are bounded by the same arity limit.
        let mut fn_ty = LvTypeDesc::leaf(LV_TYPE_FUNCTION);
        fn_ty.params_len = MAX_ARITY + 1;
        fn_ty.ret = &int_ty;
        let err = read_type_desc("plug", "callback", &fn_ty, 0)
            .expect_err("oversized parameter type table must fail");
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("parameter type(s)"), "{}", err.message());
        assert!(err.message().contains("maximum supported arity"), "{}", err.message());

        let raw = LvExportDesc {
            name_ptr: b"huge".as_ptr(),
            name_len: 4,
            kind: LV_EXPORT_FUNCTION,
            arity: LvArity::any(),
            func: None,
            async_func: None,
            make_constant: None,
            params_ptr: std::ptr::null(),
            params_len: MAX_ARITY + 1,
            ty: std::ptr::null(),
        };
        let err = read_export_params("plug", "huge", Arity::Any, &raw)
            .expect_err("oversized parameter name table must fail");
        assert_eq!(err.kind(), "host");
        assert!(err.message().contains("parameter name(s)"), "{}", err.message());
        assert!(err.message().contains("maximum supported arity"), "{}", err.message());
    }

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
            iterator_item: std::ptr::null(),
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
            signature: std::ptr::null(),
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

    #[test]
    fn host_type_reserved_builtin_names_are_rejected_by_metadata_validation() {
        let names: [&'static [u8]; 4] =
            [b"file", b"process", b"process_input", b"process_output"];
        for name in names {
            let raw = raw_type(name, &[], LV_OP_NONE, LV_OP_NONE);
            let err = match read_host_type_def("plug", &raw) {
                Ok(_) => panic!("reserved built-in host type name must be rejected"),
                Err(err) => err,
            };
            let name = std::str::from_utf8(name).expect("utf8 name");
            assert_eq!(err.kind(), "host");
            assert!(
                err.message().contains("plug")
                    && err.message().contains(&format!("host type '{name}'"))
                    && err.message().contains("reserved for a built-in host type"),
                "{}",
                err.message()
            );
        }
        let raw = raw_type(b"counter", &[], LV_OP_NONE, LV_OP_NONE);
        read_host_type_def("plug", &raw).expect("non-reserved host type name is accepted");
    }
}