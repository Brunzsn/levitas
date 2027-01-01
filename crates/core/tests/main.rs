#![forbid(unsafe_code)]

//! Consolidated core integration test suite.
//!
//! Integration tests live as modules under `tests/src/` so the suite compiles
//! and links as one test binary.
//!
//! Allocation-counting tests remain separate top-level targets
//! (`tests/*_alloc.rs`) because each registers its own process-global
//! `#[global_allocator]`.

#[path = "common/mod.rs"]
pub mod common;

#[path = "src/arity_limits.rs"]
mod arity_limits;

#[path = "src/async_host.rs"]
mod async_host;

#[path = "src/channel.rs"]
mod channel;

#[path = "src/channel_collector.rs"]
mod channel_collector;

#[path = "src/host_transfer.rs"]
mod host_transfer;

#[path = "src/map_hash_index.rs"]
mod map_hash_index;

#[path = "src/transfer.rs"]
mod transfer;
