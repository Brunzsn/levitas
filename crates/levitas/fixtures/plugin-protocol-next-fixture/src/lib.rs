//! Test fixture plugin used to verify that the plugin loader rejects a host
//! type declaring both an iterator hook and a `next` method.

use levitas::plugin::{arity, export_module, Context, Error, HostType, NativeResult, Value};

struct BadNext;

fn next_method(_ctx: &mut Context, _state: &BadNext, _args: &[Value]) -> NativeResult {
    Ok(Value::int(0))
}

fn step(_state: &BadNext) -> Result<Option<Value>, Error> {
    Ok(None)
}

fn bad_type() -> HostType<BadNext> {
    HostType::new("bad_next")
        .read_only_method("next", arity::exact(0), next_method)
        .iterator(step)
}

export_module! {
    name = "lvprotocolnext",
    functions = {},
    host_types = [bad_type],
}
