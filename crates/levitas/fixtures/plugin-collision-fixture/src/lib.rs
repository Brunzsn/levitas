//! Test fixture plugin used to verify that the plugin loader rejects a
//! value export and a host type sharing the same name.

use levitas::plugin::{arity, export_module, Context, HostType, NativeResult, Value};

struct Clash;

fn clash_value(_ctx: &mut Context, _args: &[Value]) -> NativeResult {
    Ok(Value::int(1))
}

fn clash_type() -> HostType<Clash> {
    HostType::new("clash")
}

export_module! {
    name = "lvcollide",
    functions = {
        "clash" => arity::exact(0) => clash_value,
    },
    host_types = [clash_type],
}
