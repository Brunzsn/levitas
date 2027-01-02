//! Test fixture plugin used to verify that the plugin loader rejects
//! unreasonable arity metadata before the host typechecks or calls it.

use levitas::plugin::{arity, export_module, Context, NativeResult, Value};

fn huge(_ctx: &mut Context, _args: &[Value]) -> NativeResult {
    Ok(Value::none())
}

export_module! {
    name = "lvbadarity",
    functions = {
        "huge" => arity::range(0, Some(usize::MAX)) => huge,
    },
}
