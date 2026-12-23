#![forbid(unsafe_code)]

use levitas_core::host::{Arity, HostContext, NativeModule, NativeResult};
use levitas_core::Value;
use levitas_std_util::require_callable;

/// `std.isolate.spawn(callable, args...)` (SPEC 10.7): create a new
/// isolate on its own OS thread, transfer the callable and arguments
/// (plus reachable module environments) by value before creating it,
/// start `callable(args...)` as the child root task, and return the
/// already-running parent task handle. Extra arguments are passed
/// positionally; keyword parameters are not accepted by this native
/// entry point (wrap the call in a closure to fix keywords). The
/// engine performs the atomic transfer and thread creation through
/// `HostContext::isolate_spawn`.
fn spawn_fn(ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    require_callable(&args[0], "std.isolate.spawn")?;
    ctx.isolate_spawn(&args[0], &args[1..])
}

/// The bundled `std.isolate` native module (SPEC 10.7): parallel
/// isolate spawning.
pub fn std_isolate_module() -> NativeModule {
    NativeModule::new("std.isolate").function("spawn", Arity::Range(1, None), spawn_fn)
}