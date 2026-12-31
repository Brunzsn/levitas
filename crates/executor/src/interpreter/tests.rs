use super::*;

use super::loader::ImportKind;

use levitas_core::Number;

use levitas_core::RuntimeError;

use levitas_syntax::{lexer, parser};

use std::time::Duration;


fn run_source(source: &str) -> IResult<Option<Value>> {
    let tokens = lexer::lex(source).map_err(|e| RuntimeError::new(0, e.to_string()))?;
    let stmts = parser::parse(tokens).map_err(|e| RuntimeError::new(0, e.to_string()))?;
    let mut interp = Interpreter::new();
    interp.run_repl(&stmts)
}


fn ok_value(source: &str) -> Value {
    run_source(source).unwrap().expect("expected a trailing value")
}

fn repr_of(source: &str) -> String { ok_value(source).repr() }

fn err_contains(source: &str, needle: &str) {
    let err = run_source(source).unwrap_err();
    assert!(err.msg().contains(needle), "expected {:?} in {:?}", needle, err.msg());
}


fn run_value(source: &str) -> Value {
    run_source(source).unwrap().expect("trailing expression value")
}


fn assert_number(source: &str, expected: f64) {
    // Legacy numeric-value helper for value-only assertions: accepts either
    // split numeric runtime type as long as its numeric value matches.
    match run_value(source) {
        Value::Number(Number::Int(i)) => assert_eq!(i as f64, expected),
        Value::Number(Number::Float(f)) => assert_eq!(f, expected),
        other => panic!("expected number {}, got {}", expected, other.repr()),
    }
}


fn assert_bool(source: &str, expected: bool) {
    match run_value(source) {
        Value::Bool(b) => assert_eq!(b, expected),
        other => panic!("expected bool {}, got {}", expected, other.repr()),
    }
}


fn assert_repr(source: &str, expected: &str) {
    assert_eq!(run_value(source).repr(), expected);
}


fn assert_error(source: &str, expected: &str) {
    let e = run_source(source).unwrap_err();
    assert!(e.msg().contains(expected), "expected error containing {:?}, got {:?}", expected, e.msg());
}


fn eval_value(source: &str) -> Value {
    run_source(source).unwrap().expect("trailing value")
}


fn eval_repr(source: &str) -> String {
    eval_value(source).repr()
}


fn eval_display(source: &str) -> String { format!("{}", eval_value(source)) }


fn assert_display(source: &str, expected: &str) {
    assert_eq!(eval_display(source), expected, "source: {}", source);
}


fn assert_int(source: &str, expected: i64) {
    let v = eval_value(source);
    assert!(matches!(v, Value::Number(Number::Int(n)) if n == expected), "source {} got {}", source, v.repr());
}


fn assert_float(source: &str, expected: f64) {
    let v = eval_value(source);
    assert!(matches!(v, Value::Number(Number::Float(f)) if f == expected), "source {} got {}", source, v.repr());
}


fn value_of(source: &str) -> Value {
    run_source(source).unwrap().expect("value")
}


fn display_of(source: &str) -> String {
    let value = run_source(source).unwrap_or_else(|e| panic!("run failed: {e}")).expect("value");
    format!("{value}")
}


fn nan_key_error(source: &str) {
    let err = run_source(source).unwrap_err();
    assert_eq!(err.msg(), "cannot use NaN as a map key", "source: {source}");
    assert_eq!(err.kind(), "value", "source: {source}");
}


fn nan_ok(source: &str) -> Value {
    run_source(source).unwrap().expect("trailing expression value")
}


fn run_on(interp: &mut Interpreter, source: &str) -> IResult<Option<Value>> {
    let tokens = lexer::lex(source).map_err(|e| RuntimeError::new(0, e.to_string()))?;
    let stmts = parser::parse(tokens).map_err(|e| RuntimeError::new(0, e.to_string()))?;
    interp.run_repl(&stmts)
}


// ---- method dispatch tests (SPEC 5.5, 6.3, 6.4, 7.1-7.6) ----

fn val(source: &str) -> Value {
    run_source(source).unwrap().expect("trailing value")
}

fn err_msg(source: &str) -> String {
    run_source(source).unwrap_err().into_parts().1
}

// Legacy test helper: all call sites pass whole-number values that source
// integer literals evaluate to; build exact int values under split semantics.
fn num(n: f64) -> Value { Value::int(n as i64) }

fn list(items: Vec<Value>) -> Value { Value::list(items) }

fn map_of(items: Vec<(Value, Value)>) -> Value { Value::map(items).expect("valid map") }

fn s(text: &str) -> Value { Value::str(text) }

mod records;
mod methods;
mod scoping;
mod values;
mod control;
mod runtime;
