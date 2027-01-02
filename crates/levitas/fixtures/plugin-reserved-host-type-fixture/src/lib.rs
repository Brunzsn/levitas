//! Test fixture plugin used to verify that the plugin loader rejects host
//! types whose name is reserved for a built-in host type (SPEC 10.3, 10.8).
//!
//! The module declares a nominal host type named `file` and exports typed
//! metadata returning it via `ty::host("file")`. Without reserved-name
//! validation, unqualified `LV_TYPE_HOST` metadata would resolve to the
//! built-in `std.fs` `file` type and expose its methods instead of the
//! plugin host type's methods.

use levitas::plugin::{arity, export_module, sig, ty, Context, HostType, NativeResult, Value};

struct ReservedFile {
    value: i64,
}

fn reserved_file_get(
    _ctx: &mut Context,
    file: &ReservedFile,
    _args: &[Value],
) -> NativeResult {
    Ok(Value::int(file.value))
}

fn reserved_file_type() -> HostType<ReservedFile> {
    HostType::new("file").read_only_method("get", arity::exact(0), reserved_file_get)
}

fn make_file(ctx: &mut Context, _args: &[Value]) -> NativeResult {
    ctx.wrap_host(ReservedFile { value: 7 })
}

export_module! {
    name = "lvreservedhost",
    functions = {
        "make_file" => arity::exact(0) => make_file,
    },
    signatures = {
        "make_file" => sig([], ty::host("file")),
    },
    host_types = [reserved_file_type],
}
