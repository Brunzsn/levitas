//! Numeric literal/value representation shared by the syntax tree and the
//! runtime value model (SPEC 4.1, 4.4, 4.5): exact i64 integers and IEEE-754
//! f64 floats as distinct runtime types (`int` and `float`).

use std::fmt;

#[derive(Debug, Clone, Copy)]
pub enum Number {
    Int(i64),
    Float(f64),
}

impl Number {
    /// Convert to f64 for float arithmetic/conversion only, after the caller
    /// has established that float semantics apply. Never used for equality,
    /// ordering, or implicit int/float mixing (SPEC 4.4/4.5/5.2).
    pub fn as_f64(self) -> f64 {
        match self { Number::Int(i) => i as f64, Number::Float(f) => f }
    }
    pub fn is_nan(self) -> bool { matches!(self, Number::Float(f) if f.is_nan()) }
}

impl PartialEq for Number {
    fn eq(&self, other: &Number) -> bool { numbers_eq(*self, *other) }
}

/// Exact numeric equality (SPEC 4.4): int and float are distinct runtime
/// types and never compare equal, even when their mathematical values match.
pub fn numbers_eq(a: Number, b: Number) -> bool {
    match (a, b) {
        (Number::Int(x), Number::Int(y)) => x == y,
        (Number::Float(x), Number::Float(y)) => x == y,
        _ => false,
    }
}

/// Same-type numeric ordering (SPEC 4.5): int/int or float/float; mixed
/// numeric types are not comparable and NaN has no ordering. Callers that
/// need the mixed-type diagnostic check the operand types first.
pub fn numbers_cmp(a: Number, b: Number) -> Option<std::cmp::Ordering> {
    match (a, b) {
        (Number::Int(x), Number::Int(y)) => Some(x.cmp(&y)),
        (Number::Float(x), Number::Float(y)) => x.partial_cmp(&y),
        _ => None,
    }
}

/// Write `n` directly into `out` without allocating. Ints go through
/// `write!` of the i64 and floats through `write!` of the f64, producing
/// the canonical text form (SPEC 4.6): exact integers as decimal; float
/// 0.0/-0.0 as "0"; finite integral floats without a trailing .0 (Rust
/// Display already does this, e.g. 1.0 -> "1" and 1e20 -> the full decimal
/// digits, never exponent form); other floats via Rust Display (inf, -inf,
/// NaN). Writing through `fmt::Write` allocates nothing in the sink itself.
pub fn write_number<W: fmt::Write>(out: &mut W, n: Number) -> fmt::Result {
    match n {
        Number::Int(i) => {
            let mut buf = [0u8; 20];
            let mut pos = buf.len();
            let negative = i < 0;
            let mut magnitude = i.unsigned_abs();
            if magnitude == 0 {
                buf[pos - 1] = b'0';
                pos -= 1;
            } else {
                while magnitude > 0 {
                    pos -= 1;
                    buf[pos] = b'0' + (magnitude % 10) as u8;
                    magnitude /= 10;
                }
            }
            if negative {
                out.write_char('-')?;
            }
            out.write_str(std::str::from_utf8(&buf[pos..]).expect("ASCII digits"))
        }
        Number::Float(f) => {
            if f == 0.0 { out.write_str("0") } else { write!(out, "{}", f) }
        }
    }
}

impl fmt::Display for Number {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_number(f, *self)
    }
}
