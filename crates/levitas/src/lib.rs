#![deny(unsafe_code)]

//! Public embedding API for the Levitas interpreter (SPEC 10.6).
//!
//! An interpreter is created through `InterpreterBuilder`, which selects
//! bundled standard-library modules (none by default, a subset, or all),
//! registers additional native modules, sets script arguments (`args()`),
//! provides standard I/O for `print`/`input`, and sets the project root
//! for imports. Entry points run a source string or a file, or load a
//! module by name. `call_function` calls a Levitas function value from
//! Rust. All of this is a thin layer over the executor and the host
//! contract in `levitas-core`; there are no external dependencies.
//!
//! Async host operations (SPEC 10.6): `InterpreterBuilder`
//! accepts an optional host async-operation driver/reactor
//! (`host_async_driver`); the executor bridge hands it to pending
//! `HostOp`s and wakes suspended tasks through it. No threads or
//! background work start at build time, and the default (no driver)
//! runs synchronous scripts exactly as before (SPEC 13.3). The
//! std-only `LazyTimerDriver` backs `std.time.sleep` and creates its
//! thread only when a sleep is first scheduled.
//!
//! Dynamic native plugins (SPEC 10.8) are disabled by default for embedded
//! interpreters: `InterpreterBuilder::plugin_search_dir` / `plugin_search_dirs`
//! append ordered search directories and opt in, while `dynamic_plugins(bool)`
//! controls the policy explicitly. The official CLI opts in with the
//! project-root-relative `src` directory.
//!
//! The embedding API is available behind the default `host` feature. The
//! safe Rust SDK for authoring dynamic native plugins (SPEC 10.8) is exposed
//! as the `plugin` module behind the `plugin` Cargo feature
//! (`levitas::plugin`). Plugin cdylibs depend on `levitas` with
//! `default-features = false, features = ["plugin"]`.

#[cfg(feature = "host")]
mod host;
#[cfg(feature = "host")]
pub use host::*;

#[cfg(feature = "plugin")]
#[allow(unsafe_code)]
pub mod plugin;
