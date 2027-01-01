//! Native function value types, exports, validation, and native module descriptors.

use super::*;

pub type NativeFn = fn(&mut dyn HostContext, &[Value]) -> NativeResult;

pub type NativeInitFn = fn(&mut dyn HostContext) -> Result<Vec<NativeExport>, HostError>;

/// Owned Rust callable for a dynamically loaded native export (SPEC
/// 10.8): captures the plugin export binding while presenting the same
/// `HostContext`/`Value` call contract as a static `NativeFn`. Closures
/// are per-interpreter values. A transfer snapshot carries the thread-safe
/// (`Send + Sync`) closure so the default same-process resolver can rebuild
/// an equivalent callable, while executor resolvers normally rebind by
/// module/export identity to fresh destination instances.
#[derive(Clone)]
pub struct NativeClosure(Arc<dyn Fn(&mut dyn HostContext, &[Value]) -> NativeResult + Send + Sync>);

impl NativeClosure {
    pub fn new<F>(func: F) -> Self
    where
        F: Fn(&mut dyn HostContext, &[Value]) -> NativeResult + Send + Sync + 'static,
    {
        NativeClosure(Arc::new(func))
    }
    pub fn call(&self, ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
        (self.0)(ctx, args)
    }
}

impl std::fmt::Debug for NativeClosure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeClosure(..)")
    }
}

/// Owned async producer for a dynamically loaded native export or host
/// type method (SPEC 10.8): runs at lazy-task start and returns either an
/// immediate result or a pending host operation. Like `NativeClosure`, the
/// closure is thread-safe so transfer snapshots can carry and rebuild it.
#[derive(Clone)]
pub struct NativeAsyncClosure(
    Arc<dyn Fn(&mut dyn HostContext, &[Value]) -> Result<AsyncNativeStart, HostError> + Send + Sync>,
);

impl NativeAsyncClosure {
    pub fn new<F>(func: F) -> Self
    where
        F: Fn(&mut dyn HostContext, &[Value]) -> Result<AsyncNativeStart, HostError> + Send + Sync + 'static,
    {
        NativeAsyncClosure(Arc::new(func))
    }
    pub fn call(
        &self,
        ctx: &mut dyn HostContext,
        args: &[Value],
    ) -> Result<AsyncNativeStart, HostError> {
        (self.0)(ctx, args)
    }
}

impl std::fmt::Debug for NativeAsyncClosure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeAsyncClosure(..)")
    }
}

fn closure_not_available(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Err(HostError::host(
        "dynamic native closure was materialized without its defining module",
    ))
}

#[derive(Debug)]
pub struct NativeFnVal {
    pub module: String,
    pub name: String,
    pub arity: Arity,
    /// Declared parameter names in positional order (SPEC §6.3, §10.6).
    /// Empty means the callable is positional-only.
    pub params: Vec<String>,
    /// Declared result type from the checked callable signature, when present.
    /// Used to verify dynamic `task<T>` type tests on async call results.
    pub result_type: Option<NativeType>,
    /// Synchronous static producer. For async values it is a stub and
    /// `start_async` uses `async_func`/`async_closure`; for closure-backed
    /// dynamic exports it is a stub and `call`/`start_async` use the closure.
    pub func: NativeFn,
    /// Closure implementation for dynamically loaded plugin exports
    /// (SPEC 10.8). `None` for ordinary static native functions.
    pub closure: Option<NativeClosure>,
    /// Async producer, present for static async native values
    /// (SPEC 10.6). `None` for synchronous functions or closure-backed
    /// async exports.
    pub async_func: Option<AsyncNativeFn>,
    /// Closure-backed async producer for dynamically loaded plugin exports
    /// (SPEC 10.8). `None` for static or synchronous native functions.
    pub async_closure: Option<NativeAsyncClosure>,
    pub interpreter_id: u64,
}

impl NativeFnVal {
    pub fn new_sync(
        module: impl Into<String>,
        name: impl Into<String>,
        arity: Arity,
        func: NativeFn,
        interpreter_id: u64,
    ) -> Self {
        NativeFnVal {
            module: module.into(),
            name: name.into(),
            arity,
            params: Vec::new(),
            result_type: None,
            func,
            closure: None,
            async_func: None,
            async_closure: None,
            interpreter_id,
        }
    }
    /// Declare parameter names for keyword argument binding (SPEC §6.3).
    pub fn with_params(mut self, params: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.params = params.into_iter().map(Into::into).collect();
        self
    }
    /// Record the checked result type of this callable, when declared.
    pub fn with_result_type(mut self, result_type: Option<NativeType>) -> Self {
        self.result_type = result_type;
        self
    }
    /// Synchronous native function backed by an owned closure (SPEC
    /// 10.8 dynamic plugin exports).
    pub fn new_sync_closure(
        module: impl Into<String>,
        name: impl Into<String>,
        arity: Arity,
        closure: NativeClosure,
        interpreter_id: u64,
    ) -> Self {
        NativeFnVal {
            module: module.into(),
            name: name.into(),
            arity,
            params: Vec::new(),
            result_type: None,
            func: closure_not_available,
            closure: Some(closure),
            async_func: None,
            async_closure: None,
            interpreter_id,
        }
    }
    /// Invoke this synchronous native value: closure-backed exports use
    /// their owned binding, static exports use the function pointer.
    pub fn call(&self, ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
        match &self.closure {
            Some(closure) => closure.call(ctx, args),
            None => (self.func)(ctx, args),
        }
    }
    pub fn new_async(
        module: impl Into<String>,
        name: impl Into<String>,
        arity: Arity,
        func: AsyncNativeFn,
        interpreter_id: u64,
    ) -> Self {
        NativeFnVal {
            module: module.into(),
            name: name.into(),
            arity,
            params: Vec::new(),
            result_type: None,
            func: async_native_not_wired,
            closure: None,
            async_func: Some(func),
            async_closure: None,
            interpreter_id,
        }
    }
    /// Async native function backed by an owned closure (SPEC 10.8
    /// dynamic plugin exports).
    pub fn new_async_closure(
        module: impl Into<String>,
        name: impl Into<String>,
        arity: Arity,
        async_closure: NativeAsyncClosure,
        interpreter_id: u64,
    ) -> Self {
        NativeFnVal {
            module: module.into(),
            name: name.into(),
            arity,
            params: Vec::new(),
            result_type: None,
            func: async_native_not_wired,
            closure: None,
            async_func: None,
            async_closure: Some(async_closure),
            interpreter_id,
        }
    }
    /// Start this async native value (SPEC 10.6 bridge entry, invoked
    /// at task start): arity is checked here, then the
    /// producer runs — at task start, never at call-site evaluation.
    /// Synchronous values are rejected; use `func` for those.
    pub fn start_async(
        &self,
        ctx: &mut dyn HostContext,
        args: &[Value],
    ) -> Result<AsyncNativeStart, HostError> {
        self.arity.check(&self.name, args.len())?;
        if let Some(closure) = &self.async_closure {
            return closure.call(ctx, args);
        }
        match self.async_func {
            Some(f) => f(ctx, args),
            None => Err(HostError::host(format!(
                "native function {} is not async; use its synchronous producer",
                self.qualified_name()
            ))),
        }
    }
    pub fn is_async(&self) -> bool {
        self.async_func.is_some() || self.async_closure.is_some()
    }
    pub fn is_sync(&self) -> bool {
        !self.is_async()
    }
    pub fn qualified_name(&self) -> String { format!("{}.{}", self.module, self.name) }
    pub fn display(&self) -> String { format!("<native {}>", self.qualified_name()) }
}

#[derive(Debug, Clone)]
pub enum NativeExport {
    Function {
        name: String,
        arity: Arity,
        params: Vec<String>,
        /// Optional checked signature (SPEC 10.6); None surfaces as any.
        sig: Option<NativeCallableSig>,
        func: NativeFn,
    },
    /// Async native callable (SPEC 10.6): calling it returns an
    /// unstarted lazy task; `func` is its producer, invoked by the
    /// bridge at task start after arity validation.
    AsyncFunction {
        name: String,
        arity: Arity,
        params: Vec<String>,
        sig: Option<NativeCallableSig>,
        func: AsyncNativeFn,
    },
    Constant {
        name: String,
        value: Value,
        /// Optional checked value type (SPEC 10.6); None surfaces as any.
        ty: Option<NativeType>,
    },
}

impl NativeExport {
    pub fn function(name: impl Into<String>, arity: Arity, func: NativeFn) -> Self {
        NativeExport::Function { name: name.into(), arity, params: Vec::new(), sig: None, func }
    }
    /// Synchronous export declaring parameter names for keyword arguments
    /// (SPEC §6.3); `arity` must be bounded with its maximum equal to the
    /// number of declared parameters.
    pub fn function_with_params(
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        func: NativeFn,
    ) -> Self {
        NativeExport::Function {
            name: name.into(),
            arity,
            params: params.into_iter().map(Into::into).collect(),
            sig: None,
            func,
        }
    }
    /// Synchronous export with a checked static signature (SPEC 10.6).
    pub fn function_typed(
        name: impl Into<String>,
        arity: Arity,
        sig: NativeCallableSig,
        func: NativeFn,
    ) -> Self {
        NativeExport::Function {
            name: name.into(),
            arity,
            params: Vec::new(),
            sig: Some(sig),
            func,
        }
    }
    /// Typed synchronous export with declared keyword parameter names.
    pub fn function_typed_with_params(
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        sig: NativeCallableSig,
        func: NativeFn,
    ) -> Self {
        NativeExport::Function {
            name: name.into(),
            arity,
            params: params.into_iter().map(Into::into).collect(),
            sig: Some(sig),
            func,
        }
    }
    pub fn async_function(name: impl Into<String>, arity: Arity, func: AsyncNativeFn) -> Self {
        NativeExport::AsyncFunction { name: name.into(), arity, params: Vec::new(), sig: None, func }
    }
    /// Async export declaring parameter names for keyword arguments
    /// (SPEC §6.3).
    pub fn async_function_with_params(
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        func: AsyncNativeFn,
    ) -> Self {
        NativeExport::AsyncFunction {
            name: name.into(),
            arity,
            params: params.into_iter().map(Into::into).collect(),
            sig: None,
            func,
        }
    }
    /// Async export with a checked static signature (SPEC 10.6/10.7).
    pub fn async_function_typed(
        name: impl Into<String>,
        arity: Arity,
        sig: NativeCallableSig,
        func: AsyncNativeFn,
    ) -> Self {
        NativeExport::AsyncFunction {
            name: name.into(),
            arity,
            params: Vec::new(),
            sig: Some(sig),
            func,
        }
    }
    /// Typed async export with declared keyword parameter names.
    pub fn async_function_typed_with_params(
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        sig: NativeCallableSig,
        func: AsyncNativeFn,
    ) -> Self {
        NativeExport::AsyncFunction {
            name: name.into(),
            arity,
            params: params.into_iter().map(Into::into).collect(),
            sig: Some(sig),
            func,
        }
    }
    pub fn constant(name: impl Into<String>, value: Value) -> Self {
        NativeExport::Constant { name: name.into(), value, ty: None }
    }
    /// Constant export with a checked value type (SPEC 10.6).
    pub fn constant_typed(name: impl Into<String>, ty: NativeType, value: Value) -> Self {
        NativeExport::Constant { name: name.into(), value, ty: Some(ty) }
    }
    /// Attach/replace a function export's checked signature.
    pub fn with_signature(mut self, sig: NativeCallableSig) -> Self {
        match &mut self {
            NativeExport::Function { sig: slot, .. } | NativeExport::AsyncFunction { sig: slot, .. } => {
                *slot = Some(sig);
            }
            NativeExport::Constant { .. } => {}
        }
        self
    }
    /// Attach/replace a constant export's checked value type.
    pub fn with_type(mut self, ty: NativeType) -> Self {
        if let NativeExport::Constant { ty: slot, .. } = &mut self {
            *slot = Some(ty);
        }
        self
    }
    /// Optional checked signature for function exports.
    pub fn signature(&self) -> Option<&NativeCallableSig> {
        match self {
            NativeExport::Function { sig, .. } => sig.as_ref(),
            NativeExport::AsyncFunction { sig, .. } => sig.as_ref(),
            NativeExport::Constant { .. } => None,
        }
    }
    /// Optional checked value type for constant exports.
    pub fn constant_type(&self) -> Option<&NativeType> {
        match self {
            NativeExport::Constant { ty, .. } => ty.as_ref(),
            _ => None,
        }
    }
    pub fn name(&self) -> &str {
        match self {
            NativeExport::Function { name, .. } => name,
            NativeExport::AsyncFunction { name, .. } => name,
            NativeExport::Constant { name, .. } => name,
        }
    }
    pub fn is_async(&self) -> bool {
        matches!(self, NativeExport::AsyncFunction { .. })
    }
    pub fn is_function(&self) -> bool {
        matches!(self, NativeExport::Function { .. } | NativeExport::AsyncFunction { .. })
    }
    /// Declared arity for function exports (sync or async); `None`
    /// for constants.
    pub fn arity(&self) -> Option<Arity> {
        match self {
            NativeExport::Function { arity, .. } => Some(*arity),
            NativeExport::AsyncFunction { arity, .. } => Some(*arity),
            NativeExport::Constant { .. } => None,
        }
    }
    /// Declared parameter names for function exports; `None` for constants.
    pub fn params(&self) -> Option<&[String]> {
        match self {
            NativeExport::Function { params, .. } => Some(params),
            NativeExport::AsyncFunction { params, .. } => Some(params),
            NativeExport::Constant { .. } => None,
        }
    }
}

/// Validate a native export's declared parameter list against its arity
/// (SPEC §6.3): names must be distinct valid identifiers, and a non-empty
/// list requires a bounded arity whose maximum equals the list length.
pub fn validate_export_params(arity: Arity, params: &[String]) -> Result<(), String> {
    if params.is_empty() {
        return Ok(());
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(params.len());
    for param in params {
        if !is_valid_export_name(param) {
            return Err(format!("invalid parameter name '{}'", param));
        }
        if !seen.insert(param.as_str()) {
            return Err(format!("duplicate parameter '{}'", param));
        }
    }
    let max = match arity {
        Arity::Exact(n) => Some(n),
        Arity::Range(_, Some(max)) => Some(max),
        Arity::Range(_, None) | Arity::Any => None,
    };
    match max {
        Some(max) if max == params.len() => Ok(()),
        Some(max) => Err(format!(
            "declares {} parameter(s) but arity allows at most {} argument(s)",
            params.len(),
            max
        )),
        None => Err("unbounded arity cannot declare parameter names".to_string()),
    }
}

pub fn validate_exports(module_name: &str, exports: &[NativeExport]) -> Result<(), String> {
    let mut seen: HashSet<&str> = HashSet::new();
    for export in exports {
        let name = export.name();
        if !is_valid_export_name(name) {
            return Err(format!("invalid export name '{}' in native module '{}'", name, module_name));
        }
        if !seen.insert(name) {
            return Err(format!("duplicate export '{}' in native module '{}'", name, module_name));
        }
        if let Some(arity) = export.arity() {
            arity.validate().map_err(|e| format!("invalid arity for export '{}' in native module '{}': {}", name, module_name, e.message()))?;
            validate_export_params(arity, export.params().unwrap_or(&[])).map_err(|msg| {
                format!("invalid parameters for export '{}' in native module '{}': {}", name, module_name, msg)
            })?;
            if let Some(sig) = export.signature() {
                sig.validate_for_arity(arity).map_err(|msg| {
                    format!("invalid type signature for export '{}' in native module '{}': {}", name, module_name, msg)
                })?;
            }
        }
        if let Some(ty) = export.constant_type() {
            ty.validate().map_err(|msg| {
                format!("invalid type for constant export '{}' in native module '{}': {}", name, module_name, msg)
            })?;
        }
    }
    Ok(())
}

#[derive(Clone)]
struct NativeModuleInner {
    name: String,
    exports: Vec<NativeExport>,
    host_types: Vec<Rc<HostDescriptor>>,
    init: Option<NativeInitFn>,
}

/// Native module descriptor. Cloning shares the immutable descriptor data
/// through a refcount, so builders, isolate configs, and compile-gate option
/// snapshots do not deep-copy every export/parameter name. Builder methods
/// take `self` by value and copy-on-write if the descriptor is still shared.
#[derive(Clone)]
pub struct NativeModule {
    inner: Rc<NativeModuleInner>,
}

impl std::fmt::Debug for NativeModule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeModule")
            .field("name", &self.inner.name)
            .field(
                "exports",
                &self.inner.exports.iter().map(|e| e.name()).collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl NativeModule {
    pub fn new(name: impl Into<String>) -> Self {
        NativeModule {
            inner: Rc::new(NativeModuleInner {
                name: name.into(),
                exports: Vec::new(),
                host_types: Vec::new(),
                init: None,
            }),
        }
    }
    pub fn function(mut self, name: impl Into<String>, arity: Arity, func: NativeFn) -> Self {
        let export = NativeExport::function(name, arity, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    /// Declare a synchronous native function export with parameter names for
    /// keyword arguments (SPEC §6.3).
    pub fn function_with_params(
        mut self,
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        func: NativeFn,
    ) -> Self {
        let export = NativeExport::function_with_params(name, arity, params, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    /// Declare an async native function export (SPEC 10.6): the
    /// materialized value is an ordinary native function value;
    /// calling it (through the executor bridge) returns an
    /// unstarted lazy task whose start runs `func` as the producer.
    pub fn async_function(mut self, name: impl Into<String>, arity: Arity, func: AsyncNativeFn) -> Self {
        let export = NativeExport::async_function(name, arity, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    /// Declare an async native function export with parameter names for
    /// keyword arguments (SPEC §6.3).
    pub fn async_function_with_params(
        mut self,
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        func: AsyncNativeFn,
    ) -> Self {
        let export = NativeExport::async_function_with_params(name, arity, params, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    /// Declare a typed synchronous native function export (SPEC 10.6).
    pub fn function_typed(
        mut self,
        name: impl Into<String>,
        arity: Arity,
        sig: NativeCallableSig,
        func: NativeFn,
    ) -> Self {
        let export = NativeExport::function_typed(name, arity, sig, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn function_typed_with_params(
        mut self,
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        sig: NativeCallableSig,
        func: NativeFn,
    ) -> Self {
        let export = NativeExport::function_typed_with_params(name, arity, params, sig, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn async_function_typed(
        mut self,
        name: impl Into<String>,
        arity: Arity,
        sig: NativeCallableSig,
        func: AsyncNativeFn,
    ) -> Self {
        let export = NativeExport::async_function_typed(name, arity, sig, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn async_function_typed_with_params(
        mut self,
        name: impl Into<String>,
        arity: Arity,
        params: impl IntoIterator<Item = impl Into<String>>,
        sig: NativeCallableSig,
        func: AsyncNativeFn,
    ) -> Self {
        let export = NativeExport::async_function_typed_with_params(name, arity, params, sig, func);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn constant(mut self, name: impl Into<String>, value: Value) -> Self {
        let export = NativeExport::constant(name, value);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn constant_typed(mut self, name: impl Into<String>, ty: NativeType, value: Value) -> Self {
        let export = NativeExport::constant_typed(name, ty, value);
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn export(mut self, export: NativeExport) -> Self {
        Rc::make_mut(&mut self.inner).exports.push(export);
        self
    }
    pub fn host_type(mut self, descriptor: Rc<HostDescriptor>) -> Self {
        // A host type declared by a NativeModule belongs to that module.
        // Normalize the descriptor's module identity so runtime namespace
        // exposure and nominal type tests agree with the checker interface.
        let module_name = self.inner.name.as_str();
        let descriptor = if descriptor.module().is_none() {
            let mut normalized = (*descriptor).clone();
            normalized.module = Some(module_name.to_string());
            Rc::new(normalized)
        } else {
            descriptor
        };
        Rc::make_mut(&mut self.inner).host_types.push(descriptor);
        self
    }
    /// Register a built-in static host descriptor that remains type-name-only
    /// (no namespace HostType export / nominal module identity), matching the
    /// interpreter's built-in host types (SPEC §10.5).
    pub fn host_type_builtin(mut self, descriptor: Rc<HostDescriptor>) -> Self {
        Rc::make_mut(&mut self.inner).host_types.push(descriptor);
        self
    }
    pub fn init(mut self, hook: NativeInitFn) -> Self {
        Rc::make_mut(&mut self.inner).init = Some(hook);
        self
    }
    pub fn name(&self) -> &str { &self.inner.name }
    pub fn exports(&self) -> &[NativeExport] { &self.inner.exports }
    pub fn host_types(&self) -> &[Rc<HostDescriptor>] { &self.inner.host_types }
    pub fn init_hook(&self) -> Option<NativeInitFn> { self.inner.init }
    pub fn validate(&self) -> Result<(), String> {
        let name = &self.inner.name;
        if !is_valid_dotted_name(name) {
            return Err(format!(
                "invalid native module name '{}': expected a dotted name made of identifiers",
                name
            ));
        }
        validate_exports(name, &self.inner.exports)?;
        let export_names: HashSet<&str> = self.inner.exports.iter().map(|e| e.name()).collect();
        let mut host_names: HashSet<&str> = HashSet::new();
        for desc in &self.inner.host_types {
            desc.validate()?;
            let host_name = desc.name();
            if let Some(module) = desc.module() {
                if module != name {
                    return Err(format!(
                        "native module '{}' declares host type '{}' with defining module '{}'",
                        name, host_name, module
                    ));
                }
                // Built-in host type names are reserved for the language's
                // built-in host types; a nominal module host type reusing one
                // would make unqualified `NativeType::host` metadata and
                // unqualified source annotations ambiguous. Type-name-only
                // built-in descriptors (`host_type_builtin`, module None) are
                // exempt because they are the built-in host types themselves.
                if is_builtin_host_type_name(host_name) {
                    return Err(format!(
                        "native module '{}' declares host type '{}' which is reserved for a built-in host type",
                        name, host_name
                    ));
                }
            }
            if export_names.contains(host_name) {
                return Err(format!(
                    "native module '{}' declares host type '{}' with the same name as a value export",
                    name, host_name
                ));
            }
            if !host_names.insert(host_name) {
                return Err(format!(
                    "native module '{}' declares duplicate host type '{}'",
                    name, host_name
                ));
            }
            if desc.is_iterator() && desc.method("next").is_some() {
                return Err(format!(
                    "native module '{}' host type '{}' declares method 'next' which collides with its iterator hook",
                    name, host_name
                ));
            }
            if desc.has_close() && desc.method("close").is_some() {
                return Err(format!(
                    "native module '{}' host type '{}' declares method 'close' which collides with its close hook",
                    name, host_name
                ));
            }
        }
        Ok(())
    }
    pub fn build(self) -> Result<Self, String> {
        self.validate()?;
        Ok(self)
    }
}
