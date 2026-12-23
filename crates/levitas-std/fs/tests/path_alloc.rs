//! Allocation evidence for std.fs path helpers, in its own test binary so
//! the counting global allocator below only measures this file's direct
//! helper calls.
//!
//! Expected counts on the current string representation (`Rc<StrVal>`,
//! with bytes inlined up to 16 bytes and a heap `String` for longer text):
//! a fresh result copied from a borrowed slice is one payload box when the
//! result fits inline (`Value::str`; 1), or heap buffer + payload box for
//! longer strings (2). A result built as an owned String (`join`) is its
//! buffer plus the `Rc<StrVal>` payload box (2): `Value::str_owned` moves
//! buffers longer than 16 bytes as-is, and copies shorter strings inline
//! while dropping the buffer. The PathBuf buffer built by join is reused as
//! that String via OsString::into_string, so join is still 2 (no extra
//! String copy, no PathBuf growth). Single-argument join and whole-path
//! basename share the caller's string Value by cloning it: 0. Empty results
//! are one inline payload box: 1.

mod common;

use common::CountingAlloc;
use levitas_core::host::{Callback, HostContext, HostError, NativeExport, NativeFn, NativeResult};
use levitas_core::Value;
use levitas_std_fs::std_fs_module;
use std::path::PathBuf;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

struct MinimalCtx;

impl HostContext for MinimalCtx {
    fn call(&mut self, _callee: &Value, _args: &[Value]) -> NativeResult {
        Err(HostError::host("unused"))
    }
    fn callback(&mut self, _callee: &Value) -> Callback {
        unreachable!("path helpers do not call back into the host")
    }
    fn invoke(&mut self, _callback: &Callback, _args: &[Value]) -> NativeResult {
        Err(HostError::host("unused"))
    }
    fn register_cell(&mut self, _cell: &Value) {}
    fn task_spawn(&mut self, _task: &Value) -> NativeResult {
        Err(HostError::host("std.task.spawn is not available in this host context"))
    }
    fn task_yield_now(&mut self) -> NativeResult {
        Err(HostError::host("std.task.yield_now is not available in this host context"))
    }
    fn check_cancelled(&mut self) -> Result<(), HostError> { Ok(()) }
    fn task_cancel(&mut self, _task: &Value) -> NativeResult {
        Err(HostError::host("std.task.cancel is not available in this host context"))
    }
    fn task_scope(&mut self, _callable: &Value, _args: &[Value], _shielded: bool) -> NativeResult {
        Err(HostError::host("std.task.scope is not available in this host context"))
    }
    fn channel_new(&mut self, _capacity: usize) -> NativeResult {
        Err(HostError::host("std.channel.channel is not available in this host context"))
    }
    fn isolate_spawn(&mut self, _callable: &Value, _args: &[Value]) -> NativeResult {
        Err(HostError::host("std.isolate.spawn is not available in this host context"))
    }
    fn interpreter_id(&self) -> u64 {
        1
    }
    fn write_stdout(&mut self, _text: &str) -> Result<(), HostError> { Ok(()) }
    fn flush_stdout(&mut self) -> Result<(), HostError> { Ok(()) }
    fn write_stderr(&mut self, _text: &str) -> Result<(), HostError> { Ok(()) }
    fn flush_stderr(&mut self) -> Result<(), HostError> { Ok(()) }
    fn read_line(&mut self, _buf: &mut String) -> Result<usize, HostError> { Ok(0) }
}

fn func(name: &str) -> NativeFn {
    let module = std_fs_module();
    for export in module.exports() {
        if let NativeExport::Function { name: export_name, func, .. } = export {
            if export_name == name {
                return *func;
            }
        }
    }
    panic!("std.fs export {name} not found")
}

fn assert_case(label: &str, func: NativeFn, args: &[Value], expected: &str, per_call: usize) {
    let mut ctx = MinimalCtx;
    let value = func(&mut ctx, args).expect(label);
    match &value {
        Value::Str(text) => assert_eq!(&**text, expected, "{label}: wrong result"),
        other => panic!("{label}: expected string, got {}", other.type_name()),
    }
    drop(value);
    const ITERATIONS: usize = 1000;
    // Warm up unmeasured, then measure the same calls.
    for _ in 0..10 {
        let value = func(&mut ctx, args).expect(label);
        drop(value);
    }
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..ITERATIONS {
            let value = func(&mut ctx, args).expect(label);
            drop(value);
        }
    });
    println!(
        "{label}: {} allocations and {} reallocations for {ITERATIONS} calls ({per_call} per call)",
        delta.allocations, delta.reallocations
    );
    assert_eq!(
        delta.allocations,
        per_call * ITERATIONS,
        "{label}: allocated {} times in {ITERATIONS} calls, expected {} per call",
        delta.allocations,
        per_call
    );
    assert_eq!(delta.reallocations, 0, "{label}: must not reallocate");
}

#[test]
fn path_helper_allocation_counts() {
    // Single test in this binary: no sibling test can allocate between
    // the counter snapshots.
    let join = func("join");
    let basename = func("basename");
    let dirname = func("dirname");
    let extension = func("extension");

    let joined = PathBuf::from("root")
        .join("dir")
        .join("file.txt")
        .to_string_lossy()
        .into_owned();
    assert_case(
        "join 3 args",
        join,
        &[Value::str("root"), Value::str("dir"), Value::str("file.txt")],
        &joined,
        2,
    );
    assert_case("join 1 arg (shared clone)", join, &[Value::str("solo")], "solo", 0);
    let joined_empty = PathBuf::from("a").join("").to_string_lossy().into_owned();
    assert_case(
        "join with empty segment",
        join,
        &[Value::str("a"), Value::str("")],
        &joined_empty,
        2,
    );

    assert_case("basename whole path (shared clone)", basename, &[Value::str("plain")], "plain", 0);
    assert_case(
        "basename substring",
        basename,
        &[Value::str("root/dir/file.txt")],
        "file.txt",
        1,
    );
    assert_case(
        "basename trailing slash (not whole)",
        basename,
        &[Value::str("plain/")],
        "plain",
        1,
    );
    assert_case("basename parent", basename, &[Value::str("..")], "..", 1);
    assert_case("basename curdir", basename, &[Value::str(".")], ".", 1);
    assert_case("basename root (empty)", basename, &[Value::str("/")], "", 1);

    assert_case(
        "dirname substring",
        dirname,
        &[Value::str("root/dir/file.txt")],
        "root/dir",
        1,
    );
    assert_case("dirname no dir (empty)", dirname, &[Value::str("plain")], "", 1);
    assert_case("dirname root", dirname, &[Value::str("/")], "/", 1);

    assert_case(
        "extension substring",
        extension,
        &[Value::str("root/dir/file.txt")],
        "txt",
        1,
    );
    assert_case("extension none (empty)", extension, &[Value::str("noext")], "", 1);
}
