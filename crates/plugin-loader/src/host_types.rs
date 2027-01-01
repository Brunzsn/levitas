//! Plugin-defined host type ABI support.
//!
//! Builds host-type descriptor templates from plugin metadata and dispatches
//! method/property/operator calls from the host into plugin-owned vtables.

//! Host-side C ABI implementation: value handle boxes, call contexts,
//! callbacks/wakers, plugin host types, async ops, and the static LvHostApi.

use crate::host::*;
use crate::module::{HostTypeDef, HostTypeRuntime, PluginModuleInner};
use levitas_abi::*;
use levitas_core::host::{
    AsyncNativeStart, HostContext, HostError, HostType,
    NativeResult,
};
use levitas_core::Value;
use std::any::Any;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Arc;


// ---------------------------------------------------------------------------
// Host type descriptor template construction and dispatch
// ---------------------------------------------------------------------------

pub(crate) struct PluginHostPayload {
    pub(crate) ptr: *mut c_void,
    pub(crate) drop: extern "C" fn(*mut c_void),
}

impl Drop for PluginHostPayload {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            let drop_fn = self.drop;
            let ptr = self.ptr;
            self.ptr = null_mut();
            catch_plugin_panic(|| drop_fn(ptr));
        }
    }
}

unsafe impl Send for PluginHostPayload {}
unsafe impl Sync for PluginHostPayload {}

pub(crate) fn build_host_type_template(
    inner: &Arc<PluginModuleInner>,
    def: &HostTypeDef,
) -> Result<HostTypeRuntime, HostError> {
    let module = ModuleRef::new(inner);
    let dispatch = def.dispatch;
    let mut builder: HostType<PluginHostState> =
        HostType::new(def.name.clone()).module_name(inner.name.clone());

    if def.display_op != LV_OP_NONE {
        let type_id = def.type_id;
        let op_id = def.display_op;
        let fallback_name = def.name.clone();
        builder = builder.display(move |state: &PluginHostState| {
            dispatch_display(module, dispatch, type_id, op_id, state, &fallback_name)
        });
    }

    for method in &def.methods {
        let op_id = method.op_id;
        let type_id = def.type_id;
        let qualified = format!("{}.{}", def.name, method.name);
        match method.kind {
            LV_HOST_METHOD_READ_ONLY => {
                let f = move |ctx: &mut dyn HostContext, state: &PluginHostState, args: &[Value]| {
                    dispatch_method(module, dispatch, type_id, op_id, &qualified, ctx, state, args)
                };
                builder = match &method.sig {
                    Some(sig) => builder.read_only_method_typed(method.name.clone(), method.arity, sig.clone(), f),
                    None => builder.read_only_method(method.name.clone(), method.arity, f),
                };
            }
            LV_HOST_METHOD_MUTATING => {
                let f = move |ctx: &mut dyn HostContext, state: &PluginHostState, args: &[Value]| {
                    dispatch_method(module, dispatch, type_id, op_id, &qualified, ctx, state, args)
                };
                builder = match &method.sig {
                    Some(sig) => builder.mutating_method_typed(method.name.clone(), method.arity, sig.clone(), f),
                    None => builder.mutating_method(method.name.clone(), method.arity, f),
                };
            }
            LV_HOST_METHOD_ASYNC => {
                let f = move |ctx: &mut dyn HostContext, state: &PluginHostState, args: &[Value]| {
                    dispatch_async_method(module, dispatch, type_id, op_id, &qualified, ctx, state, args)
                };
                builder = match &method.sig {
                    Some(sig) => builder.async_method_typed(method.name.clone(), method.arity, sig.clone(), f),
                    None => builder.async_method(method.name.clone(), method.arity, f),
                };
            }
            other => {
                return Err(HostError::host(format!(
                    "host type '{}' method '{}' has invalid kind {}",
                    def.name, method.name, other
                )));
            }
        }
    }

    for property in &def.properties {
        let type_id = def.type_id;
        let op_id = property.op_id;
        let qualified = format!("{}.{}", def.name, property.name);
        let f = move |ctx: &mut dyn HostContext, state: &PluginHostState| {
            dispatch_property(module, dispatch, type_id, op_id, &qualified, ctx, state)
        };
        builder = match &property.ty {
            Some(ty) => builder.property_typed(property.name.clone(), ty.clone(), f),
            None => builder.property(property.name.clone(), f),
        };
    }

    if def.eq_op != LV_OP_NONE {
        let eq_type = def.type_id;
        let eq_op = def.eq_op;
        let hash_type = def.type_id;
        let hash_op = def.hash_op;
        builder = builder.value_equality(
            move |a: &PluginHostState, b: &PluginHostState| {
                dispatch_eq(module, dispatch, eq_type, eq_op, a, b)
            },
            move |state: &PluginHostState| {
                dispatch_hash(module, dispatch, hash_type, hash_op, state)
            },
        );
    }

    if def.step_op != LV_OP_NONE {
        let type_id = def.type_id;
        let op_id = def.step_op;
        let f = move |state: &PluginHostState| {
            dispatch_step(module, dispatch, type_id, op_id, state)
        };
        builder = match &def.iterator_item {
            Some(item) => builder.iterator_typed(item.clone(), f),
            None => builder.iterator(f),
        };
    } else if def.iterator_item.is_some() {
        return Err(HostError::host(format!(
            "host type '{}' declares an iterator item type without an iterator step hook",
            def.name
        )));
    }
    if def.close_op != LV_OP_NONE {
        let type_id = def.type_id;
        let op_id = def.close_op;
        builder = builder.close(move |state: &PluginHostState| {
            dispatch_close(module, dispatch, type_id, op_id, state)
        });
    }

    match def.policy {
        LV_HOST_POLICY_LOCAL => {
            builder = builder.local();
        }
        LV_HOST_POLICY_TRANSFER => {
            let t_type = def.type_id;
            let t_op = def.transfer_op;
            let r_type = def.type_id;
            let r_op = def.restore_op;
            let state_drop = def.state_drop;
            builder = builder.transfer(
                move |state: &PluginHostState| {
                    dispatch_transfer(module, dispatch, t_type, t_op, state)
                },
                move |payload: &dyn Any| {
                    dispatch_restore(module, dispatch, r_type, r_op, state_drop, payload)
                },
            );
        }
        LV_HOST_POLICY_SHARED => {
            builder = builder.shared();
        }
        other => {
            return Err(HostError::host(format!(
                "host type '{}' has invalid transfer policy {}",
                def.name, other
            )));
        }
    }

    let descriptor = builder.build()?;
    let template = Arc::new((*descriptor).clone());
    Ok(HostTypeRuntime { type_id: def.type_id, template })
}

fn dispatch_host_value(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    op_kind: u32,
    type_id: u64,
    op_id: u64,
    qualified: &str,
    host: &mut dyn HostContext,
    state: &PluginHostState,
    args: Option<&[Value]>,
) -> NativeResult {
    let module = module.get();
    let mut out: LvHandle = null_mut();
    let mut cctx = HostCallContext {
        host: Some(host_raw(host)),
        module: module_raw(module),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    // SAFETY: dispatch pointer and state pointer belong to the loaded plugin.
    let status = match args {
        Some(args) => boxed_arg_handles(args, |arg_handles, argc| {
            dispatch(
                ctx_ptr,
                op_kind,
                type_id,
                op_id,
                state.ptr,
                null_mut(),
                arg_handles,
                argc,
                &mut out as *mut LvHandle as *mut c_void,
            )
        }),
        None => dispatch(
            ctx_ptr,
            op_kind,
            type_id,
            op_id,
            state.ptr,
            null_mut(),
            std::ptr::null(),
            0,
            &mut out as *mut LvHandle as *mut c_void,
        ),
    };
    let label = if op_kind == LV_HOST_OP_METHOD { "method" } else { "property" };
    finish_plugin_result(
        &mut cctx,
        out,
        status,
        format!("plugin {} '{}' returned no value", label, qualified),
        format!("plugin {} '{}' failed", label, qualified),
    )
}

fn dispatch_method(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    qualified: &str,
    host: &mut dyn HostContext,
    state: &PluginHostState,
    args: &[Value],
) -> NativeResult {
    dispatch_host_value(
        module,
        dispatch,
        LV_HOST_OP_METHOD,
        type_id,
        op_id,
        qualified,
        host,
        state,
        Some(args),
    )
}

fn dispatch_property(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    qualified: &str,
    host: &mut dyn HostContext,
    state: &PluginHostState,
) -> NativeResult {
    dispatch_host_value(
        module,
        dispatch,
        LV_HOST_OP_PROPERTY,
        type_id,
        op_id,
        qualified,
        host,
        state,
        None,
    )
}

fn dispatch_async_method(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    qualified: &str,
    host: &mut dyn HostContext,
    state: &PluginHostState,
    args: &[Value],
) -> Result<AsyncNativeStart, HostError> {
    let mut out = LvAsyncStartOut { kind: 0, _reserved: 0, value: null_mut(), op: null_mut() };
    let mut cctx = HostCallContext {
        host: Some(host_raw(host)),
        module: module_raw(module.get()),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = boxed_arg_handles(args, |arg_handles, argc| {
        dispatch(
            ctx_ptr,
            LV_HOST_OP_ASYNC_METHOD,
            type_id,
            op_id,
            state.ptr,
            null_mut(),
            arg_handles,
            argc,
            &mut out as *mut LvAsyncStartOut as *mut c_void,
        )
    });
    async_start_from_out(status, &out, &mut cctx, module, qualified)
}

fn dispatch_display(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    state: &PluginHostState,
    fallback_name: &str,
) -> String {
    let mut out = LvBuffer { ptr: null_mut(), len: 0, free: None };
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module.get()),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_DISPLAY,
        type_id,
        op_id,
        state.ptr,
        null_mut(),
        std::ptr::null(),
        0,
        &mut out as *mut LvBuffer as *mut c_void,
    );
    if status != LV_OK {
        cleanup_buffer(&mut out);
        return format!("<host {}>", fallback_name);
    }
    let text = if out.ptr.is_null() || out.len == 0 {
        String::new()
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(out.ptr, out.len) };
        String::from_utf8_lossy(bytes).into_owned()
    };
    cleanup_buffer(&mut out);
    text
}

fn cleanup_buffer(buffer: &mut LvBuffer) {
    if let Some(free) = buffer.free {
        let ptr = buffer.ptr;
        let len = buffer.len;
        if !ptr.is_null() {
            catch_plugin_panic(|| free(ptr, len));
        }
        buffer.ptr = null_mut();
        buffer.len = 0;
        buffer.free = None;
    }
}

fn dispatch_eq(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    a: &PluginHostState,
    b: &PluginHostState,
) -> bool {
    let module = module.get();
    if a.type_id != type_id
        || b.type_id != type_id
        || a.module_id != module.module_id
        || b.module_id != module.module_id
    {
        return false;
    }
    let mut out = LvBoolOut { value: 0 };
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_EQ,
        type_id,
        op_id,
        a.ptr,
        b.ptr,
        std::ptr::null(),
        0,
        &mut out as *mut LvBoolOut as *mut c_void,
    );
    status == LV_OK && out.value != 0
}

fn dispatch_hash(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    state: &PluginHostState,
) -> u64 {
    let module = module.get();
    if state.type_id != type_id || state.module_id != module.module_id {
        return 0;
    }
    let mut out = LvU64Out { value: 0 };
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_HASH,
        type_id,
        op_id,
        state.ptr,
        null_mut(),
        std::ptr::null(),
        0,
        &mut out as *mut LvU64Out as *mut c_void,
    );
    if status == LV_OK { out.value } else { 0 }
}

fn dispatch_step(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    state: &PluginHostState,
) -> Result<Option<Value>, HostError> {
    let mut out = LvOptValueOut { kind: LV_OPT_NONE, _reserved: 0, value: null_mut() };
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module.get()),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_STEP,
        type_id,
        op_id,
        state.ptr,
        null_mut(),
        std::ptr::null(),
        0,
        &mut out as *mut LvOptValueOut as *mut c_void,
    );
    if status != LV_OK {
        if !out.value.is_null() {
            value_release(out.value);
        }
        return Err(context_error(&mut cctx, "plugin iterator step failed".to_string()));
    }
    match out.kind {
        LV_OPT_NONE => Ok(None),
        LV_OPT_VALUE => {
            if out.value.is_null() {
                Err(HostError::host("plugin iterator step returned no value"))
            } else {
                Ok(Some(take_handle_value(out.value)))
            }
        }
        other => {
            if !out.value.is_null() {
                value_release(out.value);
            }
            Err(HostError::host(format!("plugin iterator step returned invalid kind {}", other)))
        }
    }
}

fn dispatch_close(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    state: &PluginHostState,
) -> Result<(), HostError> {
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module.get()),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_CLOSE,
        type_id,
        op_id,
        state.ptr,
        null_mut(),
        std::ptr::null(),
        0,
        null_mut(),
    );
    if status == LV_OK {
        Ok(())
    } else {
        Err(context_error(&mut cctx, "plugin close failed".to_string()))
    }
}

fn dispatch_transfer(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    state: &PluginHostState,
) -> Result<Arc<dyn Any + Send + Sync>, HostError> {
    let mut out = LvOpaqueOut { ptr: null_mut(), drop: None };
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module.get()),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_TRANSFER,
        type_id,
        op_id,
        state.ptr,
        null_mut(),
        std::ptr::null(),
        0,
        &mut out as *mut LvOpaqueOut as *mut c_void,
    );
    if status != LV_OK {
        if let Some(drop_fn) = out.drop {
            if !out.ptr.is_null() {
                let ptr = out.ptr;
                catch_plugin_panic(|| drop_fn(ptr));
            }
        }
        return Err(context_error(&mut cctx, "plugin transfer failed".to_string()));
    }
    let Some(drop_fn) = out.drop else {
        if !out.ptr.is_null() {
            return Err(HostError::host("plugin transfer returned payload without drop callback"));
        }
        return Err(HostError::host("plugin transfer returned no payload"));
    };
    if out.ptr.is_null() {
        return Err(HostError::host("plugin transfer returned a null payload"));
    }
    Ok(Arc::new(PluginHostPayload { ptr: out.ptr, drop: drop_fn }))
}

fn dispatch_restore(
    module: ModuleRef,
    dispatch: LvHostTypeDispatchFn,
    type_id: u64,
    op_id: u64,
    state_drop: LvStateDropFn,
    payload: &dyn Any,
) -> Result<PluginHostState, HostError> {
    let Some(payload) = payload.downcast_ref::<PluginHostPayload>() else {
        return Err(HostError::host("host transfer payload has an unexpected type"));
    };
    let mut out = LvStateOut { ptr: null_mut() };
    let mut cctx = HostCallContext {
        host: None,
        module: module_raw(module.get()),
        op_ctx: None,
        op_waker: None,
        last_error: None,
    };
    let ctx_ptr = &mut cctx as *mut HostCallContext as *mut LvContext;
    let status = dispatch(
        ctx_ptr,
        LV_HOST_OP_RESTORE,
        type_id,
        op_id,
        payload.ptr,
        null_mut(),
        std::ptr::null(),
        0,
        &mut out as *mut LvStateOut as *mut c_void,
    );
    if status != LV_OK {
        return Err(context_error(&mut cctx, "plugin restore failed".to_string()));
    }
    if out.ptr.is_null() {
        return Err(HostError::host("plugin restore returned a null state"));
    }
    Ok(PluginHostState::new(out.ptr, state_drop, type_id, module.get().module_id))
}
