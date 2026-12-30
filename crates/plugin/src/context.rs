use crate::*;
use crate::host_api::{HOST_API, host_api, host_api_raw};
use levitas_abi::*;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::AssertUnwindSafe;
use std::ptr::null_mut;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

/// Plugin-side view of the active host call context.
pub struct Context {
    pub(crate) raw: *mut LvContext,
}

impl Context {
    fn value_result(&mut self, status: LvStatus, out: LvHandle, fallback: &str) -> Result<Value> {
        if status == LV_OK {
            if out.is_null() {
                Err(Error::host(format!("{} returned no value", fallback)))
            } else {
                Ok(Value::own(out))
            }
        } else {
            Err(error_from_ctx(self.raw, status, fallback))
        }
    }

    fn call_raw(
        &mut self,
        callee: LvHandle,
        args: &[Value],
        fallback: &str,
        invoker: impl FnOnce(*mut LvContext, LvHandle, *const LvHandle, usize, *mut LvHandle) -> LvStatus,
    ) -> Result<Value> {
        const INLINE_ARGS: usize = 8;
        let mut out: LvHandle = null_mut();
        let status = if args.len() <= INLINE_ARGS {
            let mut handles = [null_mut(); INLINE_ARGS];
            for (index, arg) in args.iter().enumerate() {
                handles[index] = arg.ptr;
            }
            invoker(self.raw, callee, handles.as_ptr(), args.len(), &mut out)
        } else {
            let handles: Vec<LvHandle> = args.iter().map(|arg| arg.ptr).collect();
            invoker(self.raw, callee, handles.as_ptr(), handles.len(), &mut out)
        };
        self.value_result(status, out, fallback)
    }

    pub fn call(&mut self, callee: &Value, args: &[Value]) -> Result<Value> {
        let api = host_api();
        self.call_raw(callee.ptr, args, "host call failed", |ctx, callee, args, argc, out| {
            (api.ctx_call)(ctx, callee, args, argc, out)
        })
    }

    pub fn callback(&mut self, callee: &Value) -> Result<Callback> {
        let api = host_api();
        let mut out: *mut c_void = null_mut();
        let status = (api.ctx_callback)(self.raw, callee.ptr, &mut out);
        if status == LV_OK && !out.is_null() {
            Ok(Callback { raw: out })
        } else if status == LV_OK {
            Err(Error::host("host callback creation returned no handle"))
        } else {
            Err(error_from_ctx(self.raw, status, "callback creation failed"))
        }
    }

    pub fn invoke(&mut self, callback: &Callback, args: &[Value]) -> Result<Value> {
        let api = host_api();
        self.call_raw(callback.raw, args, "callback invocation failed", |ctx, cb, args, argc, out| {
            (api.ctx_invoke)(ctx, cb, args, argc, out)
        })
    }

    pub fn check_cancelled(&mut self) -> std::result::Result<(), Error> {
        let status = (host_api().ctx_check_cancelled)(self.raw);
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.raw, status, "cancellation check failed"))
        }
    }

    pub fn interpreter_id(&self) -> u64 {
        (host_api().ctx_interpreter_id)(self.raw)
    }

    pub fn write_stdout(&mut self, text: &str) -> std::result::Result<(), Error> {
        let status = (host_api().ctx_write_stdout)(self.raw, text.as_ptr(), text.len());
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.raw, status, "write_stdout failed"))
        }
    }
    pub fn flush_stdout(&mut self) -> std::result::Result<(), Error> {
        let status = (host_api().ctx_flush_stdout)(self.raw);
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.raw, status, "flush_stdout failed"))
        }
    }
    pub fn write_stderr(&mut self, text: &str) -> std::result::Result<(), Error> {
        let status = (host_api().ctx_write_stderr)(self.raw, text.as_ptr(), text.len());
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.raw, status, "write_stderr failed"))
        }
    }
    pub fn flush_stderr(&mut self) -> std::result::Result<(), Error> {
        let status = (host_api().ctx_flush_stderr)(self.raw);
        if status == LV_OK {
            Ok(())
        } else {
            Err(error_from_ctx(self.raw, status, "flush_stderr failed"))
        }
    }
    pub fn read_line(&mut self) -> Result<String> {
        let api = host_api();
        let mut out = LvBuffer { ptr: null_mut(), len: 0, free: None };
        let status = (api.ctx_read_line)(self.raw, &mut out);
        if status != LV_OK {
            return Err(error_from_ctx(self.raw, status, "read_line failed"));
        }
        let text = if out.ptr.is_null() || out.len == 0 {
            String::new()
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(out.ptr, out.len) };
            String::from_utf8_lossy(bytes).into_owned()
        };
        if let Some(free) = out.free {
            if !out.ptr.is_null() {
                free(out.ptr, out.len);
            }
        }
        Ok(text)
    }

    pub fn task_spawn(&mut self, task: &Value) -> Result<Value> {
        let api = host_api();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_task_spawn)(self.raw, task.ptr, &mut out);
        self.value_result(status, out, "task spawn failed")
    }
    pub fn task_yield_now(&mut self) -> Result<Value> {
        let api = host_api();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_task_yield_now)(self.raw, &mut out);
        self.value_result(status, out, "task yield failed")
    }
    pub fn task_cancel(&mut self, task: &Value) -> Result<Value> {
        let api = host_api();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_task_cancel)(self.raw, task.ptr, &mut out);
        self.value_result(status, out, "task cancel failed")
    }
    pub fn task_scope(
        &mut self,
        callable: &Value,
        args: &[Value],
        shielded: bool,
    ) -> Result<Value> {
        let api = host_api();
        let handles: Vec<LvHandle> = args.iter().map(|arg| arg.ptr).collect();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_task_scope)(
            self.raw,
            callable.ptr,
            handles.as_ptr(),
            handles.len(),
            u8::from(shielded),
            &mut out,
        );
        self.value_result(status, out, "task scope failed")
    }
    pub fn channel_new(&mut self, capacity: usize) -> Result<Value> {
        let api = host_api();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_channel_new)(self.raw, capacity, &mut out);
        self.value_result(status, out, "channel creation failed")
    }
    pub fn isolate_spawn(&mut self, callable: &Value, args: &[Value]) -> Result<Value> {
        let api = host_api();
        let handles: Vec<LvHandle> = args.iter().map(|arg| arg.ptr).collect();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_isolate_spawn)(
            self.raw,
            callable.ptr,
            handles.as_ptr(),
            handles.len(),
            &mut out,
        );
        self.value_result(status, out, "isolate spawn failed")
    }
    pub fn cell(&mut self, initial: Value) -> Result<Value> {
        let api = host_api();
        let mut out: LvHandle = null_mut();
        let status = (api.ctx_new_cell)(self.raw, initial.ptr, &mut out);
        self.value_result(status, out, "cell creation failed")
    }
    pub fn cell_get(&mut self, cell: &Value) -> Result<Value> {
        let api = host_api();
        let mut out: LvHandle = null_mut();
        let status = (api.cell_get)(cell.ptr, &mut out);
        if status == LV_OK {
            self.value_result(status, out, "cell read failed")
        } else if status == LV_ERR_TYPE {
            Err(type_error("cell", cell.type_name()))
        } else {
            Err(error_from_ctx(self.raw, status, "cell read failed"))
        }
    }
    pub fn cell_set(&mut self, cell: &Value, value: Value) -> std::result::Result<(), Error> {
        let api = host_api();
        let status = (api.cell_set)(cell.ptr, value.ptr);
        if status == LV_OK {
            Ok(())
        } else if status == LV_ERR_TYPE {
            Err(type_error("cell", cell.type_name()))
        } else {
            Err(error_from_ctx(self.raw, status, "cell write failed"))
        }
    }

    pub fn map(&mut self, pairs: Vec<(Value, Value)>) -> Result<Value> {
        let abi_pairs: Vec<LvPair> = pairs
            .iter()
            .map(|(key, value)| LvPair { key: key.ptr, value: value.ptr })
            .collect();
        let mut out: LvHandle = null_mut();
        let status = (host_api().value_new_map)(
            self.raw,
            abi_pairs.as_ptr(),
            abi_pairs.len(),
            &mut out,
        );
        self.value_result(status, out, "map construction failed")
    }

    /// Wrap a plugin state value as a host value of the host type T that
    /// was registered in the module entry.
    pub fn wrap_host<T: 'static>(&mut self, value: T) -> Result<Value> {
        let entry = {
            let reg = registry().read().unwrap_or_else(|e| e.into_inner());
            reg.by_rust.get(&TypeId::of::<T>()).cloned()
        };
        let Some(entry) = entry else {
            return Err(Error::host(format!(
                "host type '{}' was not registered by this plugin",
                std::any::type_name::<T>()
            )));
        };
        let state_ptr = Box::into_raw(Box::new(value)) as *mut c_void;
        let mut out: LvHandle = null_mut();
        // Host takes ownership of state_ptr once ctx is valid (it drops the
        // state on failure), so no cleanup here after the call.
        let status = (host_api().host_value_new)(self.raw, entry.id, state_ptr, entry.state_drop, &mut out);
        self.value_result(status, out, "host value creation failed")
    }

    /// Borrow the plugin state of a host value of type T (registered by
    /// this plugin module). Works for local host values and shared handles;
    /// values belonging to other plugin modules/types are rejected.
    pub fn host_ref<'a, T: 'static>(&self, value: &'a Value) -> Result<&'a T> {
        let entry = {
            let reg = registry().read().unwrap_or_else(|e| e.into_inner());
            reg.by_rust.get(&TypeId::of::<T>()).cloned()
        };
        let Some(entry) = entry else {
            return Err(Error::host(format!(
                "host type '{}' was not registered by this plugin",
                std::any::type_name::<T>()
            )));
        };
        let mut state: *mut c_void = null_mut();
        let status = (host_api().value_host_state)(self.raw, value.ptr, entry.id, &mut state);
        if status == LV_OK && !state.is_null() {
            Ok(unsafe { &*(state as *const T) })
        } else if status == LV_ERR_TYPE && entry.id != 0 {
            Err(type_error(
                &format!("host value of type '{}'", entry.name),
                value.type_name(),
            ))
        } else {
            Err(error_from_ctx(self.raw, status, "host value state access failed"))
        }
    }
}


// ---------------------------------------------------------------------------
// Plugin-defined host types
// ---------------------------------------------------------------------------
