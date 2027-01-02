//! Test fixture plugin used to verify that a panic while setting up the
//! module entry (signature expression) becomes a host load error instead of
//! aborting the host process.

use levitas::plugin::{arity, export_module, CallableSig, Context, NativeResult, Value};

fn noop(_ctx: &mut Context, _args: &[Value]) -> NativeResult {
    Ok(Value::int(0))
}

fn panicking_sig() -> CallableSig {
    panic!("fixture signature expression panic");
}

export_module! {
    name = "lvpanicsig",
    functions = {
        "noop" => arity::exact(0) => noop,
    },
    signatures = {
        "noop" => panicking_sig(),
    },
}
