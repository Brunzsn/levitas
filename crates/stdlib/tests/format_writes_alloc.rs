//! Allocation-counting evidence for direct-write formatting.
//!
//! This integration-test binary contains a single test and installs its
//! own counting global allocator, so the deltas below are isolated to
//! this file's calls: no sibling test in this binary allocates between
//! snapshots. It proves:
//!
//! - `string(number)`/`string(list)` allocate exactly the result buffer
//!   plus the `Rc<StrVal>` payload box (2 per call), with no formatting
//!   temporaries; `Value::str_owned` moves a long buffer into the heap
//!   variant and copies short text inline;
//! - `string(str)` allocates nothing (the input Rc is cloned);
//! - `print(a, b)` allocates exactly one output buffer per call.

mod common;

use common::CountingAlloc;
use levitas_core::host::ScriptStdio;
use levitas_core::Value;
use levitas_stdlib::call_builtin_with_stdio;
use std::hint::black_box;

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc::new();

struct SinkStdio;

impl ScriptStdio for SinkStdio {
    fn read_line(&mut self, _buf: &mut String) -> Result<usize, std::io::Error> { Ok(0) }
    fn write(&mut self, _text: &str) -> Result<(), std::io::Error> { Ok(()) }
    fn flush(&mut self) -> Result<(), std::io::Error> { Ok(()) }
    fn write_stderr(&mut self, _text: &str) -> Result<(), std::io::Error> { Ok(()) }
    fn flush_stderr(&mut self) -> Result<(), std::io::Error> { Ok(()) }
}

#[test]
fn string_and_print_direct_writes_allocate_result_only() {
    let mut stdio = SinkStdio;
    // Every receiver/argument is built before the measured regions.
    let text = Value::str("hello");
    let number = Value::int(1234567);
    let float = Value::float(1.5);
    let list = Value::list(vec![Value::int(1), Value::str("a"), Value::Bool(true), Value::float(1.5)]);

    let exercise = |stdio: &mut SinkStdio, iterations: usize| {
        for _ in 0..iterations {
            black_box(call_builtin_with_stdio("string", &[number.clone()], 1, &[], stdio).unwrap());
            black_box(call_builtin_with_stdio("string", &[float.clone()], 1, &[], stdio).unwrap());
            black_box(call_builtin_with_stdio("string", &[text.clone()], 1, &[], stdio).unwrap());
            black_box(call_builtin_with_stdio("string", &[list.clone()], 1, &[], stdio).unwrap());
            black_box(call_builtin_with_stdio("print", &[number.clone(), text.clone()], 1, &[], stdio).unwrap());
        }
    };

    // Warm up (one-off lazy state), then measure each path separately.
    exercise(&mut stdio, 10);

    // string(number): result String buffer + Rc<StrVal> payload box = 2/call.
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            black_box(call_builtin_with_stdio("string", &[number.clone()], 1, &[], &mut stdio).unwrap());
        }
    });
    assert_eq!(delta.events(), (2000, 0), "string(int) must allocate only buffer+Rc per call");

    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            black_box(call_builtin_with_stdio("string", &[float.clone()], 1, &[], &mut stdio).unwrap());
        }
    });
    assert_eq!(delta.events(), (2000, 0), "string(float) must allocate only buffer+Rc per call");

    // string(str): the input Rc is cloned -- zero allocations.
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            black_box(call_builtin_with_stdio("string", &[text.clone()], 1, &[], &mut stdio).unwrap());
        }
    });
    assert_eq!(delta.events(), (0, 0), "string(str) must allocate nothing");

    // string(list): Display reuses the single-pass repr writer into the
    // one result buffer -- buffer + Rc box = 2/call, no repr temp.
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            black_box(call_builtin_with_stdio("string", &[list.clone()], 1, &[], &mut stdio).unwrap());
        }
    });
    assert_eq!(delta.events(), (2000, 0), "string(list) must allocate only buffer+Rc per call");

    // print(number, str): one output buffer per call, no per-arg Strings,
    // no join buffer; the None result allocates nothing.
    let (delta, ()) = GLOBAL.measure(|| {
        for _ in 0..1000 {
            black_box(call_builtin_with_stdio("print", &[number.clone(), text.clone()], 1, &[], &mut stdio).unwrap());
        }
    });
    assert_eq!(delta.events(), (1000, 0), "print must allocate exactly one output buffer per call");
}
