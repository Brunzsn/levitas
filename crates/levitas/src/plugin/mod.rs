//! Safe Rust SDK for authoring dynamically loaded Levitas native plugins
//! (SPEC 10.8), exposed as `levitas::plugin` with the `plugin` Cargo
//! feature enabled.
//!
//! A plugin crate depends on the `levitas` facade with
//! `default-features = false, features = ["plugin"]` and builds as a
//! cdylib. It declares one module, its exports (sync functions, async
//! functions, constants), and optional host types using export_module!:
//!
//! use levitas::plugin::{arity, export_module, Context, NativeResult, Value};
//!
//! fn add(_ctx: &mut Context, args: &[Value]) -> NativeResult {
//!     Ok(Value::int(args[0].as_int()? + args[1].as_int()?))
//! }
//! fn later(_ctx: &mut Context, args: &[Value]) -> AsyncNativeResult {
//!     Ok(AsyncNativeStart::ready(Value::int(args[0].as_int()? + 1)))
//! }
//! fn counter_type() -> HostType<Counter> {
//!     HostType::new("counter")
//!         .read_only_method("get", arity::exact(0), get)
//!         .mutating_method("add", arity::exact(1), add_one)
//! }
//!
//! export_module! {
//!     name = "mytest",
//!     functions = { "add" => arity::exact(2) => add(a, b) },
//!     async_functions = { "later" => arity::exact(1) => later(x) },
//!     host_types = [counter_type],
//! }
//!
//! Parameter names in parentheses declare the keyword argument names for an
//! export, in positional order (`add(a, b)` accepts `add(a = 1, b = 2)`); an
//! export without them stays positional-only.
//!
//! Checked static types may be attached with `signatures = { "add" =>
//! sig([ty::INT, ty::INT], ty::INT) }` for function/async exports and
//! `constant_types = { "VERSION" => ty::STRING }` for constants. Host type
//! methods/properties/iterators use the `*_typed` builder methods. Omitted
//! declarations stay untyped (`any`).
//!
//! The macro generates the single C ABI entry symbol lv_plugin_entry_v3
//! and per-export shims. Values are owned reference-counted handles; cloning
//! retains, and returning transfers ownership to the host. Host types are
//! built with HostType<T> and listed under host_types; their state lives in
//! the plugin and is exposed through methods, properties, display, equality,
//! iterators, close, and isolate transfer policies exactly like native types.

mod async_ops;
mod context;
mod error;
mod exports;
mod host_api;
mod host_type;
mod types;
mod value;

pub use levitas_abi as abi;
pub use levitas_abi::LvArity as Arity;
pub use levitas_abi::LV_ABI_VERSION;

pub mod arity {
    use super::Arity;
    pub const fn exact(n: usize) -> Arity {
        Arity::exact(n)
    }
    pub const fn range(min: usize, max: Option<usize>) -> Arity {
        Arity::range(min, max)
    }
    pub const fn any() -> Arity {
        Arity::any()
    }
}

pub use async_ops::*;
pub use context::*;
pub use error::*;
pub use exports::*;
// `#[macro_export]` places the macro at the crate root; re-export it here so
// plugin authors can import everything from `levitas::plugin`.
pub use crate::export_module;
pub use host_type::*;
pub use types::*;
pub use value::*;
