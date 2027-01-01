#![forbid(unsafe_code)]

//! Shared helpers for the bundled `std.*` native modules: checked argument
//! conversions, common validation messages, callable checks, host
//! descriptor caching, and the buffered line/chunk read state machine used
//! by file and process streams.

use levitas_core::host::{HostDescriptor, HostError};
use levitas_core::Number;
use levitas_core::value::Value;
use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};

/// Process-wide lock serializing script-visible access to the process
/// environment across bundled native modules.
///
/// `std.env` reads and mutates the environment (`setenv`/`remove_var`), while
/// `std.process` reads it for executable lookup and shell selection and
/// snapshots it when spawning a child process. Isolates run on separate OS
/// threads in the same process, and on Unix mutating the environment while
/// another thread reads it — directly or through `Command::spawn` — is a data
/// race. Every script-level environment read/mutation and every child spawn
/// must therefore hold this one lock.
///
/// The lock is not reentrant: callers must not acquire it again while holding
/// a guard.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Acquire the process-wide environment lock.
///
/// Poisoning is ignored because the lock guards OS-owned environment state
/// rather than a Rust value that could be left partially updated.
pub fn lock_environment() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn string_arg<'a>(value: &'a Value, func: &str, what: &str) -> Result<&'a str, HostError> {
    match value {
        Value::Str(s) => Ok(&**s),
        other => Err(HostError::type_error(format!(
            "{}() {} must be a string, got {}",
            func,
            what,
            other.type_name()
        ))),
    }
}

pub fn bytes_arg<'a>(value: &'a Value, func: &str, what: &str) -> Result<&'a [u8], HostError> {
    match value {
        Value::Bytes(data) => Ok(data.as_slice()),
        other => Err(HostError::type_error(format!(
            "{}() {} must be bytes, got {}",
            func,
            what,
            other.type_name()
        ))),
    }
}

pub fn validate_no_nul(text: &str, func: &str, what: &str) -> Result<(), HostError> {
    if text.contains('\0') {
        return Err(HostError::value(format!(
            "{}() {} must not contain a NUL character",
            func, what
        )));
    }
    Ok(())
}

/// Require an actual runtime `int` at an int-only stdlib site (SPEC 5.7):
/// floats are never coerced, even when integral; convert explicitly with
/// `integer(f)`. All non-int values fail with kind `"type"`.
fn integer_value(value: &Value, func: &str, what: &str) -> Result<i64, HostError> {
    match value {
        Value::Number(Number::Int(i)) => Ok(*i),
        other => Err(HostError::type_error(format!(
            "{}() {} must be an integer, got {}",
            func,
            what,
            other.type_name()
        ))),
    }
}

/// Integer-rule argument converted to `usize`; the exact value must be at
/// least `minimum` and fit in `usize`.
pub fn integer_arg(
    value: &Value,
    func: &str,
    what: &str,
    minimum: i64,
) -> Result<usize, HostError> {
    let n = integer_value(value, func, what)?;
    if n < minimum {
        let msg = if minimum > 0 {
            format!("{}() {} must be positive", func, what)
        } else {
            format!("{}() {} must not be negative", func, what)
        };
        return Err(HostError::value(msg));
    }
    usize::try_from(n).map_err(|_| HostError::value(format!("{}() {} is too large", func, what)))
}

/// Integer-rule argument for a millisecond timeout: non-negative and
/// returned as `u64`.
pub fn timeout_arg(value: &Value, func: &str) -> Result<u64, HostError> {
    let ms = integer_value(value, func, "timeout_ms")?;
    if ms < 0 {
        return Err(HostError::value(format!(
            "{}() timeout_ms must not be negative",
            func
        )));
    }
    Ok(ms as u64)
}

/// Validate an environment-variable name (non-empty, no `=`, no NUL).
/// `label` names the checked item in diagnostics (`name` or
/// `option 'env' name`).
pub fn validate_name(name: &str, func: &str, label: &str) -> Result<(), HostError> {
    if name.is_empty() {
        return Err(HostError::value(format!(
            "{}() {} must not be empty",
            func, label
        )));
    }
    if name.contains('=') {
        return Err(HostError::value(format!(
            "{}() {} must not contain '='",
            func, label
        )));
    }
    if name.contains('\0') {
        return Err(HostError::value(format!(
            "{}() {} must not contain a NUL character",
            func, label
        )));
    }
    Ok(())
}

/// Validate an environment-variable value (no NUL). `label` names the
/// checked item in diagnostics (`value` or `option 'env' value`).
pub fn validate_value(value: &str, func: &str, label: &str) -> Result<(), HostError> {
    validate_no_nul(value, func, label)
}

/// Whether `value` is a function value a scope/shield/isolate task may
/// invoke (SPEC 6.7, 10.7): a user function/closure, a builtin, or a native
/// function.
pub fn is_callable(value: &Value) -> bool {
    matches!(
        value,
        Value::VmFunction(_) | Value::NativeFunction(_) | Value::Builtin(_) | Value::BuiltinRef(_)
    )
}

/// Validate a callable first argument, reporting `{func}() first argument
/// must be callable, got TYPE` on failure.
pub fn require_callable(value: &Value, func: &str) -> Result<(), HostError> {
    if is_callable(value) {
        Ok(())
    } else {
        Err(HostError::type_error(format!(
            "{}() first argument must be callable, got {}",
            func,
            value.type_name()
        )))
    }
}

/// Fetch a per-thread cached immutable host descriptor graph, building it
/// on first use. Host descriptors are immutable function-pointer tables
/// whose handles are `Rc`-based, so each isolate thread owns its own copy.
pub fn cached_descriptor(
    slot: &'static std::thread::LocalKey<RefCell<Option<Rc<HostDescriptor>>>>,
    build: fn() -> Result<Rc<HostDescriptor>, HostError>,
) -> Result<Rc<HostDescriptor>, HostError> {
    slot.with(|slot| {
        if let Some(descriptor) = slot.borrow().clone() {
            return Ok(descriptor);
        }
        let descriptor = build()?;
        *slot.borrow_mut() = Some(descriptor.clone());
        Ok(descriptor)
    })
}

/// Behavior of the shared buffered readers when their backing reader has
/// been closed or is absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingReader {
    /// Treat an absent reader as end-of-stream.
    Eof,
    /// Raise the caller-provided closed error.
    Error,
}

const CHUNK_SIZE: usize = 8192;

/// Read one line from a buffered, optionally positioned reader, stripping a
/// trailing `\n` or `\r\n`. Returns `Ok(None)` at EOF with no bytes read.
/// `buf` retains unread bytes and `pos` indexes the next unread byte.
pub fn read_line_bytes<R: Read>(
    reader: &mut Option<R>,
    buf: &mut Vec<u8>,
    pos: &mut usize,
    missing: MissingReader,
    mut io_error: impl FnMut(std::io::Error) -> HostError,
    closed: impl Fn() -> HostError,
) -> Result<Option<Vec<u8>>, HostError> {
    let mut line = Vec::new();
    loop {
        if *pos >= buf.len() {
            buf.clear();
            *pos = 0;
            let mut chunk = [0u8; CHUNK_SIZE];
            let n = match reader.as_mut() {
                Some(reader) => reader.read(&mut chunk).map_err(&mut io_error)?,
                None => match missing {
                    MissingReader::Eof => {
                        if line.is_empty() {
                            return Ok(None);
                        }
                        break;
                    }
                    MissingReader::Error => return Err(closed()),
                },
            };
            if n == 0 {
                if line.is_empty() {
                    return Ok(None);
                }
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let start = *pos;
        if let Some(i) = buf[start..].iter().position(|&b| b == b'\n') {
            line.extend_from_slice(&buf[start..start + i + 1]);
            *pos = start + i + 1;
            break;
        } else {
            line.extend_from_slice(&buf[start..]);
            *pos = buf.len();
        }
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    Ok(Some(line))
}

/// Read up to `max` bytes (`None` reads to end of stream) from a buffered,
/// optionally positioned reader. Bytes already buffered are drained first.
pub fn read_up_to<R: Read>(
    reader: &mut Option<R>,
    buf: &mut Vec<u8>,
    pos: &mut usize,
    max: Option<usize>,
    missing: MissingReader,
    mut io_error: impl FnMut(std::io::Error) -> HostError,
    closed: impl Fn() -> HostError,
) -> Result<Vec<u8>, HostError> {
    let mut out = Vec::new();
    if *pos < buf.len() {
        let available = buf.len() - *pos;
        let take = match max {
            Some(m) => m.min(available),
            None => available,
        };
        out.extend_from_slice(&buf[*pos..*pos + take]);
        *pos += take;
        if *pos == buf.len() {
            buf.clear();
            *pos = 0;
        }
    }
    if let Some(m) = max {
        if out.len() >= m {
            return Ok(out);
        }
    }
    let want = max.map(|m| m - out.len());
    let reader = match reader.as_mut() {
        Some(reader) => reader,
        None => match missing {
            MissingReader::Eof => return Ok(out),
            MissingReader::Error => return Err(closed()),
        },
    };
    match want {
        None => {
            reader.read_to_end(&mut out).map_err(&mut io_error)?;
        }
        Some(mut left) => {
            let mut chunk = [0u8; CHUNK_SIZE];
            while left > 0 {
                let want_now = left.min(chunk.len());
                let n = reader
                    .read(&mut chunk[..want_now])
                    .map_err(&mut io_error)?;
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&chunk[..n]);
                left -= n;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use levitas_core::host::{Arity, HostContext, HostType, NativeFnVal, NativeResult};
    use levitas_core::value::{Captures, VmFunctionVal};
    use std::io::{self, Cursor};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Reader that hands out at most `chunk` bytes per `read`, forcing the
    /// shared readers through multiple refills.
    struct Chunked {
        data: Vec<u8>,
        pos: usize,
        chunk: usize,
    }

    impl Read for Chunked {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.chunk.min(buf.len()).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    fn io_err(e: io::Error) -> HostError {
        HostError::io(e.to_string())
    }

    #[test]
    fn line_reader_strips_crlf_and_handles_eof() {
        let mut reader = Some(Chunked {
            data: b"a\r\nb\nc".to_vec(),
            pos: 0,
            chunk: 2,
        });
        let mut buf = Vec::new();
        let mut pos = 0;
        let missing = MissingReader::Eof;
        let closed = || HostError::host("closed");
        assert_eq!(
            read_line_bytes(&mut reader, &mut buf, &mut pos, missing, io_err, closed).unwrap(),
            Some(b"a".to_vec())
        );
        assert_eq!(
            read_line_bytes(&mut reader, &mut buf, &mut pos, missing, io_err, closed).unwrap(),
            Some(b"b".to_vec())
        );
        assert_eq!(
            read_line_bytes(&mut reader, &mut buf, &mut pos, missing, io_err, closed).unwrap(),
            Some(b"c".to_vec())
        );
        assert_eq!(
            read_line_bytes(&mut reader, &mut buf, &mut pos, missing, io_err, closed).unwrap(),
            None
        );
    }

    #[test]
    fn chunk_reader_drains_prefetched_bytes_then_reads_more() {
        let mut reader = Some(Cursor::new(b"line1\nrest-of-data".to_vec()));
        let mut buf = Vec::new();
        let mut pos = 0;
        let missing = MissingReader::Eof;
        let closed = || HostError::host("closed");
        assert_eq!(
            read_line_bytes(&mut reader, &mut buf, &mut pos, missing, io_err, closed).unwrap(),
            Some(b"line1".to_vec())
        );
        assert_eq!(
            read_up_to(&mut reader, &mut buf, &mut pos, Some(4), missing, io_err, closed).unwrap(),
            b"rest".to_vec()
        );
        assert_eq!(
            read_up_to(&mut reader, &mut buf, &mut pos, Some(0), missing, io_err, closed).unwrap(),
            Vec::<u8>::new()
        );
        assert_eq!(
            read_up_to(&mut reader, &mut buf, &mut pos, None, missing, io_err, closed).unwrap(),
            b"-of-data".to_vec()
        );
        assert_eq!(
            read_up_to(&mut reader, &mut buf, &mut pos, None, missing, io_err, closed).unwrap(),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn missing_reader_eof_and_error_modes() {
        let mut reader: Option<Cursor<Vec<u8>>> = None;
        let mut buf = Vec::new();
        let mut pos = 0;
        assert_eq!(
            read_line_bytes(&mut reader, &mut buf, &mut pos, MissingReader::Eof, io_err, || HostError::host("closed"))
                .unwrap(),
            None
        );
        assert_eq!(
            read_up_to(&mut reader, &mut buf, &mut pos, None, MissingReader::Eof, io_err, || HostError::host("closed"))
                .unwrap(),
            Vec::<u8>::new()
        );
        let err = read_line_bytes(
            &mut reader,
            &mut buf,
            &mut pos,
            MissingReader::Error,
            io_err,
            || HostError::host("closed"),
        )
        .unwrap_err();
        assert_eq!(err.message(), "closed");
        let err = read_up_to(
            &mut reader,
            &mut buf,
            &mut pos,
            Some(3),
            MissingReader::Error,
            io_err,
            || HostError::host("closed"),
        )
        .unwrap_err();
        assert_eq!(err.message(), "closed");
    }

    fn assert_error<T: std::fmt::Debug>(
        result: Result<T, HostError>,
        kind: &str,
        message: &str,
    ) {
        let err = result.err().expect("expected an error");
        assert_eq!(err.kind(), kind);
        assert_eq!(err.message(), message);
    }

    #[test]
    fn argument_conversion_helpers_accept_and_reject_exactly() {
        assert_eq!(string_arg(&Value::str("hello"), "run", "name").unwrap(), "hello");
        assert_error(
            string_arg(&Value::int(1), "run", "name"),
            "type",
            "run() name must be a string, got int",
        );
        let bytes = Value::bytes(vec![1, 2, 3]);
        assert_eq!(bytes_arg(&bytes, "write", "data").unwrap(), &[1, 2, 3]);
        assert_error(
            bytes_arg(&Value::str("x"), "write", "data"),
            "type",
            "write() data must be bytes, got string",
        );

        assert_eq!(integer_arg(&Value::int(0), "f", "count", 0).unwrap(), 0);
        assert_eq!(integer_arg(&Value::int(7), "f", "count", 0).unwrap(), 7);
        // Floats are never coerced, even when integral (SPEC 5.7).
        assert_error(
            integer_arg(&Value::float(7.0), "f", "count", 0),
            "type",
            "f() count must be an integer, got float",
        );
        assert_error(
            integer_arg(&Value::float(-0.0), "f", "count", 0),
            "type",
            "f() count must be an integer, got float",
        );
        assert_error(
            integer_arg(&Value::float(1.5), "f", "count", 0),
            "type",
            "f() count must be an integer, got float",
        );
        assert_error(
            integer_arg(&Value::float(f64::NAN), "f", "count", 0),
            "type",
            "f() count must be an integer, got float",
        );
        assert_error(
            integer_arg(&Value::float(f64::INFINITY), "f", "count", 0),
            "type",
            "f() count must be an integer, got float",
        );
        assert_error(
            integer_arg(&Value::float(9223372036854775808.0), "f", "count", 0),
            "type",
            "f() count must be an integer, got float",
        );
        assert_error(
            integer_arg(&Value::Bool(true), "f", "count", 0),
            "type",
            "f() count must be an integer, got bool",
        );
        assert_error(
            integer_arg(&Value::int(-1), "f", "count", 0),
            "value",
            "f() count must not be negative",
        );
        assert_error(
            integer_arg(&Value::int(0), "f", "size", 1),
            "value",
            "f() size must be positive",
        );
        assert_eq!(integer_arg(&Value::int(1), "f", "size", 1).unwrap(), 1);

        assert_eq!(timeout_arg(&Value::int(0), "wait").unwrap(), 0);
        assert_eq!(
            timeout_arg(&Value::int(i64::MAX), "wait").unwrap(),
            i64::MAX as u64
        );
        assert_error(
            timeout_arg(&Value::float(5.0), "wait"),
            "type",
            "wait() timeout_ms must be an integer, got float",
        );
        assert_error(
            timeout_arg(&Value::int(-1), "wait"),
            "value",
            "wait() timeout_ms must not be negative",
        );
        assert_error(
            timeout_arg(&Value::float(1.5), "wait"),
            "type",
            "wait() timeout_ms must be an integer, got float",
        );
        assert_error(
            timeout_arg(&Value::Bool(false), "wait"),
            "type",
            "wait() timeout_ms must be an integer, got bool",
        );
    }

    #[test]
    fn validation_helpers_report_exact_values() {
        assert!(validate_no_nul("plain", "open", "path").is_ok());
        assert_error(
            validate_no_nul("a\0b", "open", "path"),
            "value",
            "open() path must not contain a NUL character",
        );
        assert!(validate_value("plain", "run", "value").is_ok());
        assert_error(
            validate_value("a\0b", "run", "option 'env' value"),
            "value",
            "run() option 'env' value must not contain a NUL character",
        );

        assert!(validate_name("PATH", "set", "name").is_ok());
        assert_error(
            validate_name("", "get", "name"),
            "value",
            "get() name must not be empty",
        );
        assert_error(
            validate_name("A=B", "set", "name"),
            "value",
            "set() name must not contain '='",
        );
        assert_error(
            validate_name("A\0B", "remove", "name"),
            "value",
            "remove() name must not contain a NUL character",
        );
        assert_error(
            validate_name("", "run", "option 'env' name"),
            "value",
            "run() option 'env' name must not be empty",
        );
        assert_error(
            validate_name("A=B", "run", "option 'env' name"),
            "value",
            "run() option 'env' name must not contain '='",
        );
        assert_error(
            validate_name("A\0B", "run", "option 'env' name"),
            "value",
            "run() option 'env' name must not contain a NUL character",
        );
    }

    fn dummy_native(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
        Ok(Value::None)
    }

    #[test]
    fn callable_checks_cover_all_function_forms() {
        let callables = [
            Value::Builtin("print".to_string()),
            Value::BuiltinRef("print"),
            Value::NativeFunction(Rc::new(NativeFnVal::new_sync(
                "m",
                "f",
                Arity::exact(0),
                dummy_native,
                0,
            ))),
            Value::VmFunction(Rc::new(VmFunctionVal {
                name: None,
                proto_id: 0,
                captures: Captures::Empty,
                module_id: 0,
                module_identity: None,
                interpreter_id: 0,
            })),
        ];
        for value in &callables {
            assert!(is_callable(value), "{} must be callable", value.type_name());
            assert!(require_callable(value, "std.isolate.spawn").is_ok());
        }
        for value in [
            Value::None,
            Value::int(1),
            Value::str("x"),
            Value::list(vec![]),
        ] {
            assert!(!is_callable(&value), "{} must not be callable", value.type_name());
            let err = require_callable(&value, "std.task.scope").unwrap_err();
            assert_eq!(err.kind(), "type");
            assert_eq!(
                err.message(),
                format!(
                    "std.task.scope() first argument must be callable, got {}",
                    value.type_name()
                )
            );
        }
    }

    static BUILD_CALLS: AtomicUsize = AtomicUsize::new(0);
    static FAILED_BUILD_CALLS: AtomicUsize = AtomicUsize::new(0);

    thread_local! {
        static TEST_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
        static FAILING_DESCRIPTOR: RefCell<Option<Rc<HostDescriptor>>> = const { RefCell::new(None) };
    }

    fn build_test_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
        BUILD_CALLS.fetch_add(1, Ordering::SeqCst);
        HostType::<i64>::new("cached_test")
            .property("value", |_ctx, state| Ok(Value::int(*state)))
            .build()
    }

    fn build_failing_descriptor() -> Result<Rc<HostDescriptor>, HostError> {
        FAILED_BUILD_CALLS.fetch_add(1, Ordering::SeqCst);
        Err(HostError::host("descriptor build failed"))
    }

    #[test]
    fn cached_descriptor_builds_once_and_reuses_identity() {
        BUILD_CALLS.store(0, Ordering::SeqCst);
        let first = cached_descriptor(&TEST_DESCRIPTOR, build_test_descriptor).unwrap();
        assert_eq!(BUILD_CALLS.load(Ordering::SeqCst), 1);
        let second = cached_descriptor(&TEST_DESCRIPTOR, build_test_descriptor).unwrap();
        assert!(Rc::ptr_eq(&first, &second));
        assert_eq!(BUILD_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(first.name(), "cached_test");

        struct Ctx;
        impl HostContext for Ctx {
            fn call(&mut self, _callee: &Value, _args: &[Value]) -> NativeResult {
                Err(HostError::host("unused"))
            }
            fn callback(&mut self, _callee: &Value) -> levitas_core::Callback {
                panic!("unused callback")
            }
            fn invoke(
                &mut self,
                _callback: &levitas_core::Callback,
                _args: &[Value],
            ) -> NativeResult {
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
        let wrapped = first.wrap(11i64).unwrap();
        let Value::Host(host) = &wrapped else {
            panic!("expected a host value");
        };
        let mut ctx = Ctx;
        let value = host
            .property(&mut ctx, "value")
            .expect("cached descriptor keeps its property behavior");
        assert_eq!(value, Value::int(11));
    }

    #[test]
    fn cached_descriptor_does_not_cache_errors() {
        FAILED_BUILD_CALLS.store(0, Ordering::SeqCst);
        for _ in 0..2 {
            let err = cached_descriptor(&FAILING_DESCRIPTOR, build_failing_descriptor)
                .err()
                .expect("build must fail");
            assert_eq!(err.kind(), "host");
            assert_eq!(err.message(), "descriptor build failed");
        }
        assert_eq!(
            FAILED_BUILD_CALLS.load(Ordering::SeqCst),
            2,
            "a failed build must not populate the cache"
        );
    }
}
