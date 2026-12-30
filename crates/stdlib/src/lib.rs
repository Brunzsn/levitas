#![forbid(unsafe_code)]

mod builtins;
mod bundled;
mod methods;

pub use builtins::{
    BuiltinId, builtin_keyword_error, builtin_static, call_builtin,
    call_builtin_id_borrowed_with_stdio, call_builtin_id_pure,
    call_builtin_id_pure_borrowed, call_builtin_id_with_stdio, call_builtin_with_stdio,
    is_builtin, range_spec,
    RangeSpec,
};
pub use bundled::{bundled_module_names, bundled_modules};
#[cfg(feature = "cell")]
pub use levitas_std_cell::std_cell_module;
#[cfg(feature = "channel")]
pub use levitas_std_channel::std_channel_module;
#[cfg(feature = "env")]
pub use levitas_std_env::std_env_module;
#[cfg(feature = "fs")]
pub use levitas_std_fs::std_fs_module;
#[cfg(feature = "isolate")]
pub use levitas_std_isolate::std_isolate_module;
#[cfg(feature = "json")]
pub use levitas_std_json::{
    MAX_DEPTH as JSON_MAX_DEPTH, json_module, parse_json, stringify_json,
};
#[cfg(feature = "math")]
pub use levitas_std_math::math_module;
#[cfg(feature = "process")]
pub use levitas_std_process::std_process_module;
#[cfg(feature = "task")]
pub use levitas_std_task::std_task_module;
#[cfg(feature = "time")]
pub use levitas_std_time::std_time_module;
pub use methods::{call_method_on_value, call_method_on_value_id, call_method_on_value_readonly};
