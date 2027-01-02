use super::*;
use levitas_abi::*;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::null_mut;
use std::sync::{Arc, OnceLock, RwLock};

/// Synchronous host method handler: receives the plugin host Context, the
/// receiver state, and positional arguments.
pub type HostMethodFn<T> = fn(&mut Context, &T, &[Value]) -> NativeResult;
/// Async host method producer: runs at lazy-task start.
pub type AsyncHostMethodFn<T> = fn(&mut Context, &T, &[Value]) -> AsyncNativeResult;
/// Host property read handler.
pub type HostPropertyFn<T> = fn(&mut Context, &T) -> NativeResult;
/// Display formatter for a host value state.
pub type HostDisplayFn<T> = fn(&T) -> String;
/// Value-equality predicate.
pub type HostEqFn<T> = fn(&T, &T) -> bool;
/// Hash consistent with value-equality.
pub type HostHashFn<T> = fn(&T) -> u64;
/// Iterator step: Some(value) yields next item, None is sticky exhaustion.
pub type HostStepFn<T> = fn(&T) -> std::result::Result<Option<Value>, Error>;
/// Optional close handler.
pub type HostCloseFn<T> = fn(&T) -> std::result::Result<(), Error>;
/// Transfer half: copy an independent Send + Sync payload out of state.
pub type HostTransferFn<T> =
    fn(&T) -> std::result::Result<Arc<dyn Any + Send + Sync>, Error>;
/// Restore half: build an independent destination state from a payload.
pub type HostRestoreFn<T> = fn(&dyn Any) -> Result<T>;

/// Builder for a plugin-defined host value type, mirroring the core HostType
/// API. Registered by listing a function returning HostType<T> in the
/// host_types section of export_module!.
pub struct HostType<T> {
    pub(crate) name: String,
    pub(crate) policy: u32,
    pub(crate) display: Option<HostDisplayFn<T>>,
    pub(crate) methods: Vec<(String, Arity, u32, Option<CallableSig>, HostMethodFn<T>)>,
    pub(crate) async_methods: Vec<(String, Arity, Option<CallableSig>, AsyncHostMethodFn<T>)>,
    pub(crate) properties: Vec<(String, Option<Type>, HostPropertyFn<T>)>,
    pub(crate) eq: Option<HostEqFn<T>>,
    pub(crate) hash: Option<HostHashFn<T>>,
    pub(crate) step: Option<HostStepFn<T>>,
    pub(crate) iterator_item: Option<Type>,
    pub(crate) close: Option<HostCloseFn<T>>,
    pub(crate) transfer: Option<HostTransferFn<T>>,
    pub(crate) restore: Option<HostRestoreFn<T>>,
}

impl<T> HostType<T> {
    /// Create a plugin host type descriptor. The name must be a valid
    /// identifier and may not reuse a built-in host type name (`file`,
    /// `process`, `process_input`, `process_output`); the loader rejects
    /// reserved names when validating metadata.
    pub fn new(name: impl Into<String>) -> Self {
        HostType {
            name: name.into(),
            policy: LV_HOST_POLICY_LOCAL,
            display: None,
            methods: Vec::new(),
            async_methods: Vec::new(),
            properties: Vec::new(),
            eq: None,
            hash: None,
            step: None,
            iterator_item: None,
            close: None,
            transfer: None,
            restore: None,
        }
    }
    pub fn display(mut self, f: HostDisplayFn<T>) -> Self {
        self.display = Some(f);
        self
    }
    pub fn read_only_method(mut self, name: impl Into<String>, arity: Arity, f: HostMethodFn<T>) -> Self {
        self.methods.push((name.into(), arity, LV_HOST_METHOD_READ_ONLY, None, f));
        self
    }
    pub fn read_only_method_typed(mut self, name: impl Into<String>, arity: Arity, sig: CallableSig, f: HostMethodFn<T>) -> Self {
        self.methods.push((name.into(), arity, LV_HOST_METHOD_READ_ONLY, Some(sig), f));
        self
    }
    pub fn mutating_method(mut self, name: impl Into<String>, arity: Arity, f: HostMethodFn<T>) -> Self {
        self.methods.push((name.into(), arity, LV_HOST_METHOD_MUTATING, None, f));
        self
    }
    pub fn mutating_method_typed(mut self, name: impl Into<String>, arity: Arity, sig: CallableSig, f: HostMethodFn<T>) -> Self {
        self.methods.push((name.into(), arity, LV_HOST_METHOD_MUTATING, Some(sig), f));
        self
    }
    pub fn method(mut self, name: impl Into<String>, arity: Arity, kind: u32, f: HostMethodFn<T>) -> Self {
        self.methods.push((name.into(), arity, kind, None, f));
        self
    }
    pub fn method_typed(mut self, name: impl Into<String>, arity: Arity, kind: u32, sig: CallableSig, f: HostMethodFn<T>) -> Self {
        self.methods.push((name.into(), arity, kind, Some(sig), f));
        self
    }
    pub fn async_method(mut self, name: impl Into<String>, arity: Arity, f: AsyncHostMethodFn<T>) -> Self {
        self.async_methods.push((name.into(), arity, None, f));
        self
    }
    pub fn async_method_typed(mut self, name: impl Into<String>, arity: Arity, sig: CallableSig, f: AsyncHostMethodFn<T>) -> Self {
        self.async_methods.push((name.into(), arity, Some(sig), f));
        self
    }
    pub fn property(mut self, name: impl Into<String>, f: HostPropertyFn<T>) -> Self {
        self.properties.push((name.into(), None, f));
        self
    }
    pub fn property_typed(mut self, name: impl Into<String>, ty: Type, f: HostPropertyFn<T>) -> Self {
        self.properties.push((name.into(), Some(ty), f));
        self
    }
    pub fn value_equality(mut self, eq: HostEqFn<T>, hash: HostHashFn<T>) -> Self {
        self.eq = Some(eq);
        self.hash = Some(hash);
        self
    }
    pub fn equality(mut self, eq: HostEqFn<T>) -> Self {
        self.eq = Some(eq);
        self
    }
    pub fn hash(mut self, hash: HostHashFn<T>) -> Self {
        self.hash = Some(hash);
        self
    }
    pub fn identity_equality(mut self) -> Self {
        self.eq = None;
        self.hash = None;
        self
    }
    pub fn iterator(mut self, step: HostStepFn<T>) -> Self {
        self.step = Some(step);
        self
    }
    pub fn iterator_typed(mut self, item: Type, step: HostStepFn<T>) -> Self {
        self.step = Some(step);
        self.iterator_item = Some(item);
        self
    }
    pub fn with_iterator_item(mut self, item: Type) -> Self {
        self.iterator_item = Some(item);
        self
    }
    pub fn close(mut self, f: HostCloseFn<T>) -> Self {
        self.close = Some(f);
        self
    }
    pub fn local(mut self) -> Self {
        self.policy = LV_HOST_POLICY_LOCAL;
        self.transfer = None;
        self.restore = None;
        self
    }
    pub fn transfer(mut self, transfer: HostTransferFn<T>, restore: HostRestoreFn<T>) -> Self {
        self.policy = LV_HOST_POLICY_TRANSFER;
        self.transfer = Some(transfer);
        self.restore = Some(restore);
        self
    }
}

impl<T: Send + Sync> HostType<T> {
    /// Declare a Shared transfer policy; T must be Send + Sync so shared
    /// handles may cross isolate threads.
    pub fn shared(mut self) -> Self {
        self.policy = LV_HOST_POLICY_SHARED;
        self.transfer = None;
        self.restore = None;
        self
    }
}

pub(crate) trait ErasedHostType: Send + Sync {
    fn dispatch(
        &self,
        ctx: *mut LvContext,
        kind: u32,
        op_id: u64,
        state: *mut c_void,
        state2: *mut c_void,
        args: *const LvHandle,
        argc: usize,
        out: *mut c_void,
    ) -> LvStatus;
}

struct RegisteredHostType<T> {
    pub(crate) display: Option<HostDisplayFn<T>>,
    pub(crate) methods: Vec<HostMethodFn<T>>,
    pub(crate) async_methods: Vec<AsyncHostMethodFn<T>>,
    pub(crate) async_base: u64,
    pub(crate) properties: Vec<HostPropertyFn<T>>,
    pub(crate) property_base: u64,
    pub(crate) eq: Option<HostEqFn<T>>,
    pub(crate) hash: Option<HostHashFn<T>>,
    pub(crate) step: Option<HostStepFn<T>>,
    pub(crate) close: Option<HostCloseFn<T>>,
    pub(crate) transfer: Option<HostTransferFn<T>>,
    pub(crate) restore: Option<HostRestoreFn<T>>,
}

pub(crate) struct HostTypeEntry {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) state_drop: LvStateDropFn,
    pub(crate) erased: Arc<dyn ErasedHostType + Send + Sync>,
}

pub(crate) struct Registry {
    pub(crate) next_type_id: u64,
    pub(crate) by_id: HashMap<u64, Arc<HostTypeEntry>>,
    pub(crate) by_rust: HashMap<TypeId, Arc<HostTypeEntry>>,
}

pub(crate) fn registry() -> &'static RwLock<Registry> {
    static REGISTRY: OnceLock<RwLock<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        RwLock::new(Registry {
            next_type_id: 1,
            by_id: HashMap::new(),
            by_rust: HashMap::new(),
        })
    })
}

/// Lock-free dispatch snapshot published when the plugin entry completes
/// registration. Hot host-method/property/iterator dispatches index this
/// immutable table directly instead of taking the registration RwLock and
/// cloning an Arc on every operation.
struct HotRegistry {
    pub(crate) by_id: Vec<Option<Arc<HostTypeEntry>>>,
}

static HOT_REGISTRY: OnceLock<HotRegistry> = OnceLock::new();

pub(crate) fn publish_hot_registry() {
    if HOT_REGISTRY.get().is_some() {
        return;
    }
    let by_id = {
        let reg = registry().read().unwrap_or_else(|e| e.into_inner());
        let max_id = reg.by_id.keys().copied().max().unwrap_or(0) as usize;
        let mut table: Vec<Option<Arc<HostTypeEntry>>> = vec![None; max_id + 1];
        for (&id, entry) in &reg.by_id {
            if let Some(slot) = table.get_mut(id as usize) {
                *slot = Some(entry.clone());
            }
        }
        table
    };
    let _ = HOT_REGISTRY.set(HotRegistry { by_id });
}

extern "C" fn __drop_state<T: 'static>(ptr: *mut c_void) {
    if !ptr.is_null() {
        // A plugin type's Drop impl is arbitrary safe plugin code; a panic
        // there must not unwind across the C ABI boundary and abort the host.
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: ptr was produced by Box::into_raw(Box::new(T)) in this
            // plugin module and ownership is transferred through the ABI.
            unsafe {
                drop(Box::from_raw(ptr as *mut T));
            }
        }));
    }
}

extern "C" fn __sdk_drop_payload(ptr: *mut c_void) {
    if !ptr.is_null() {
        // Dropping the last Arc reference runs the payload type's Drop impl,
        // which is arbitrary safe plugin code; contain any panic at the C ABI
        // boundary.
        let _ = std::panic::catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: payload pointers are Box<Arc<dyn Any + Send + Sync>>
            // allocated in the transfer dispatch below.
            unsafe {
                drop(Box::from_raw(ptr as *mut Arc<dyn Any + Send + Sync>));
            }
        }));
    }
}

extern "C" fn __sdk_free_buffer(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: buffer pointers are Box<[u8]> allocations made in this crate.
    unsafe {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)));
    }
}

impl<T: 'static> ErasedHostType for RegisteredHostType<T> {
    fn dispatch(
        &self,
        ctx: *mut LvContext,
        kind: u32,
        op_id: u64,
        state: *mut c_void,
        state2: *mut c_void,
        args: *const LvHandle,
        argc: usize,
        out: *mut c_void,
    ) -> LvStatus {
        match kind {
            LV_HOST_OP_METHOD => {
                let Some(&func) = self.methods.get(op_id as usize) else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let receiver = unsafe { &*(state as *const T) };
                __shim_call(ctx, args, argc, out as *mut LvHandle, move |context, values| {
                    func(context, receiver, values)
                })
            }
            LV_HOST_OP_ASYNC_METHOD => {
                let Some(&func) = op_id
                    .checked_sub(self.async_base)
                    .and_then(|index| self.async_methods.get(index as usize))
                else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let receiver = unsafe { &*(state as *const T) };
                __shim_async_call(
                    ctx,
                    args,
                    argc,
                    out as *mut LvAsyncStartOut,
                    move |context, values| func(context, receiver, values),
                )
            }
            LV_HOST_OP_PROPERTY => {
                let Some(&func) = op_id
                    .checked_sub(self.property_base)
                    .and_then(|index| self.properties.get(index as usize))
                else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let receiver = unsafe { &*(state as *const T) };
                __shim_call(ctx, std::ptr::null(), 0, out as *mut LvHandle, move |context, _| {
                    func(context, receiver)
                })
            }
            LV_HOST_OP_DISPLAY => {
                let Some(func) = self.display else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let receiver = unsafe { &*(state as *const T) };
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(receiver))) {
                    Ok(text) => {
                        let mut bytes = text.into_bytes();
                        bytes.shrink_to_fit();
                        let boxed = bytes.into_boxed_slice();
                        let len = boxed.len();
                        let ptr = Box::into_raw(boxed) as *mut u8;
                        unsafe {
                            *(out as *mut LvBuffer) = LvBuffer {
                                ptr,
                                len,
                                free: Some(__sdk_free_buffer),
                            };
                        }
                        LV_OK
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            LV_HOST_OP_EQ => {
                let Some(func) = self.eq else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || state2.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let a = unsafe { &*(state as *const T) };
                let b = unsafe { &*(state2 as *const T) };
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(a, b))) {
                    Ok(equal) => {
                        unsafe { (*(out as *mut LvBoolOut)).value = u8::from(equal) };
                        LV_OK
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            LV_HOST_OP_HASH => {
                let Some(func) = self.hash else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let receiver = unsafe { &*(state as *const T) };
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(receiver))) {
                    Ok(hash) => {
                        unsafe { (*(out as *mut LvU64Out)).value = hash };
                        LV_OK
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            LV_HOST_OP_STEP => {
                let Some(func) = self.step else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                unsafe {
                    (*(out as *mut LvOptValueOut)).kind = LV_OPT_NONE;
                    (*(out as *mut LvOptValueOut)).value = null_mut();
                }
                let receiver = unsafe { &*(state as *const T) };
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(receiver))) {
                    Ok(Ok(Some(value))) => {
                        unsafe {
                            (*(out as *mut LvOptValueOut)).kind = LV_OPT_VALUE;
                            (*(out as *mut LvOptValueOut)).value = value.into_raw();
                        }
                        LV_OK
                    }
                    Ok(Ok(None)) => LV_OK,
                    Ok(Err(error)) => {
                        report_error(ctx, &error);
                        LV_ERR_PLUGIN
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            LV_HOST_OP_CLOSE => {
                let Some(func) = self.close else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() {
                    return LV_ERR_INVALID;
                }
                let receiver = unsafe { &*(state as *const T) };
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(receiver))) {
                    Ok(Ok(())) => LV_OK,
                    Ok(Err(error)) => {
                        report_error(ctx, &error);
                        LV_ERR_PLUGIN
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            LV_HOST_OP_TRANSFER => {
                let Some(func) = self.transfer else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                unsafe {
                    (*(out as *mut LvOpaqueOut)).ptr = null_mut();
                    (*(out as *mut LvOpaqueOut)).drop = None;
                }
                let receiver = unsafe { &*(state as *const T) };
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(receiver))) {
                    Ok(Ok(payload)) => {
                        let boxed = Box::new(payload as Arc<dyn Any + Send + Sync>);
                        let ptr = Box::into_raw(boxed) as *mut c_void;
                        unsafe {
                            (*(out as *mut LvOpaqueOut)).ptr = ptr;
                            (*(out as *mut LvOpaqueOut)).drop = Some(__sdk_drop_payload);
                        }
                        LV_OK
                    }
                    Ok(Err(error)) => {
                        report_error(ctx, &error);
                        LV_ERR_PLUGIN
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            LV_HOST_OP_RESTORE => {
                let Some(func) = self.restore else {
                    return LV_ERR_INVALID;
                };
                if state.is_null() || out.is_null() {
                    return LV_ERR_INVALID;
                }
                let payload_ref = unsafe { &*(state as *const Arc<dyn Any + Send + Sync>) };
                let payload: &dyn Any = &**payload_ref;
                match std::panic::catch_unwind(AssertUnwindSafe(|| func(payload))) {
                    Ok(Ok(value)) => {
                        let ptr = Box::into_raw(Box::new(value)) as *mut c_void;
                        unsafe { (*(out as *mut LvStateOut)).ptr = ptr };
                        LV_OK
                    }
                    Ok(Err(error)) => {
                        report_error(ctx, &error);
                        LV_ERR_PLUGIN
                    }
                    Err(_) => {
                        report_panic(ctx);
                        LV_ERR_PLUGIN
                    }
                }
            }
            _ => LV_ERR_INVALID,
        }
    }
}

extern "C" fn __sdk_host_dispatch(
    ctx: *mut LvContext,
    kind: u32,
    type_id: u64,
    op_id: u64,
    state: *mut c_void,
    state2: *mut c_void,
    args: *const LvHandle,
    argc: usize,
    out: *mut c_void,
) -> LvStatus {
    if let Some(hot) = HOT_REGISTRY.get() {
        if let Some(entry) = hot.by_id.get(type_id as usize).and_then(Option::as_ref) {
            return entry.erased.dispatch(ctx, kind, op_id, state, state2, args, argc, out);
        }
    }
    // Fallback for late registration (not used by export_module!, whose
    // types are all registered before __plugin_entry publishes the table).
    let entry = {
        let reg = registry().read().unwrap_or_else(|e| e.into_inner());
        reg.by_id.get(&type_id).cloned()
    };
    match entry {
        Some(entry) => entry.erased.dispatch(ctx, kind, op_id, state, state2, args, argc, out),
        None => LV_ERR_INVALID,
    }
}

/// Hidden registry entry used by export_module! for each host type function.
#[doc(hidden)]
pub fn __register_host_type<T: 'static>(ht: HostType<T>) -> LvHostTypeDesc {
    let HostType {
        name,
        policy,
        display,
        methods: raw_methods,
        async_methods: raw_async_methods,
        properties: raw_properties,
        eq,
        hash,
        step,
        iterator_item,
        close,
        transfer,
        restore,
    } = ht;

    let name_len = name.len();
    let name_static: &'static [u8] = Box::leak(name.clone().into_bytes().into_boxed_slice());
    let name_ptr = name_static.as_ptr();

    let mut next_op: u64 = 0;
    let mut methods = Vec::new();
    let mut methods_meta = Vec::new();
    for (method_name, arity, method_kind, sig, func) in raw_methods {
        let op_id = next_op;
        next_op += 1;
        let name_len = method_name.len();
        let name_static: &'static [u8] = Box::leak(method_name.into_bytes().into_boxed_slice());
        let signature = match sig {
            Some(sig) => super::types::encode_callable_ptr(&sig),
            None => std::ptr::null(),
        };
        methods_meta.push(LvHostMethodDesc {
            name_ptr: name_static.as_ptr(),
            name_len,
            kind: method_kind,
            _reserved: 0,
            arity,
            op_id,
            signature,
        });
        methods.push(func);
    }
    let async_base = next_op;
    let mut async_methods = Vec::new();
    for (method_name, arity, sig, func) in raw_async_methods {
        let op_id = next_op;
        next_op += 1;
        let name_len = method_name.len();
        let name_static: &'static [u8] = Box::leak(method_name.into_bytes().into_boxed_slice());
        let signature = match sig {
            Some(sig) => super::types::encode_callable_ptr(&sig),
            None => std::ptr::null(),
        };
        methods_meta.push(LvHostMethodDesc {
            name_ptr: name_static.as_ptr(),
            name_len,
            kind: LV_HOST_METHOD_ASYNC,
            _reserved: 0,
            arity,
            op_id,
            signature,
        });
        async_methods.push(func);
    }
    let property_base = next_op;
    let mut prop_dispatch = Vec::new();
    let mut prop_meta = Vec::new();
    for (prop_name, ty, func) in raw_properties {
        let op_id = next_op;
        next_op += 1;
        let name_len = prop_name.len();
        let name_static: &'static [u8] = Box::leak(prop_name.into_bytes().into_boxed_slice());
        let ty_ptr = match ty {
            Some(ty) => super::types::encode_type_ptr(&ty),
            None => std::ptr::null(),
        };
        prop_meta.push(LvHostPropertyDesc {
            name_ptr: name_static.as_ptr(),
            name_len,
            op_id,
            ty: ty_ptr,
        });
        prop_dispatch.push(func);
    }
    let mut alloc_op = || {
        let op = next_op;
        next_op += 1;
        op
    };
    let display_op = if display.is_some() { alloc_op() } else { LV_OP_NONE };
    let eq_op = if eq.is_some() { alloc_op() } else { LV_OP_NONE };
    let hash_op = if hash.is_some() { alloc_op() } else { LV_OP_NONE };
    let step_op = if step.is_some() { alloc_op() } else { LV_OP_NONE };
    let close_op = if close.is_some() { alloc_op() } else { LV_OP_NONE };
    let transfer_op = if transfer.is_some() { alloc_op() } else { LV_OP_NONE };
    let restore_op = if restore.is_some() { alloc_op() } else { LV_OP_NONE };

    let (methods_ptr, methods_len) = if methods_meta.is_empty() {
        (std::ptr::null(), 0)
    } else {
        let leaked = Box::leak(methods_meta.into_boxed_slice());
        (leaked.as_ptr(), leaked.len())
    };
    let (properties_ptr, properties_len) = if prop_meta.is_empty() {
        (std::ptr::null(), 0)
    } else {
        let leaked = Box::leak(prop_meta.into_boxed_slice());
        (leaked.as_ptr(), leaked.len())
    };

    let state_drop: LvStateDropFn = __drop_state::<T>;
    let erased: Arc<dyn ErasedHostType + Send + Sync> = Arc::new(RegisteredHostType {
        display,
        methods,
        async_methods,
        async_base,
        properties: prop_dispatch,
        property_base,
        eq,
        hash,
        step,
        close,
        transfer,
        restore,
    });
    let type_id = {
        let mut reg = registry().write().unwrap_or_else(|e| e.into_inner());
        let id = reg.next_type_id;
        reg.next_type_id += 1;
        let entry = Arc::new(HostTypeEntry {
            id,
            name: name.clone(),
            state_drop,
            erased,
        });
        reg.by_id.insert(id, entry.clone());
        reg.by_rust.insert(TypeId::of::<T>(), entry);
        id
    };

    let iterator_item = match iterator_item {
        Some(item) => super::types::encode_type_ptr(&item),
        None => std::ptr::null(),
    };

    LvHostTypeDesc {
        type_id,
        name_ptr,
        name_len,
        policy,
        _reserved: 0,
        state_drop,
        dispatch: __sdk_host_dispatch,
        methods_ptr,
        methods_len,
        properties_ptr,
        properties_len,
        display_op,
        eq_op,
        hash_op,
        step_op,
        close_op,
        transfer_op,
        restore_op,
        iterator_item,
    }
}

// ---------------------------------------------------------------------------
// Plugin entry and export_module! macro
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static STATE_DROPS: AtomicUsize = AtomicUsize::new(0);
    static PAYLOAD_DROPS: AtomicUsize = AtomicUsize::new(0);

    struct PanicOnDrop;

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            STATE_DROPS.fetch_add(1, Ordering::SeqCst);
            panic!("plugin state drop panic");
        }
    }

    struct PanicPayload;

    impl Drop for PanicPayload {
        fn drop(&mut self) {
            PAYLOAD_DROPS.fetch_add(1, Ordering::SeqCst);
            panic!("plugin transfer payload drop panic");
        }
    }

    #[test]
    fn drop_state_contains_panicking_plugin_destructors() {
        STATE_DROPS.store(0, Ordering::SeqCst);
        let ptr = Box::into_raw(Box::new(PanicOnDrop)) as *mut c_void;
        __drop_state::<PanicOnDrop>(ptr);
        assert_eq!(STATE_DROPS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drop_payload_contains_panicking_transfer_payload_destructors() {
        PAYLOAD_DROPS.store(0, Ordering::SeqCst);
        let payload: Arc<dyn Any + Send + Sync> = Arc::new(PanicPayload);
        let ptr = Box::into_raw(Box::new(payload)) as *mut c_void;
        __sdk_drop_payload(ptr);
        assert_eq!(PAYLOAD_DROPS.load(Ordering::SeqCst), 1);
    }
}
