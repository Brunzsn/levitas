#![forbid(unsafe_code)]

//! Consolidated Levitas embedding integration test suite.
//!
//! Integration tests live as modules under `tests/src/` so the suite compiles
//! and links as one test binary.

#[path = "common/mod.rs"]
pub mod common;

#[path = "src/embedding.rs"]
mod embedding;

#[path = "src/plugins.rs"]
mod plugins;
