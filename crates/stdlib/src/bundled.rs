//! Registry of bundled native module descriptors.

use levitas_core::NativeModule;
#[cfg(feature = "cell")]
use super::std_cell_module;
#[cfg(feature = "channel")]
use super::std_channel_module;
#[cfg(feature = "env")]
use super::std_env_module;
#[cfg(feature = "fs")]
use super::std_fs_module;
#[cfg(feature = "isolate")]
use super::std_isolate_module;
#[cfg(feature = "json")]
use super::json_module;
#[cfg(feature = "math")]
use super::math_module;
#[cfg(feature = "process")]
use super::std_process_module;
#[cfg(feature = "task")]
use super::std_task_module;
#[cfg(feature = "time")]
use super::std_time_module;

thread_local! {
    /// Descriptors are immutable and clone cheaply (shared inner
    /// refcount), so build each bundled module's parameter/export tables
    /// once per thread and hand out clones for subsequent registrations.
    static BUNDLED_MODULES_CACHE: std::cell::RefCell<Option<Vec<NativeModule>>> =
        const { std::cell::RefCell::new(None) };
}

/// Every bundled native module (SPEC 10.5/10.6), as descriptors only:
/// building this list allocates no namespaces and runs no module code, so
/// an embedder that never imports a module pays nothing for it. The CLI
/// enables all bundled modules; embedders may register a subset. Future
/// bundled modules register themselves here, and the embedding
/// builder's enable-all/subset selection picks them up.
pub fn bundled_modules() -> Vec<NativeModule> {
    BUNDLED_MODULES_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(modules) = cache.as_ref() {
            return modules.clone();
        }
        let modules = vec![
            #[cfg(feature = "math")]
            math_module(),
            #[cfg(feature = "json")]
            json_module(),
            #[cfg(feature = "cell")]
            std_cell_module(),
            #[cfg(feature = "task")]
            std_task_module(),
            #[cfg(feature = "isolate")]
            std_isolate_module(),
            #[cfg(feature = "time")]
            std_time_module(),
            #[cfg(feature = "channel")]
            std_channel_module(),
            #[cfg(feature = "fs")]
            std_fs_module(),
            #[cfg(feature = "env")]
            std_env_module(),
            #[cfg(feature = "process")]
            std_process_module(),
        ];
        *cache = Some(modules.clone());
        modules
    })
}

/// Names of the bundled modules in 'bundled_modules()', in registry order.
pub fn bundled_module_names() -> Vec<String> {
    bundled_modules().iter().map(|m| m.name().to_string()).collect()
}

