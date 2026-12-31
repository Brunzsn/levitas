#![forbid(unsafe_code)]

//! Bundled native module `std.math` (SPEC 10.5): exact integer helpers and
//! rounding functions. Pure value functions; no host values and no further
//! float functions (trigonometry, logarithms, `is_nan`, ... are not part of
//! the v1 surface). Declared through the NativeModule descriptor API
//! (SPEC 10.6); materialization is lazy (first import) in the engine.

use levitas_core::host::{Arity, HostContext, HostError, NativeModule, NativeResult};
use levitas_core::Number;
use levitas_core::value::{pair_record, Value};

/// Build the `std.math` native module descriptor. Building the descriptor
/// runs no module code and allocates no namespace; the engine materializes
/// the exports once, on first import.
pub fn math_module() -> NativeModule {
    NativeModule::new("std.math")
        .constant("pi", Value::float(std::f64::consts::PI))
        .constant("e", Value::float(std::f64::consts::E))
        .function_with_params("idiv", Arity::Exact(2), ["a", "b"], idiv_fn)
        .function_with_params("divmod", Arity::Exact(2), ["a", "b"], divmod_fn)
        .function_with_params("floor", Arity::Exact(1), ["x"], floor_fn)
        .function_with_params("ceil", Arity::Exact(1), ["x"], ceil_fn)
        .function_with_params("round", Arity::Exact(1), ["x"], round_fn)
}

/// `std.math` integer helpers require an actual runtime `int` (SPEC 10.5):
/// floats are never coerced, even when integral; convert explicitly with
/// `integer(f)`. Non-int arguments raise kind `"type"`.
fn integer_arg(value: &Value, label: &str) -> Result<i64, HostError> {
    match value {
        Value::Number(Number::Int(i)) => Ok(*i),
        other => Err(HostError::type_error(format!(
            "{label} must be an integer, got {}",
            other.type_name()
        ))),
    }
}

/// Exact floor division [q, r] with `q = floor(a / b)` (toward negative
/// infinity) and `r = a - q * b`, so `r` has the sign of `b` or is 0.
/// Computed in i128 so no intermediate can overflow before the one
/// genuine overflow case (`i64::MIN / -1`) is reported.
fn floor_divmod_pair(a: i64, b: i64) -> Result<(i64, i64), HostError> {
    if b == 0 {
        return Err(HostError::new("zero_division", "division by zero"));
    }
    if a == i64::MIN && b == -1 {
        return Err(HostError::value("integer overflow"));
    }
    let (a128, b128) = (i128::from(a), i128::from(b));
    let mut q = a128 / b128;
    let mut r = a128 % b128;
    // Rust `/` truncates toward zero; adjust to floor division whenever the
    // truncating remainder disagrees in sign with the divisor.
    if r != 0 && ((r < 0) != (b128 < 0)) {
        q -= 1;
        r += b128;
    }
    let q = i64::try_from(q).map_err(|_| HostError::value("integer overflow"))?;
    let r = i64::try_from(r).map_err(|_| HostError::value("integer overflow"))?;
    Ok((q, r))
}

fn idiv_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let a = integer_arg(&args[0], "idiv() argument")?;
    let b = integer_arg(&args[1], "idiv() argument")?;
    let (q, _r) = floor_divmod_pair(a, b)?;
    Ok(Value::int(q))
}

fn divmod_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let a = integer_arg(&args[0], "divmod() argument")?;
    let b = integer_arg(&args[1], "divmod() argument")?;
    let (q, r) = floor_divmod_pair(a, b)?;
    Ok(pair_record(Value::int(q), Value::int(r)))
}

#[derive(Clone, Copy)]
enum Rounding {
    Floor,
    Ceil,
    Round,
}

impl Rounding {
    fn apply(self, f: f64) -> f64 {
        match self {
            // `f64::round` rounds halfway cases away from zero (SPEC 10.5).
            Rounding::Floor => f.floor(),
            Rounding::Ceil => f.ceil(),
            Rounding::Round => f.round(),
        }
    }
}

/// Exact integer rounding (SPEC 10.5): integers are returned unchanged; a
/// float is rounded to the exact integer result, which must lie in the
/// i64 range. Non-numbers raise `NAME() argument must be a number, got
/// TYPE` (kind `"type"`); NaN, infinite, or out-of-range results raise
/// `cannot convert number to integer` (kind `"value"`).
fn rounded_int(value: &Value, name: &str, mode: Rounding) -> Result<i64, HostError> {
    let n = match value {
        Value::Number(n) => *n,
        other => {
            return Err(HostError::type_error(format!(
                "{name}() argument must be a number, got {}",
                other.type_name()
            )));
        }
    };
    match n {
        Number::Int(i) => Ok(i),
        Number::Float(f) => {
            let r = mode.apply(f);
            // `r` must be finite and in [-2^63, 2^63) to convert exactly.
            if !r.is_finite()
                || r < -9_223_372_036_854_775_808.0
                || r >= 9_223_372_036_854_775_808.0
            {
                return Err(HostError::value("cannot convert number to integer"));
            }
            Ok(r as i64)
        }
    }
}

fn floor_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(rounded_int(&args[0], "floor", Rounding::Floor)?))
}

fn ceil_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(rounded_int(&args[0], "ceil", Rounding::Ceil)?))
}

fn round_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(rounded_int(&args[0], "round", Rounding::Round)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_divmod_pair_signs_and_examples() {
        assert_eq!(floor_divmod_pair(7, 2).unwrap(), (3, 1));
        assert_eq!(floor_divmod_pair(-7, 2).unwrap(), (-4, 1));
        assert_eq!(floor_divmod_pair(7, -2).unwrap(), (-4, -1));
        assert_eq!(floor_divmod_pair(-7, -2).unwrap(), (3, -1));
        assert_eq!(floor_divmod_pair(0, -3).unwrap(), (0, 0));
        assert_eq!(floor_divmod_pair(6, 3).unwrap(), (2, 0));
        assert_eq!(floor_divmod_pair(-6, 3).unwrap(), (-2, 0));
        assert_eq!(floor_divmod_pair(i64::MIN, 1).unwrap(), (i64::MIN, 0));
        assert_eq!(floor_divmod_pair(i64::MIN, i64::MIN).unwrap(), (1, 0));
        assert_eq!(floor_divmod_pair(5, i64::MIN).unwrap(), (-1, 5 + i64::MIN));
        assert_eq!(floor_divmod_pair(-5, i64::MIN).unwrap(), (0, -5));
    }

    #[test]
    fn floor_divmod_pair_zero_and_overflow() {
        let e = floor_divmod_pair(1, 0).unwrap_err();
        assert_eq!(e.kind(), "zero_division");
        assert_eq!(e.message(), "division by zero");
        let e = floor_divmod_pair(i64::MIN, -1).unwrap_err();
        assert_eq!(e.kind(), "value");
        assert_eq!(e.message(), "integer overflow");
    }

    #[test]
    fn integer_arg_requires_actual_int_and_reports_split_types() {
        assert_eq!(integer_arg(&Value::int(-7), "idiv() argument").unwrap(), -7);
        for (value, label) in [
            (Value::float(7.0), "idiv() argument"),
            (Value::float(-7.0), "idiv() argument"),
            (Value::float(1.5), "idiv() argument"),
            (Value::float(f64::NAN), "divmod() argument"),
            (Value::float(f64::INFINITY), "idiv() argument"),
        ] {
            let e = integer_arg(&value, label).unwrap_err();
            assert_eq!(e.kind(), "type");
            assert_eq!(e.message(), format!("{label} must be an integer, got float"));
        }
        let e = integer_arg(&Value::str("x"), "idiv() argument").unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "idiv() argument must be an integer, got string");
        let e = integer_arg(&Value::Bool(true), "divmod() argument").unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "divmod() argument must be an integer, got bool");
    }

    #[test]
    fn divmod_returns_pair_record() {
        let mut ctx = DummyContext;
        let out = divmod_fn(&mut ctx, &[Value::int(-7), Value::int(2)]).unwrap();
        let Value::Record(rec) = out else { panic!("divmod must return Pair record") };
        assert_eq!(rec.typ.name(), "Pair");
        assert_eq!(rec.typ.fields(), &["first".to_string(), "second".to_string()]);
        assert_eq!(rec.fields, vec![Value::int(-4), Value::int(1)]);
        let e = divmod_fn(&mut ctx, &[Value::float(-7.0), Value::int(2)]).unwrap_err();
        assert_eq!(e.kind(), "type");
        assert_eq!(e.message(), "divmod() argument must be an integer, got float");
    }

    struct DummyContext;

    impl HostContext for DummyContext {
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
            Err(HostError::host("unused"))
        }
        fn task_yield_now(&mut self) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn check_cancelled(&mut self) -> Result<(), HostError> { Ok(()) }
        fn task_cancel(&mut self, _task: &Value) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn task_scope(&mut self, _callable: &Value, _args: &[Value], _shielded: bool) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn channel_new(&mut self, _capacity: usize) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn isolate_spawn(&mut self, _callable: &Value, _args: &[Value]) -> NativeResult {
            Err(HostError::host("unused"))
        }
        fn interpreter_id(&self) -> u64 { 1 }
        fn write_stdout(&mut self, _text: &str) -> Result<(), HostError> { Ok(()) }
        fn flush_stdout(&mut self) -> Result<(), HostError> { Ok(()) }
        fn write_stderr(&mut self, _text: &str) -> Result<(), HostError> { Ok(()) }
        fn flush_stderr(&mut self) -> Result<(), HostError> { Ok(()) }
        fn read_line(&mut self, _buf: &mut String) -> Result<usize, HostError> { Ok(0) }
    }

    #[test]
    fn rounded_int_floor_ceil_round() {
        let cases = [
            (Value::int(3), 3, 3, 3),
            (Value::int(-3), -3, -3, -3),
            (Value::float(2.0), 2, 2, 2),
            (Value::float(2.5), 2, 3, 3),
            (Value::float(-2.5), -3, -2, -3),
            (Value::float(2.4), 2, 3, 2),
            (Value::float(-2.4), -3, -2, -2),
            (Value::float(2.6), 2, 3, 3),
            (Value::float(-2.6), -3, -2, -3),
            (Value::float(0.5), 0, 1, 1),
            (Value::float(-0.5), -1, 0, -1),
            (Value::float(-0.0), 0, 0, 0),
            (
                Value::float(-9223372036854775808.0),
                i64::MIN,
                i64::MIN,
                i64::MIN,
            ),
        ];
        for (v, f, c, r) in cases {
            assert_eq!(
                rounded_int(&v, "floor", Rounding::Floor).unwrap(),
                f,
                "{v:?}"
            );
            assert_eq!(rounded_int(&v, "ceil", Rounding::Ceil).unwrap(), c, "{v:?}");
            assert_eq!(
                rounded_int(&v, "round", Rounding::Round).unwrap(),
                r,
                "{v:?}"
            );
        }
    }

    #[test]
    fn rounded_int_errors() {
        for (name, mode) in [
            ("floor", Rounding::Floor),
            ("ceil", Rounding::Ceil),
            ("round", Rounding::Round),
        ] {
            let e = rounded_int(&Value::str("x"), name, mode).unwrap_err();
            assert_eq!(e.kind(), "type");
            assert_eq!(
                e.message(),
                format!("{name}() argument must be a number, got string")
            );
            for bad in [
                f64::NAN,
                f64::INFINITY,
                f64::NEG_INFINITY,
                1e30,
                -1e30,
                9223372036854775808.0,
            ] {
                let e = rounded_int(&Value::float(bad), name, mode).unwrap_err();
                assert_eq!(e.kind(), "value", "{name} {bad}");
                assert_eq!(e.message(), "cannot convert number to integer");
            }
        }
        let e = rounded_int(&Value::float(9223372036854774784.0), "ceil", Rounding::Ceil).unwrap();
        assert_eq!(e, 9223372036854774784);
    }

    #[test]
    fn descriptor_shape() {
        let m = math_module();
        assert_eq!(m.name(), "std.math");
        assert!(m.init_hook().is_none());
        m.validate().unwrap();
        let names: Vec<&str> = m.exports().iter().map(|e| e.name()).collect();
        assert_eq!(
            names,
            ["pi", "e", "idiv", "divmod", "floor", "ceil", "round"]
        );
    }
}
