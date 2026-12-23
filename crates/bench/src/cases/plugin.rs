use super::ScriptCase;

pub fn cases() -> Vec<ScriptCase> {
    vec![
        script_case!("lang_plugin", "native_fn_call"),
        script_case!("lang_plugin", "imported_native_fn"),
        script_case!("lang_plugin", "local_fn_call"),
        script_case!("lang_plugin", "host_method_get"),
        script_case!("lang_plugin", "host_method_add"),
        script_case!("lang_plugin", "host_property"),
        script_case!("lang_plugin", "host_iterator"),
        script_case!("lang_plugin", "host_callback"),
        script_case!("lang_plugin", "host_callback_closure"),
        script_case!("lang_plugin", "host_error_catch"),
        script_case!("lang_plugin", "list_sum"),
    ]
}
