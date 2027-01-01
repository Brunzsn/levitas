#![forbid(unsafe_code)]

//! Consolidated executor integration test suite.
//!
//! Regular integration tests live as modules under `tests/src/` so the whole
//! suite compiles and links as one test binary. Allocation-counting tests
//! remain separate top-level targets (`tests/*_alloc.rs`) because each
//! registers its own process-global `#[global_allocator]`.

#[path = "common/mod.rs"]
pub mod common;

#[path = "src/async_host_ops.rs"]
mod async_host_ops;

#[path = "src/async_runtime.rs"]
mod async_runtime;

#[path = "src/builtin_ids.rs"]
mod builtin_ids;

#[path = "src/bytes.rs"]
mod bytes;

#[path = "src/call_fast_path.rs"]
mod call_fast_path;

#[path = "src/cancellation/mod.rs"]
mod cancellation;

#[path = "src/cell.rs"]
mod cell;

#[path = "src/channel_collector.rs"]
mod channel_collector;

#[path = "src/channels.rs"]
mod channels;

#[path = "src/concurrency_values.rs"]
mod concurrency_values;

#[path = "src/const_container_fold.rs"]
mod const_container_fold;

#[path = "src/enumerate_loops.rs"]
mod enumerate_loops;

#[path = "src/enums_and_match.rs"]
mod enums_and_match;

#[path = "src/errors.rs"]
mod errors;

#[path = "src/formatted_strings.rs"]
mod formatted_strings;

#[path = "src/host_native.rs"]
mod host_native;

#[path = "src/isolates/mod.rs"]
mod isolates;

#[path = "src/literal_operand_sources.rs"]
mod literal_operand_sources;

#[path = "src/module_import_slots.rs"]
mod module_import_slots;

#[path = "src/module_slot_width.rs"]
mod module_slot_width;

#[path = "src/module_snapshot.rs"]
mod module_snapshot;

#[path = "src/module_transfer.rs"]
mod module_transfer;

#[path = "src/modules.rs"]
mod modules;

#[path = "src/place_global.rs"]
mod place_global;

#[path = "src/place_sources.rs"]
mod place_sources;

#[path = "src/split_runtime.rs"]
mod split_runtime;

#[path = "src/std_env.rs"]
mod std_env;

#[path = "src/std_fs.rs"]
mod std_fs;

#[path = "src/std_json.rs"]
mod std_json;

#[path = "src/std_math.rs"]
mod std_math;

#[path = "src/std_process.rs"]
mod std_process;

#[path = "src/std_time.rs"]
mod std_time;

#[path = "src/task_collector.rs"]
mod task_collector;

#[path = "src/vm_global_fast_paths.rs"]
mod vm_global_fast_paths;

#[path = "src/vm_index_computed.rs"]
mod vm_index_computed;

#[path = "src/vm_loop_step.rs"]
mod vm_loop_step;

#[path = "src/vm_regression.rs"]
mod vm_regression;

#[path = "src/vm_slice_format.rs"]
mod vm_slice_format;

#[path = "src/vm_specific.rs"]
mod vm_specific;

#[path = "src/vm_temp_clear_safepoint.rs"]
mod vm_temp_clear_safepoint;
