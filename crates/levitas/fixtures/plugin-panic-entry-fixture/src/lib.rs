//! Test fixture plugin used to verify that a panic while setting up the
//! module entry (host-type factory) becomes a host load error instead of
//! aborting the host process.

use levitas::plugin::{arity, export_module, Context, HostType, NativeResult, Value};

struct PanicState;

fn noop(_ctx: &mut Context, _args: &[Value]) -> NativeResult {
    Ok(Value::int(0))
}

fn panicking_type() -> HostType<PanicState> {
    panic!("fixture host type factory panic");
}

export_module! {
    name = "lvpanicentry",
    functions = {
        "noop" => arity::exact(0) => noop,
    },
    host_types = [panicking_type],
}
