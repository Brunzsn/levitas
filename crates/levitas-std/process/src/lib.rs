#![forbid(unsafe_code)]

//! Bundled native module `std.process` (SPEC 10.5): running other programs
//! as separate OS processes.
//!
//! The module separates the two common scripting needs:
//!
//! - `run(program, args?, options?)` and `shell(command, options?)` run a
//!   process to completion and return a `ProcessResult` record with captured
//!   stdout/stderr as `bytes`. Output capture uses concurrent reader threads
//!   and an optional stdin writer thread, so large streams cannot deadlock
//!   on full OS pipes.
//! - `spawn(program, args?, options?)` returns a local `process` host value
//!   with optional pipe streams for interactive use. Dropping the last
//!   process handle kills and reaps a still-running child.
//!
//! Programs are started with a direct argv and no shell by default; `shell`
//! is the explicit opt-in for shell command strings. Process and stream
//! handles are local host values (not transferable across isolates or
//! channels). All blocking waits poll the child so cooperative task
//! cancellation is delivered promptly and kills/reaps the child.

use levitas_core::host::{
    Arity, HostContext, HostDescriptor, HostError, HostType, NativeModule, NativeResult,
};
use levitas_core::value::{RecordVal, Value};
use levitas_std_util::cached_descriptor;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

// ---- validation helpers ---------------------------------------------------


mod options;
mod platform;
mod process;
mod stdio;
mod values;

use options::*;
use platform::*;
use process::*;
use stdio::*;
use values::*;

fn build_process_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<ProcessHandle>::new("process")
        .display(process_display)
        .value_equality(process_eq, process_hash)
        .property("pid", process_pid_prop)
        .property("stdin", process_stdin_prop)
        .property("stdout", process_stdout_prop)
        .property("stderr", process_stderr_prop)
        .mutating_method("wait", Arity::Range(0, Some(1)), process_wait_fn)
        .mutating_method("kill", Arity::Exact(0), process_kill_fn)
        .mutating_method(
            "wait_with_output",
            Arity::Range(0, Some(1)),
            process_wait_with_output_fn,
        )
        .build()
}

thread_local! {
    // Immutable function-pointer descriptor tables are per-thread because
    // their handles are Rc-based; each isolate thread builds its own copy
    // once.
    static PROCESS_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    static INPUT_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    static OUTPUT_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    static LINES_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    static CHUNKS_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
}

fn process_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&PROCESS_DESCRIPTOR, build_process_descriptor)
}

fn build_input_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<ProcessInputHandle>::new("process_input")
        .display(input_display)
        .value_equality(input_eq, input_hash)
        .mutating_method("write_text", Arity::Exact(1), input_write_text)
        .mutating_method("write_bytes", Arity::Exact(1), input_write_bytes_fn)
        .mutating_method("flush", Arity::Exact(0), input_flush)
        .close(input_close)
        .build()
}

fn input_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&INPUT_DESCRIPTOR, build_input_descriptor)
}

fn build_output_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<ProcessOutputHandle>::new("process_output")
        .display(output_display)
        .value_equality(output_eq, output_hash)
        .mutating_method("read", Arity::Range(0, Some(1)), output_read)
        .mutating_method("read_bytes", Arity::Exact(0), output_read_bytes)
        .mutating_method("read_text", Arity::Exact(0), output_read_text)
        .mutating_method("read_line", Arity::Exact(0), output_read_line)
        .mutating_method("lines", Arity::Exact(0), output_lines)
        .mutating_method("chunks", Arity::Exact(1), output_chunks)
        .close(output_close)
        .build()
}

fn output_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&OUTPUT_DESCRIPTOR, build_output_descriptor)
}

fn build_lines_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<ProcessLinesIter>::new("process_lines")
        .iterator(lines_step)
        .close(lines_close)
        .build()
}

fn lines_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&LINES_DESCRIPTOR, build_lines_descriptor)
}

fn build_chunks_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    HostType::<ProcessChunksIter>::new("process_chunks")
        .iterator(chunks_step)
        .close(chunks_close)
        .build()
}

fn chunks_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
    cached_descriptor(&CHUNKS_DESCRIPTOR, build_chunks_descriptor)
}

/// Build the `std.process` native module descriptor (SPEC 10.5). Building
/// it runs no program, reads no environment, starts no thread, and performs
/// no process I/O; materialization is lazy on first import in the engine.
pub fn std_process_module() -> NativeModule {
    let process_desc =
        process_descriptor().expect("std.process process host descriptor must be valid");
    let input_desc =
        input_descriptor().expect("std.process input host descriptor must be valid");
    let output_desc =
        output_descriptor().expect("std.process output host descriptor must be valid");
    let lines_desc =
        lines_descriptor().expect("std.process lines host descriptor must be valid");
    let chunks_desc =
        chunks_descriptor().expect("std.process chunks host descriptor must be valid");
    NativeModule::new("std.process")
        .function("run", Arity::Range(1, Some(3)), run_fn)
        .function_with_params("shell", Arity::Range(1, Some(2)), ["command", "options"], shell_fn)
        .function("spawn", Arity::Range(1, Some(3)), spawn_fn)
        .function_with_params("which", Arity::Exact(1), ["program"], which_fn)
        .function("pid", Arity::Exact(0), pid_fn)
        .constant(
            "ProcessResult",
            Value::RecordType(values::process_result_type()),
        )
        .constant(
            "ProcessStatus",
            Value::RecordType(values::process_status_type()),
        )
        .host_type_builtin(process_desc)
        .host_type_builtin(input_desc)
        .host_type_builtin(output_desc)
        .host_type_builtin(lines_desc)
        .host_type_builtin(chunks_desc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_core::Number;

    #[test]
    fn descriptor_shape() {
        let m = std_process_module();
        assert_eq!(m.name(), "std.process");
        assert!(m.init_hook().is_none());
        m.validate().unwrap();
        let names: Vec<&str> = m.exports().iter().map(|e| e.name()).collect();
        assert_eq!(
            names,
            [
                "run",
                "shell",
                "spawn",
                "which",
                "pid",
                "ProcessResult",
                "ProcessStatus"
            ]
        );
        let arities: Vec<Option<Arity>> = m.exports().iter().map(|e| e.arity()).collect();
        assert_eq!(
            arities,
            [
                Some(Arity::Range(1, Some(3))),
                Some(Arity::Range(1, Some(2))),
                Some(Arity::Range(1, Some(3))),
                Some(Arity::Exact(1)),
                Some(Arity::Exact(0)),
                None,
                None,
            ]
        );
        let host_names: Vec<&str> = m.host_types().iter().map(|d| d.name()).collect();
        assert_eq!(
            host_names,
            [
                "process",
                "process_input",
                "process_output",
                "process_lines",
                "process_chunks"
            ]
        );
        assert!(m.host_types().iter().all(|d| d.is_local()));
    }

    #[test]
    fn validation_rules_and_messages() {
        let e = program_arg(&Value::int(1), "run", "program").unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "run() program must be a string, got int");
        let e = program_arg(&Value::str(""), "spawn", "program").unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "spawn() program must not be empty");
        let e = program_arg(&Value::str("a\0b"), "shell", "command").unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "shell() command must not contain a NUL character");

        let e = parse_args("run", &Value::int(1)).unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "run() args must be a list, got int");
        let bad = Value::list(vec![Value::str("ok"), Value::int(2)]);
        let e = parse_args("spawn", &bad).unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "spawn() args[1] must be a string, got int");
        let nul = Value::list(vec![Value::str("a\0b")]);
        let e = parse_args("run", &nul).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "run() args[0] must not contain a NUL character");

        let e = parse_stdio_mode("spawn", "stdout", &Value::str("weird")).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(
            e.message(),
            "spawn() option 'stdout' must be \"pipe\", \"inherit\", or \"null\""
        );
        let e = timeout_arg(&Value::int(-1), "wait").unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "wait() timeout_ms must not be negative");
        let e = timeout_arg(&Value::Number(Number::Float(1.5)), "wait").unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "wait() timeout_ms must be an integer, got float");
    }

    #[test]
    fn options_validation() {
        let opts = Value::map(vec![
            (Value::str("cwd"), Value::str(".")),
            (Value::str("clear_env"), Value::Bool(true)),
            (Value::str("env"), Value::map(vec![(Value::str("K"), Value::str("V"))]).unwrap()),
            (Value::str("timeout_ms"), Value::int(5)),
            (Value::str("check"), Value::Bool(true)),
            (Value::str("stdin"), Value::bytes(vec![1, 2, 3])),
            (Value::str("args"), Value::list(vec![Value::str("a")])),
        ])
        .unwrap();
        let parsed = parse_options("run", Some(&opts), OptMode::Run, false).unwrap();
        assert_eq!(parsed.args, ["a"]);
        assert_eq!(parsed.common.cwd.as_deref(), Some("."));
        assert!(parsed.common.clear_env);
        assert_eq!(parsed.common.env.as_ref().unwrap().len(), 1);
        assert_eq!(parsed.timeout_ms, Some(5));
        assert!(parsed.check);
        assert_eq!(parsed.stdin_data.as_deref(), Some(&[1, 2, 3][..]));

        let both = Value::map(vec![(Value::str("args"), Value::list(vec![]))]).unwrap();
        let e = parse_options("run", Some(&both), OptMode::Run, true).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(
            e.message(),
            "run() args cannot be given both positionally and in options"
        );

        let unknown = Value::map(vec![(Value::str("nope"), Value::int(1))]).unwrap();
        let e = parse_options("run", Some(&unknown), OptMode::Run, false).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "run() unknown option 'nope'");

        let bad_env_name = Value::map(vec![(
            Value::str("env"),
            Value::map(vec![(Value::str("A=B"), Value::str("v"))]).unwrap(),
        )])
        .unwrap();
        let e = parse_options("run", Some(&bad_env_name), OptMode::Run, false).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "run() option 'env' name must not contain '='");

        let spawn_modes = Value::map(vec![
            (Value::str("stdin"), Value::str("inherit")),
            (Value::str("stdout"), Value::str("null")),
            (Value::str("stderr"), Value::str("pipe")),
        ])
        .unwrap();
        let parsed = parse_options("spawn", Some(&spawn_modes), OptMode::Spawn, false).unwrap();
        assert_eq!(parsed.stdin_mode, StdioMode::Inherit);
        assert_eq!(parsed.stdout_mode, StdioMode::Null);
        assert_eq!(parsed.stderr_mode, StdioMode::Pipe);
    }

    #[test]
    fn record_shapes_are_stable() {
        let status = ProcessStatusData {
            exit_code: Some(3),
            signal: None,
            success: false,
            timed_out: false,
        };
        let value = process_status_value(&status);
        assert_eq!(
            value.repr(),
            "ProcessStatus { exit_code: 3, signal: none, success: false, timed_out: false }"
        );
        let result = process_result_value(ProcessResultData {
            status,
            stdout: b"out".to_vec(),
            stderr: b"err".to_vec(),
        });
        let Value::Record(rec) = &result else {
            panic!("process_result_value must build a record");
        };
        assert_eq!(rec.typ.name(), "ProcessResult");
        let names: Vec<&str> = rec.typ.fields().iter().map(String::as_str).collect();
        assert_eq!(
            names,
            ["exit_code", "signal", "success", "timed_out", "stdout", "stderr"]
        );
        assert_eq!(field(rec, "exit_code"), &Value::int(3));
        assert_eq!(field(rec, "signal"), &Value::None);
        assert_eq!(field(rec, "success"), &Value::Bool(false));
        assert_eq!(field(rec, "timed_out"), &Value::Bool(false));
        assert_eq!(field(rec, "stdout"), &Value::bytes(b"out".to_vec()));
        assert_eq!(field(rec, "stderr"), &Value::bytes(b"err".to_vec()));
    }

    fn field<'a>(rec: &'a RecordVal, name: &str) -> &'a Value {
        let pos = rec
            .typ
            .field_position(name)
            .unwrap_or_else(|| panic!("missing record field '{name}'"));
        &rec.fields[pos]
    }

    struct MinimalHost;

    impl HostContext for MinimalHost {
        fn call(&mut self, _callee: &Value, _args: &[Value]) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn callback(&mut self, _callee: &Value) -> levitas_core::Callback {
            panic!("unused callback")
        }
        fn invoke(&mut self, _callback: &levitas_core::Callback, _args: &[Value]) -> NativeResult {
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

    #[test]
    fn run_captures_stdout_and_stderr() {
        #[cfg(windows)]
        let (program, args) = ("cmd.exe", vec!["/C", "echo out& echo err 1>&2"]);
        #[cfg(not(windows))]
        let (program, args) = ("/bin/sh", vec!["-c", "printf out; printf err >&2"]);
        let arg_values = Value::list(args.iter().map(|arg| Value::str(arg)).collect());
        let mut ctx = MinimalHost;
        let result =
            run_fn(&mut ctx, &[Value::str(program), arg_values]).expect("run must succeed");
        let Value::Record(rec) = &result else {
            panic!("run must return a ProcessResult record");
        };
        assert_eq!(field(rec, "success"), &Value::Bool(true));
        assert_eq!(field(rec, "exit_code"), &Value::int(0));
        let Value::Bytes(stdout) = field(rec, "stdout") else {
            panic!("stdout must be bytes");
        };
        let Value::Bytes(stderr) = field(rec, "stderr") else {
            panic!("stderr must be bytes");
        };
        assert!(contains(stdout, b"out"), "stdout was {:?}", stdout.as_slice());
        assert!(contains(stderr, b"err"), "stderr was {:?}", stderr.as_slice());
    }

    fn quick_command() -> (String, Vec<String>) {
        #[cfg(windows)]
        {
            (
                "cmd.exe".to_string(),
                vec!["/C".to_string(), "exit 0".to_string()],
            )
        }
        #[cfg(not(windows))]
        {
            (
                "/bin/sh".to_string(),
                vec!["-c".to_string(), "exit 0".to_string()],
            )
        }
    }

    /// Regression (issue #243): `which` environment reads and `run`, `shell`,
    /// `spawn` child-process startup must serialize on the same process-wide
    /// environment lock that `std.env` mutations take.
    #[test]
    fn process_environment_reads_and_spawns_take_shared_environment_lock() {
        use std::collections::BTreeMap;
        use std::sync::mpsc::{channel, RecvTimeoutError};
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let (program, args) = quick_command();
        let guard = levitas_std_util::lock_environment();
        let barrier = Arc::new(Barrier::new(5));
        let (done_tx, done_rx) = channel::<(&'static str, Result<(), String>)>();

        let mut workers = Vec::new();
        {
            let barrier = barrier.clone();
            let done = done_tx.clone();
            let program = program.clone();
            let args = args.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let mut ctx = MinimalHost;
                let arg_values =
                    Value::list(args.iter().map(|arg| Value::str(arg)).collect());
                let result = run_fn(&mut ctx, &[Value::str_owned(program), arg_values])
                    .map(|_| ())
                    .map_err(|e| format!("{}: {}", e.kind(), e.message()));
                let _ = done.send(("run", result));
            }));
        }
        {
            let barrier = barrier.clone();
            let done = done_tx.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let mut ctx = MinimalHost;
                let result = shell_fn(&mut ctx, &[Value::str("exit 0")])
                    .map(|_| ())
                    .map_err(|e| format!("{}: {}", e.kind(), e.message()));
                let _ = done.send(("shell", result));
            }));
        }
        {
            let barrier = barrier.clone();
            let done = done_tx.clone();
            let program = program.clone();
            let args = args.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let mut ctx = MinimalHost;
                let arg_values =
                    Value::list(args.iter().map(|arg| Value::str(arg)).collect());
                let result = spawn_fn(&mut ctx, &[Value::str_owned(program), arg_values])
                    .map(|_| ())
                    .map_err(|e| format!("{}: {}", e.kind(), e.message()));
                let _ = done.send(("spawn", result));
            }));
        }
        {
            let barrier = barrier.clone();
            let done = done_tx.clone();
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                let result = match find_executable("levitas-env-lock-no-such-program-7f3a") {
                    None => Ok(()),
                    Some(path) => Err(format!("unexpected executable {}", path.display())),
                };
                let _ = done.send(("which", result));
            }));
        }
        drop(done_tx);

        barrier.wait();
        match done_rx.recv_timeout(Duration::from_millis(300)) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok((label, result)) => panic!(
                "{label} completed while the shared environment lock was held: {result:?}"
            ),
            Err(RecvTimeoutError::Disconnected) => {
                panic!("process workers exited while the shared environment lock was held")
            }
        }
        drop(guard);

        let mut results = BTreeMap::new();
        for _ in 0..4 {
            let (label, result) = done_rx
                .recv_timeout(Duration::from_secs(15))
                .expect("process operation must resume after the shared lock is released");
            results.insert(label, result);
        }
        for worker in workers {
            worker.join().expect("process lock worker thread");
        }
        assert_eq!(results.len(), 4);
        for (label, result) in results {
            assert!(result.is_ok(), "{label} failed after lock release: {result:?}");
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }
}

