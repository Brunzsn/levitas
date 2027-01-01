#![forbid(unsafe_code)]

//! Consolidated type-checker integration test suite.
//!
//! Integration tests live as modules under `tests/src/` so the suite compiles
//! and links as one test binary.

#[path = "src/arity_bounds.rs"]
mod arity_bounds;

#[path = "src/checker.rs"]
mod checker;

#[path = "src/constraint_satisfaction.rs"]
mod constraint_satisfaction;

#[path = "src/native_module_signature.rs"]
mod native_module_signature;

#[path = "src/snapshot.rs"]
mod snapshot;

#[path = "src/typed_native_descriptors.rs"]
mod typed_native_descriptors;
