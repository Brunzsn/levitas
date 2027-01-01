#![forbid(unsafe_code)]

//! Consolidated CLI integration test suite.
//!
//! Integration tests live as modules under `tests/src/` so the suite compiles
//! and links as one test binary.

#[path = "common/mod.rs"]
pub mod common;

#[path = "src/check_build_cli.rs"]
mod check_build_cli;

#[path = "src/cli_basic.rs"]
mod cli_basic;

#[path = "src/errors_cli.rs"]
mod errors_cli;

#[path = "src/modules_cli.rs"]
mod modules_cli;

#[path = "src/plugins_cli.rs"]
mod plugins_cli;

#[path = "src/std_env_cli.rs"]
mod std_env_cli;

#[path = "src/std_fs_cli.rs"]
mod std_fs_cli;

#[path = "src/std_json_cli.rs"]
mod std_json_cli;

#[path = "src/std_math_cli.rs"]
mod std_math_cli;

#[path = "src/std_process_cli.rs"]
mod std_process_cli;

#[path = "src/std_time_cli.rs"]
mod std_time_cli;

#[path = "src/test_runner_cli.rs"]
mod test_runner_cli;
