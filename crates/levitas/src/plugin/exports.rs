use super::*;
use super::host_api::HOST_API;
use levitas_abi::*;
use std::sync::atomic::Ordering;

/// Hidden static export wrapper: raw pointer descriptors are not Sync, but
/// the array is immutable plugin-static metadata read by the host at load.
#[doc(hidden)]
pub struct __PluginExports(pub &'static [LvExportDesc]);
// SAFETY: immutable static metadata; host copies/validates during entry.
unsafe impl Sync for __PluginExports {}
unsafe impl Send for __PluginExports {}

/// Hidden static parameter-name wrapper (same rationale as [`__PluginExports`]).
#[doc(hidden)]
pub struct __PluginParams(pub &'static [LvParamDesc]);
// SAFETY: immutable static metadata; host copies/validates during entry.
unsafe impl Sync for __PluginParams {}
unsafe impl Send for __PluginParams {}

/// Hidden helper wrapping the macro-generated entry point so panics while
/// evaluating plugin setup code (arity/signature/type expressions, host-type
/// factories) become a host-visible load status instead of unwinding across
/// the C ABI boundary and aborting the host process.
#[doc(hidden)]
pub fn __catch_entry<F>(entry: F) -> LvStatus
where
    F: FnOnce() -> LvStatus,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(entry)) {
        Ok(status) => status,
        Err(_) => LV_ERR_PLUGIN,
    }
}

/// Hidden ABI entry implementation used by export_module!.
#[doc(hidden)]
pub fn __plugin_entry(
    host: *const LvHostApi,
    out: *mut LvModuleDesc,
    name: &'static str,
    exports: &'static [LvExportDesc],
    host_types: &'static [LvHostTypeDesc],
) -> LvStatus {
    if out.is_null() {
        return LV_ERR_INVALID;
    }
    let desc = unsafe { &mut *out };
    desc.struct_size = std::mem::size_of::<LvModuleDesc>();
    desc.abi_version = LV_ABI_VERSION;
    desc._reserved = 0;
    desc.name_ptr = name.as_ptr();
    desc.name_len = name.len();
    desc.exports_ptr = exports.as_ptr();
    desc.exports_len = exports.len();
    desc.host_types_ptr = if host_types.is_empty() {
        std::ptr::null()
    } else {
        host_types.as_ptr()
    };
    desc.host_types_len = host_types.len();
    if host.is_null() {
        return LV_ERR_INVALID;
    }
    let host_ref = unsafe { &*host };
    if host_ref.abi_version != LV_ABI_VERSION || host_ref.size < std::mem::size_of::<LvHostApi>() {
        return LV_ERR_ABI;
    }
    HOST_API.store(host as *mut LvHostApi, Ordering::Release);
    publish_hot_registry();
    LV_OK
}

/// Declare a plugin module and its exports. Invoke once at module scope in a
/// cdylib crate; generates the exported lv_plugin_entry_v3 symbol plus
/// per-function C ABI shims.
///
/// Syntax (sections after functions are optional and ordered):
///
/// export_module! {
///     name = "mytest",
///     functions = {
///         "add" => arity::exact(2) => add(a, b),
///     },
///     async_functions = {
///         "later" => arity::exact(1) => later(x),
///     },
///     constants = {
///         "VERSION" => version,
///     },
///     signatures = {
///         "add" => sig([ty::INT, ty::INT], ty::INT),
///     },
///     constant_types = {
///         "VERSION" => ty::STRING,
///     },
///     host_types = [counter_type],
/// }
///
/// A function entry may declare its parameter names in parentheses after the
/// function identifier, in positional order (add(a, b)). Callers may then
/// pass those names as keyword arguments; the bridge binds positional
/// arguments first, then keywords by name, and passes the bound values in
/// positional order. Only the leading arity minimum parameters are required;
/// omitted optional parameters before a supplied later parameter arrive as
/// none. Without a parameter list the export stays positional-only. A
/// declared parameter list requires a bounded arity whose maximum equals the
/// number of names.
///
/// signatures and constant_types attach checked static types to exports
/// (SPEC 10.6, 10.8). Exports omitted from those tables remain untyped and
/// surface as any on the script side.
///
/// Sync function exports have signature
/// fn(&mut Context, &[Value]) -> NativeResult; async exports have signature
/// fn(&mut Context, &[Value]) -> AsyncNativeResult; constant makers take
/// &mut Context -> NativeResult; each host_types entry names a function
/// fn() -> HostType<T>.
#[macro_export]
macro_rules! export_module {
    (
        name = $name:expr,
        functions = { $($fname:literal => $arity:expr => $func:ident $(($($fparam:ident),* $(,)?))?),* $(,)? }
        $(, async_functions = { $($aname:literal => $aarity:expr => $afunc:ident $(($($aparam:ident),* $(,)?))?),* $(,)? })?
        $(, constants = { $($cname:literal => $cfn:ident),* $(,)? })?
        $(, signatures = { $($sname:literal => $sig:expr),* $(,)? })?
        $(, constant_types = { $($ctname:literal => $cty:expr),* $(,)? })?
        $(, host_types = [ $($ht:path),* $(,)? ])?
        $(,)?
    ) => {
        const _: () = {
            $(
                #[allow(non_snake_case)]
                mod $func {
                    pub extern "C" fn __lv_export(
                        ctx: *mut $crate::plugin::abi::LvContext,
                        args: *const $crate::plugin::abi::LvHandle,
                        argc: usize,
                        out: *mut $crate::plugin::abi::LvHandle,
                    ) -> $crate::plugin::abi::LvStatus {
                        $crate::plugin::__shim_call(ctx, args, argc, out, super::$func)
                    }
                    pub static __LV_PARAMS: $crate::plugin::__PluginParams = $crate::plugin::__PluginParams(&[
                        $($(
                            $crate::plugin::abi::LvParamDesc {
                                name_ptr: ::core::stringify!($fparam).as_ptr(),
                                name_len: ::core::stringify!($fparam).len(),
                            },
                        )*)?
                    ]);
                }
            )*
            $($(
                #[allow(non_snake_case)]
                mod $afunc {
                    pub extern "C" fn __lv_export_async(
                        ctx: *mut $crate::plugin::abi::LvContext,
                        args: *const $crate::plugin::abi::LvHandle,
                        argc: usize,
                        out: *mut $crate::plugin::abi::LvAsyncStartOut,
                    ) -> $crate::plugin::abi::LvStatus {
                        $crate::plugin::__shim_async_call(ctx, args, argc, out, super::$afunc)
                    }
                    pub static __LV_PARAMS: $crate::plugin::__PluginParams = $crate::plugin::__PluginParams(&[
                        $($(
                            $crate::plugin::abi::LvParamDesc {
                                name_ptr: ::core::stringify!($aparam).as_ptr(),
                                name_len: ::core::stringify!($aparam).len(),
                            },
                        )*)?
                    ]);
                }
            )*)?
            $($(
                #[allow(non_snake_case)]
                mod $cfn {
                    pub extern "C" fn __lv_export_const(
                        ctx: *mut $crate::plugin::abi::LvContext,
                        out: *mut $crate::plugin::abi::LvHandle,
                    ) -> $crate::plugin::abi::LvStatus {
                        $crate::plugin::__shim_const(ctx, out, super::$cfn)
                    }
                }
            )*)?
            #[unsafe(no_mangle)]
            pub extern "C" fn lv_plugin_entry_v3(
                host: *const $crate::plugin::abi::LvHostApi,
                out: *mut $crate::plugin::abi::LvModuleDesc,
            ) -> $crate::plugin::abi::LvStatus {
                $crate::plugin::__catch_entry(|| {
                    let __lv_sig_for = |name: &str| -> Option<$crate::plugin::CallableSig> {
                        let _ = name;
                        $($(
                            if name == $sname { return Some($sig); }
                        )*)?
                        None
                    };
                    let __lv_const_ty_for = |name: &str| -> Option<$crate::plugin::Type> {
                        let _ = name;
                        $($(
                            if name == $ctname { return Some($cty); }
                        )*)?
                        None
                    };
                    let __lv_exports: Vec<$crate::plugin::abi::LvExportDesc> = vec![
                        $(
                            $crate::plugin::abi::LvExportDesc {
                                name_ptr: $fname.as_ptr(),
                                name_len: $fname.len(),
                                kind: $crate::plugin::abi::LV_EXPORT_FUNCTION,
                                arity: $arity,
                                func: Some($func::__lv_export),
                                async_func: None,
                                make_constant: None,
                                params_ptr: $func::__LV_PARAMS.0.as_ptr(),
                                params_len: $func::__LV_PARAMS.0.len(),
                                ty: $crate::plugin::__encode_callable_opt(__lv_sig_for($fname)),
                            },
                        )*
                        $($(
                            $crate::plugin::abi::LvExportDesc {
                                name_ptr: $aname.as_ptr(),
                                name_len: $aname.len(),
                                kind: $crate::plugin::abi::LV_EXPORT_ASYNC_FUNCTION,
                                arity: $aarity,
                                func: None,
                                async_func: Some($afunc::__lv_export_async),
                                make_constant: None,
                                params_ptr: $afunc::__LV_PARAMS.0.as_ptr(),
                                params_len: $afunc::__LV_PARAMS.0.len(),
                                ty: $crate::plugin::__encode_callable_opt(__lv_sig_for($aname)),
                            },
                        )*)?
                        $($(
                            $crate::plugin::abi::LvExportDesc {
                                name_ptr: $cname.as_ptr(),
                                name_len: $cname.len(),
                                kind: $crate::plugin::abi::LV_EXPORT_CONSTANT,
                                arity: $crate::plugin::arity::any(),
                                func: None,
                                async_func: None,
                                make_constant: Some($cfn::__lv_export_const),
                                params_ptr: ::core::ptr::null(),
                                params_len: 0,
                                ty: $crate::plugin::__encode_type_opt(__lv_const_ty_for($cname)),
                            },
                        )*)?
                    ];
                    let __lv_exports: &'static [$crate::plugin::abi::LvExportDesc] =
                        Box::leak(__lv_exports.into_boxed_slice());
                    let __lv_host_types: Vec<$crate::plugin::abi::LvHostTypeDesc> = vec![
                        $( $( $crate::plugin::__register_host_type($ht()), )* )?
                    ];
                    let __lv_host_types: &'static [$crate::plugin::abi::LvHostTypeDesc] =
                        Box::leak(__lv_host_types.into_boxed_slice());
                    $crate::plugin::__plugin_entry(host, out, $name, __lv_exports, __lv_host_types)
                })
            }
        };
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catch_entry_converts_setup_panics_to_plugin_error_status() {
        assert_eq!(__catch_entry(|| LV_OK), LV_OK);
        let status = __catch_entry(|| panic!("entry setup panic"));
        assert_eq!(status, LV_ERR_PLUGIN);
    }
}
