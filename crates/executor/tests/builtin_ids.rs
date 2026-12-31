#![forbid(unsafe_code)]

//! Regression coverage for issue #181: compile-time `BuiltinId` resolution
//! and the borrowed static builtin call paths. Exercises every builtin's
//! value/error arms (including keyword rejection), evaluation order and
//! uninitialized-argument precedence, shadowed/rebound builtin names,
//! first-class builtin values, COW isolation, REPL sessions, and the
//! host/native stdio and display boundaries.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use levitas_core::host::{HostType, NativeModule, NativeResult, ScriptStdio};
use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

pub mod common;
use common::TempProject;

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).unwrap_or_else(|e| panic!("lex failed: {e:?}\nsource:\n{src}"));
    parser::parse(tokens).unwrap_or_else(|e| panic!("parse failed: {e:?}\nsource:\n{src}"))
}

fn format_outcome(res: Result<Option<Value>, levitas_core::RuntimeError>) -> String {
    match res {
        Ok(Some(v)) => format!("ok:{}", v.repr()),
        Ok(None) => "ok:none".to_string(),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn run_vm(src: &str) -> String {
    let stmts = parse(src);
    let mut vm = Interpreter::new();
    format_outcome(vm.run_repl(&stmts))
}

fn check(name: &str, src: &str, expected: &str) {
    let actual = run_vm(src);
    assert_eq!(actual, expected, "case {name}:\nsource:\n{src}");
}

fn check_err(name: &str, src: &str, kind: &str, msg: &str, line: usize) {
    check(name, src, &format!("err:{kind}:{msg}:{line}"));
}

#[test]
fn builtin_values_cover_every_interface() {
    check(
        "length_shapes",
        "m = {\"a\": 1, \"b\": 2}\n[length([1, 2]), length(\"héllo\"), length(b\"abc\"), length(m)]",
        "ok:[2, 5, 3, 2]",
    );
    check(
        "type_shapes",
        "[type(none), type(true), type(1), type(1.5), type(\"s\"), type(b\"s\"), type([1]), type({}), type(x => x), type(length)]",
        "ok:[\"none\", \"bool\", \"int\", \"float\", \"string\", \"bytes\", \"list\", \"map\", \"function\", \"function\"]",
    );
    check(
        "string_shapes",
        "[string(\"raw\"), string(1), string(1.5), string(true), string(none), string([1, \"a\"]), string({\"k\": 1})]",
        "ok:[\"raw\", \"1\", \"1.5\", \"true\", \"none\", \"[1, \\\"a\\\"]\", \"{\\\"k\\\": 1}\"]",
    );
    check(
        "bytes_shapes",
        "[bytes(\"hi\"), bytes([0, 255]), bytes(b\"xy\")]",
        "ok:[b\"hi\", b\"\\x00\\xff\", b\"xy\"]",
    );
    check(
        "integer_float_boolean_shapes",
        "[integer(true), integer(\" 42 \"), integer(3.9), float(false), float(\"2.5\"), float(3), boolean(none), boolean(false), boolean(0), boolean(\"\")]",
        "ok:[1, 42, 3, 0, 2.5, 3, false, false, true, true]",
    );
    check(
        "abs_min_max_shapes",
        "[abs(-5), abs(-2.5), min(3, 1, 2), max(1.5, 2.0, 2.5), min(\"b\", \"a\"), max(b\"a\", b\"b\")]",
        "ok:[5, 2.5, 1, 2.5, \"a\", b\"b\"]",
    );
    check_err("min_max_mixed_numeric", "[min(1, 2.5), max(1, 2.5)]", "type", "cannot compare float and int", 1);
    check(
        "min_max_same_type",
        "[min(1, 2), max(1, 2), min(2.0, 1.0), max(2.0, 1.0), min(3, 3), max(3.0, 3.0)]",
        "ok:[1, 2, 1, 2, 3, 3]",
    );
    check(
        "enumerate_range_now_args",
        r#"[enumerate([7, 8]), enumerate("aé"), enumerate(b"hi"), enumerate({"k": 1}), range(1, 5, 2), type(range(3)), type(now()), args(), length(args())]"#,
        "ok:[[Pair { first: 0, second: 7 }, Pair { first: 1, second: 8 }], [Pair { first: 0, second: \"a\" }, Pair { first: 1, second: \"é\" }], [Pair { first: 0, second: 104 }, Pair { first: 1, second: 105 }], [Pair { first: 0, second: \"k\" }], [1, 3], \"list\", \"float\", [], 0]",
    );
}

#[test]
fn every_builtin_arity_type_value_and_keyword_error_is_exact() {
    // length
    check_err("length_arity0", "length()", "arity", "length() expects 1 argument(s), got 0", 1);
    check_err("length_arity2", "length(1, 2)", "arity", "length() expects 1 argument(s), got 2", 1);
    check_err("length_type", "length(1)", "type", "length() of 1 (type int)", 1);
    check_err("length_kw", "length([1], x=1)", "arity", "length() does not accept keyword arguments", 1);
    check_err("length_kw_only", "length(x=[1])", "arity", "length() does not accept keyword arguments", 1);

    // type / string / boolean / now / args
    check_err("type_arity0", "type()", "arity", "type() expects 1 argument(s), got 0", 1);
    check_err("type_arity2", "type(1, 2)", "arity", "type() expects 1 argument(s), got 2", 1);
    check_err("type_kw", "type(x=1)", "arity", "type() does not accept keyword arguments", 1);
    check_err("string_arity0", "string()", "arity", "string() expects 1 argument(s), got 0", 1);
    check_err("string_arity2", "string(1, 2)", "arity", "string() expects 1 argument(s), got 2", 1);
    check_err("string_kw", "string(x=1)", "arity", "string() does not accept keyword arguments", 1);
    check_err("boolean_arity0", "boolean()", "arity", "boolean() expects 1 argument(s), got 0", 1);
    check_err("boolean_arity2", "boolean(1, 2)", "arity", "boolean() expects 1 argument(s), got 2", 1);
    check_err("boolean_kw", "boolean(x=true)", "arity", "boolean() does not accept keyword arguments", 1);
    check_err("now_arity1", "now(1)", "arity", "now() expects 0 argument(s), got 1", 1);
    check_err("now_kw", "now(x=1)", "arity", "now() does not accept keyword arguments", 1);
    check_err("args_arity1", "args(1)", "arity", "args() expects 0 argument(s), got 1", 1);
    check_err("args_kw", "args(x=1)", "arity", "args() does not accept keyword arguments", 1);

    // bytes
    check_err("bytes_arity0", "bytes()", "arity", "bytes() expects 1 argument(s), got 0", 1);
    check_err("bytes_arity2", "bytes(1, 2)", "arity", "bytes() expects 1 argument(s), got 2", 1);
    check_err("bytes_type", "bytes(5)", "type", "cannot convert int to bytes", 1);
    check_err("bytes_none", "bytes(none)", "type", "cannot convert none to bytes", 1);
    check_err("bytes_range", "bytes([256])", "value", "byte value must be in 0..255", 1);
    check_err("bytes_float", "bytes([1.5])", "type", "byte must be an integer, got float", 1);
    check_err("bytes_elem_type", "bytes([\"x\"])", "type", "byte must be an integer, got string", 1);
    check_err("bytes_kw", "bytes(x=1)", "arity", "bytes() does not accept keyword arguments", 1);

    // integer
    check_err("integer_arity0", "integer()", "arity", "integer() expects 1 argument(s), got 0", 1);
    check_err("integer_arity2", "integer(1, 2)", "arity", "integer() expects 1 argument(s), got 2", 1);
    check_err("integer_invalid_str", "integer(\"bad\")", "value", "invalid integer: \"bad\"", 1);
    check_err("integer_none", "integer(none)", "type", "cannot convert none to integer", 1);
    check_err("integer_overflow", "integer(float(\"1e30\"))", "value", "cannot convert number to integer", 1);
    check_err("integer_kw", "integer(x=1)", "arity", "integer() does not accept keyword arguments", 1);

    // float
    check_err("float_arity0", "float()", "arity", "float() expects 1 argument(s), got 0", 1);
    check_err("float_arity2", "float(1, 2)", "arity", "float() expects 1 argument(s), got 2", 1);
    check_err("float_invalid_str", "float(\"bad\")", "value", "invalid float: \"bad\"", 1);
    check_err("float_none", "float(none)", "type", "cannot convert none to float", 1);
    check_err("float_kw", "float(x=1)", "arity", "float() does not accept keyword arguments", 1);

    // abs
    check_err("abs_arity0", "abs()", "arity", "abs() expects 1 argument(s), got 0", 1);
    check_err("abs_arity2", "abs(1, 2)", "arity", "abs() expects 1 argument(s), got 2", 1);
    check_err("abs_type", "abs(\"x\")", "type", "abs() argument must be a number, got string", 1);
    check_err("abs_overflow", "abs(integer(\"-9223372036854775808\"))", "value", "integer overflow", 1);
    check_err("abs_kw", "abs(x=1)", "arity", "abs() does not accept keyword arguments", 1);

    // min / max
    check_err("min_arity0", "min()", "arity", "min() expects at least 1 argument, got 0", 1);
    check_err("max_arity0", "max()", "arity", "max() expects at least 1 argument, got 0", 1);
    check_err("min_type", "min(1, \"a\")", "type", "cannot compare string and int", 1);
    check_err("max_type", "max(\"a\", 1)", "type", "cannot compare int and string", 1);
    check_err("min_nan", "min(float(\"NaN\"), 1.0)", "value", "cannot compare NaN", 1);
    check_err("min_mixed_numeric", "min(1, 1.0)", "type", "cannot compare float and int", 1);
    check_err("min_kw", "min(x=1)", "arity", "min() does not accept keyword arguments", 1);
    check_err("max_kw", "max(x=1)", "arity", "max() does not accept keyword arguments", 1);

    // enumerate
    check_err("enumerate_arity0", "enumerate()", "arity", "enumerate() expects 1 argument(s), got 0", 1);
    check_err("enumerate_arity2", "enumerate([1], 2)", "arity", "enumerate() expects 1 argument(s), got 2", 1);
    check_err("enumerate_type", "enumerate(1)", "type", "enumerate() expects a list, string, map or bytes, got int", 1);
    check_err("enumerate_kw", "enumerate(x=[1])", "arity", "enumerate() does not accept keyword arguments", 1);

    // range
    check_err("range_arity0", "range()", "arity", "range() expects 1 or 2 or 3 argument(s), got 0", 1);
    check_err("range_arity4", "range(1, 2, 3, 4)", "arity", "range() expects 1 or 2 or 3 argument(s), got 4", 1);
    check_err("range_step0", "range(0, 5, 0)", "value", "range() step must not be zero", 1);
    check_err("range_large", "range(0, 10000001)", "value", "range() is too large", 1);
    check_err("range_type", "range(none)", "type", "range() argument must be an integer, got none", 1);
    check_err("range_float", "range(1.5)", "type", "range() argument must be an integer, got float", 1);
    check_err("range_kw", "range(x=1)", "arity", "range() does not accept keyword arguments", 1);

    // input (error arms only: no read is attempted before validation)
    check_err("input_arity2", "input(1, 2)", "arity", "input() expects 0 or 1 argument(s), got 2", 1);
    check_err("input_kw", "input(x=1)", "arity", "input() does not accept keyword arguments", 1);

    // print (keyword error; stdio success/error covered separately)
    check_err("print_kw", "print(x=1)", "arity", "print() does not accept keyword arguments", 1);

    // exit (all error arms before process::exit)
    check_err("exit_arity2", "exit(1, 2)", "arity", "exit() expects 0 or 1 argument(s), got 2", 1);
    check_err("exit_type", "exit(\"x\")", "type", "exit() argument must be an integer, got string", 1);
    check_err("exit_bool", "exit(true)", "type", "exit() argument must be an integer, got bool", 1);
    check_err("exit_float", "exit(1.5)", "type", "exit() argument must be an integer, got float", 1);
    check_err("exit_kw", "exit(code=0)", "arity", "exit() does not accept keyword arguments", 1);
}

#[test]
fn evaluation_order_and_uninitialized_argument_precedence() {
    // Argument evaluation errors outrank arity and keyword rejection.
    check(
        "uninit_arg_before_arity",
        "function f() {\n  try {\n    abs(x, 1)\n  } catch e {\n    return [e.kind, e.message]\n  }\n  x = -3\n  return \"no\"\n}\nf()",
        "ok:[\"undefined\", \"local variable 'x' is used before assignment\"]",
    );
    check(
        "uninit_keyword_value",
        "function f() {\n  try {\n    length(k=x)\n  } catch e {\n    return [e.kind, e.message]\n  }\n  x = [1]\n  return \"no\"\n}\nf()",
        "ok:[\"undefined\", \"local variable 'x' is used before assignment\"]",
    );
    check(
        "uninit_arg_before_keyword",
        "function f() {\n  try {\n    length(x, k=1)\n  } catch e {\n    return [e.kind, e.message]\n  }\n  x = [1]\n  return \"no\"\n}\nf()",
        "ok:[\"undefined\", \"local variable 'x' is used before assignment\"]",
    );
    // Error lines come from the argument-expression source line.
    check(
        "uninit_arg_line",
        "function f() {\n  abs(x, 1)\n  x = -3\n}\nf()",
        "err:undefined:local variable 'x' is used before assignment:2",
    );
    check(
        "uninit_keyword_line",
        "function f() {\n  length(k=x)\n  x = [1]\n}\nf()",
        "err:undefined:local variable 'x' is used before assignment:2",
    );
    check(
        "uninit_capture_line",
        "function make() {\n  inner = () => abs(c, 1)\n  inner()\n  c = [1]\n}\nmake()",
        "err:undefined:local variable 'c' is used before assignment:2",
    );
    check(
        "uninit_capture_message",
        "function make() {\n  inner = () => abs(c, 1)\n  try {\n    inner()\n  } catch e {\n    return [e.kind, e.message]\n  }\n  c = [1]\n  return \"no\"\n}\nmake()",
        "ok:[\"undefined\", \"local variable 'c' is used before assignment\"]",
    );

    // Side-effectful arguments evaluate strictly left-to-right, including
    // nested builtin calls and five-argument min/max (borrowed stack path).
    check(
        "argument_side_effect_order",
        "log = []\nfunction mark(v) { log.append(v); return v }\nbest = max(mark(1), mark(7), mark(3), mark(5), mark(2))\nw = min(abs(mark(-4)), integer(float(mark(9))), abs(mark(2)))\n[log, best, w]",
        "ok:[[1, 7, 3, 5, 2, -4, 9, 2], 7, 2]",
    );

    // Keyword arguments are evaluated in source order before keyword
    // rejection; the rejection error line is the call line.
    check(
        "keyword_argument_evaluation_order",
        "log = []\nfunction mark(v) { log.append(v); return v }\ncaught = none\ntry {\n  length(mark([1]), x=mark(2))\n} catch e {\n  caught = [e.kind, e.message]\n}\n[log, caught]",
        "ok:[[[1], 2], [\"arity\", \"length() does not accept keyword arguments\"]]",
    );
    check(
        "keyword_rejection_line",
        "log = []\nfunction mark(v) { log.append(v); return v }\nlength(mark([1]), x=mark(2))",
        "err:arity:length() does not accept keyword arguments:3",
    );
}

#[test]
fn shadowed_and_rebound_builtin_names() {
    check(
        "parameter_shadow",
        "function f(length) { return length([1, 2]) }\nf(x => 42)",
        "ok:42",
    );
    check(
        "local_shadow",
        "function f() { length = x => 43; return length([1, 2]) }\nf()",
        "ok:43",
    );
    check(
        "global_shadow",
        "length = x => 44\nlength([1, 2])",
        "ok:44",
    );
    check(
        "captured_shadow",
        "function make() { length = x => 45; return () => length([1, 2]) }\nmake()()",
        "ok:45",
    );
    check(
        "unshadowed_sibling_builtin",
        "function f(length) { return abs(length) }\nf(-5)",
        "ok:5",
    );
}

#[test]
fn first_class_builtin_values_equality_display_and_dynamic_calls() {
    check(
        "first_class_values",
        "f = length\ng = length\np = print\n[type(f), string(f), f == g, f == p, f == length, min == max, [length, abs][1](-5), {\"f\": type}[\"f\"](1)]",
        "ok:[\"function\", \"<builtin length>\", true, false, true, false, 5, \"int\"]",
    );
    check(
        "dynamic_call_errors_and_success",
        "f = length\na = none\ntry { f() } catch e { a = [e.kind, e.message] }\nb = none\ntry { f(x=[1]) } catch e { b = [e.kind, e.message] }\nc = f([1, 2, 3])\n[a, b, c]",
        "ok:[[\"arity\", \"length() expects 1 argument(s), got 0\"], [\"arity\", \"length() does not accept keyword arguments\"], 3]",
    );
    check(
        "dynamic_arity_line",
        "f = length\nf()",
        "err:arity:length() expects 1 argument(s), got 0:2",
    );
    check(
        "dynamic_keyword_line",
        "f = length\nf(x=[1])",
        "err:arity:length() does not accept keyword arguments:2",
    );
}

#[test]
fn borrowed_builtins_preserve_cow_and_ownership() {
    check(
        "cow_and_ownership",
        "xs = [1, 2]\nn = length(xs)\nys = range(3)\nzs = range(3)\nys.append(9)\nen = enumerate(xs)\nxs.append(3)\nb = b\"hi\"\nc = bytes(b)\nc.append(33)\ns = \"abc\"\nt = string(s)\n[n, ys, zs, en, xs, b, c, s, t]",
        "ok:[2, [0, 1, 2, 9], [0, 1, 2], [Pair { first: 0, second: 1 }, Pair { first: 1, second: 2 }], [1, 2, 3], b\"hi\", b\"hi!\", \"abc\", \"abc\"]",
    );
}

fn repl(interp: &mut Interpreter, src: &str) -> String {
    let stmts = parse(src);
    format_outcome(interp.run_repl(&stmts))
}

#[test]
fn repl_session_preserves_static_builtin_values_and_calls() {
    let mut interp = Interpreter::new();
    assert_eq!(repl(&mut interp, "f = length"), "ok:none");
    assert_eq!(repl(&mut interp, "f([1, 2, 3])"), "ok:3");
    assert_eq!(repl(&mut interp, "string(f)"), "ok:\"<builtin length>\"");
    assert_eq!(repl(&mut interp, "type(f)"), "ok:\"function\"");
    assert_eq!(repl(&mut interp, "abs(-8)"), "ok:8");
    assert_eq!(repl(&mut interp, "[f == length, min(4, 9)]"), "ok:[true, 4]");
}

struct StdioLog {
    writes: Vec<String>,
    flushes: usize,
    fail_write: bool,
    fail_flush: bool,
    fail_read: bool,
    input: Option<String>,
}

struct TestStdio {
    log: Rc<RefCell<StdioLog>>,
}

impl ScriptStdio for TestStdio {
    fn read_line(&mut self, buf: &mut String) -> Result<usize, std::io::Error> {
        let mut log = self.log.borrow_mut();
        if log.fail_read {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "read boom"));
        }
        if let Some(text) = log.input.take() {
            buf.push_str(&text);
            Ok(text.len())
        } else {
            Ok(0)
        }
    }
    fn write(&mut self, text: &str) -> Result<(), std::io::Error> {
        let mut log = self.log.borrow_mut();
        if log.fail_write {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "boom"));
        }
        log.writes.push(text.to_string());
        Ok(())
    }
    fn flush(&mut self) -> Result<(), std::io::Error> {
        let mut log = self.log.borrow_mut();
        log.flushes += 1;
        if log.fail_flush {
            return Err(std::io::Error::new(std::io::ErrorKind::Other, "flush boom"));
        }
        Ok(())
    }
    fn write_stderr(&mut self, _text: &str) -> Result<(), std::io::Error> {
        Ok(())
    }
    fn flush_stderr(&mut self) -> Result<(), std::io::Error> {
        Ok(())
    }
}

fn run_with_stdio(src: &str, config: StdioLog) -> (String, StdioLog) {
    let log = Rc::new(RefCell::new(config));
    let mut interp = Interpreter::new();
    interp.set_stdio(Box::new(TestStdio { log: log.clone() }));
    let outcome = {
        let stmts = parse(src);
        format_outcome(interp.run_repl(&stmts))
    };
    let snapshot = std::mem::replace(
        &mut *log.borrow_mut(),
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: false,
            fail_flush: false,
            fail_read: false,
            input: None,
        },
    );
    (outcome, snapshot)
}

#[test]
fn print_and_input_stdio_boundaries_and_errors() {
    let config = StdioLog {
        writes: Vec::new(),
        flushes: 0,
        fail_write: false,
        fail_flush: false,
        fail_read: false,
        input: None,
    };
    let (outcome, log) = run_with_stdio("print(\"a\", 1, [2])", config);
    assert_eq!(outcome, "ok:none");
    assert_eq!(log.writes, vec!["a 1 [2]\n".to_string()]);
    assert_eq!(log.flushes, 1);

    let (outcome, log) = run_with_stdio(
        "print(1)",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: true,
            fail_flush: false,
            fail_read: false,
            input: None,
        },
    );
    assert_eq!(outcome, "err:io:print() failed: boom:1");
    assert!(log.writes.is_empty());
    assert_eq!(log.flushes, 0);

    let (outcome, log) = run_with_stdio(
        "print(1)",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: false,
            fail_flush: true,
            fail_read: false,
            input: None,
        },
    );
    assert_eq!(outcome, "err:io:print() failed: flush boom:1");
    assert_eq!(log.writes, vec!["1\n".to_string()]);
    assert_eq!(log.flushes, 1);

    let (outcome, log) = run_with_stdio(
        "input(\"> \")",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: false,
            fail_flush: false,
            fail_read: false,
            input: Some("hello\r\n".to_string()),
        },
    );
    assert_eq!(outcome, "ok:\"hello\"");
    assert_eq!(log.writes, vec!["> ".to_string()]);
    assert_eq!(log.flushes, 1);

    let (outcome, log) = run_with_stdio(
        "input()",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: false,
            fail_flush: false,
            fail_read: false,
            input: Some("world\n".to_string()),
        },
    );
    assert_eq!(outcome, "ok:\"world\"");
    assert!(log.writes.is_empty());
    assert_eq!(log.flushes, 0);

    let (outcome, _) = run_with_stdio(
        "input(\"> \")",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: true,
            fail_flush: false,
            fail_read: false,
            input: Some("x\n".to_string()),
        },
    );
    assert_eq!(outcome, "err:io:input() failed: boom:1");

    let (outcome, log) = run_with_stdio(
        "input(\"> \")",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: false,
            fail_flush: true,
            fail_read: false,
            input: Some("x\n".to_string()),
        },
    );
    assert_eq!(outcome, "err:io:input() failed: flush boom:1");
    assert_eq!(log.writes, vec!["> ".to_string()]);
    assert_eq!(log.flushes, 1);

    let (outcome, _) = run_with_stdio(
        "input(\"> \")",
        StdioLog {
            writes: Vec::new(),
            flushes: 0,
            fail_write: false,
            fail_flush: false,
            fail_read: true,
            input: None,
        },
    );
    assert_eq!(outcome, "err:io:input() failed: read boom:1");
}

struct Probe;

static PROBE_DISPLAYS: AtomicUsize = AtomicUsize::new(0);

fn probe_display(_: &Probe) -> String {
    PROBE_DISPLAYS.fetch_add(1, Ordering::SeqCst);
    "probe!".to_string()
}

fn probe_fn(_ctx: &mut dyn levitas_core::host::HostContext, _args: &[Value]) -> NativeResult {
    let desc = HostType::<Probe>::new("b181probe")
        .display(probe_display)
        .build()?;
    desc.wrap(Probe)
}

#[test]
fn host_display_boundary_invoked_exactly_once_per_rendering() {
    PROBE_DISPLAYS.store(0, Ordering::SeqCst);
    let module = NativeModule::new("myapp.b181host")
        .host_type(
            HostType::<Probe>::new("b181probe")
                .display(probe_display)
                .build()
                .expect("probe descriptor"),
        )
        .function("probe", levitas_core::host::Arity::Exact(0), probe_fn);
    let project = TempProject::new("builtin181host");
    let mut interp = Interpreter::new();
    interp.register_native_module(module).expect("register host module");
    interp.set_project_root(project.dir.clone());
    let stmts = parse(
        "from myapp.b181host import probe\nh = probe()\na = string(h)\nmsg = none\ntry { length(h) } catch e { msg = e.message }\nb = string(h)\n[a, msg, b, type(h)]",
    );
    let result = interp
        .run_repl(&stmts)
        .expect("script should run")
        .expect("trailing value")
        .repr();
    assert_eq!(
        result,
        "[\"probe!\", \"length() of probe! (type host)\", \"probe!\", \"host\"]"
    );
    // One display per rendering: string(h), the length() type-error repr,
    // and string(h) again. The fast arm must not evaluate the error repr a
    // second time before delegating.
    assert_eq!(PROBE_DISPLAYS.load(Ordering::SeqCst), 3);
}
