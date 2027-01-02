//! Test fixture plugin used to verify that the plugin loader rejects a host
//! type declaring both a close hook and a `close` method.

use levitas::plugin::{arity, export_module, Context, Error, HostType, NativeResult, Value};

struct BadClose;

fn close_method(_ctx: &mut Context, _state: &BadClose, _args: &[Value]) -> NativeResult {
    Ok(Value::int(0))
}

fn close_hook(_state: &BadClose) -> Result<(), Error> {
    Ok(())
}

fn bad_type() -> HostType<BadClose> {
    HostType::new("bad_close")
        .read_only_method("close", arity::exact(0), close_method)
        .close(close_hook)
}

export_module! {
    name = "lvprotocolclose",
    functions = {},
    host_types = [bad_type],
}
