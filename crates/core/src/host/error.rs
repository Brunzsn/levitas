//! Host error kinds, HostError, NativeResult, and arity validation.

use super::*;

/// Stable Levitas error kinds used by the host API (SPEC 6.2).
pub const KIND_HOST: &str = "host";

pub const KIND_IO: &str = "io";

pub const KIND_TYPE: &str = "type";

pub const KIND_VALUE: &str = "value";

pub const KIND_ARITY: &str = "arity";

pub const KIND_PARSE: &str = "parse";

pub const KIND_TASK: &str = "task";

pub const KIND_CHANNEL: &str = "channel";

pub const KIND_CANCELLED: &str = "cancelled";

/// An error crossing the native boundary. Returning it from a native
/// callable raises a catchable script error value with the same kind
/// and message, so an error produced by a script callee (via
/// HostContext::call) re-raises as an equal error value when returned
/// unchanged (SPEC 10.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    kind: String,
    message: String,
}

impl HostError {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        HostError { kind: kind.into(), message: message.into() }
    }
    pub fn host(message: impl Into<String>) -> Self { Self::new(KIND_HOST, message) }
    pub fn io(message: impl Into<String>) -> Self { Self::new(KIND_IO, message) }
    pub fn type_error(message: impl Into<String>) -> Self { Self::new(KIND_TYPE, message) }
    pub fn value(message: impl Into<String>) -> Self { Self::new(KIND_VALUE, message) }
    pub fn arity(message: impl Into<String>) -> Self { Self::new(KIND_ARITY, message) }
    pub fn parse(message: impl Into<String>) -> Self { Self::new(KIND_PARSE, message) }
    pub fn task(message: impl Into<String>) -> Self { Self::new(KIND_TASK, message) }
    pub fn channel(message: impl Into<String>) -> Self { Self::new(KIND_CHANNEL, message) }
    pub fn cancelled(message: impl Into<String>) -> Self { Self::new(KIND_CANCELLED, message) }
    /// The cooperative-cancellation error (SPEC 6.7/10.6): kind
    /// `"cancelled"`, message `task cancelled`.
    pub fn task_cancelled() -> Self { Self::cancelled("task cancelled") }

    pub fn kind(&self) -> &str { &self.kind }
    pub fn message(&self) -> &str { &self.message }
    pub fn to_value(&self) -> Value { Value::error(self.kind.clone(), self.message.clone()) }

    pub fn from_error_value(value: &Value) -> Option<HostError> {
        match value {
            Value::Error(payload) => Some(HostError::new(payload.kind.as_str(), payload.message.as_str())),
            _ => None,
        }
    }
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.message)
    }
}

impl std::error::Error for HostError {}

impl From<crate::error::RuntimeError> for HostError {
    fn from(e: crate::error::RuntimeError) -> Self {
        let (kind, msg, _line) = e.into_parts();
        HostError::new(kind, msg)
    }
}

pub type NativeResult = Result<Value, HostError>;

/// Largest declared arity accepted for native and plugin callables.
///
/// The bound is far above any realistic native signature while keeping static
/// signature construction a small constant. Arity metadata is validated at
/// registration/load so a descriptor cannot force unbounded static signature
/// construction or diagnostic allocation; `Arity::describe` also summarizes
/// arbitrarily wide ranges even for unvalidated values.
pub const MAX_ARITY: usize = 1024;

/// Bounded arities up to this many argument counts are spelled out
/// (`0 or 1 or 2`); wider ranges summarize as `between MIN and MAX`.
const RANGE_DESCRIBE_ENUM_LIMIT: usize = 16;

/// Declared argument count of a native callable (SPEC 7.1/8/10.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arity {
    Exact(usize),
    Range(usize, Option<usize>),
    Any,
}

impl Arity {
    pub fn exact(n: usize) -> Arity { Arity::Exact(n) }
    pub fn allows(&self, n: usize) -> bool {
        match *self {
            Arity::Exact(k) => n == k,
            Arity::Range(min, Some(max)) => n >= min && n <= max,
            Arity::Range(min, None) => n >= min,
            Arity::Any => true,
        }
    }
    pub fn describe(&self) -> String {
        match *self {
            Arity::Exact(n) => n.to_string(),
            Arity::Range(min, Some(max)) => describe_bounded_range(min, max),
            Arity::Range(min, None) => format!("at least {}", min),
            Arity::Any => "any number of".to_string(),
        }
    }
    pub fn validate(&self) -> Result<(), HostError> {
        let bounded = |n: usize| {
            if n > MAX_ARITY {
                Err(HostError::host(format!(
                    "invalid arity: {} exceeds maximum supported arity {}",
                    n, MAX_ARITY
                )))
            } else {
                Ok(())
            }
        };
        match *self {
            Arity::Exact(n) => bounded(n),
            Arity::Range(min, Some(max)) => {
                if max < min {
                    return Err(HostError::host(format!(
                        "invalid arity range: minimum {} is greater than maximum {}",
                        min, max
                    )));
                }
                bounded(max)
            }
            Arity::Range(min, None) => bounded(min),
            Arity::Any => Ok(()),
        }
    }
    pub fn check(&self, name: &str, got: usize) -> Result<(), HostError> {
        if self.allows(got) {
            Ok(())
        } else {
            Err(HostError::arity(format!("{}() expects {} argument(s), got {}", name, self.describe(), got)))
        }
    }
}

fn describe_bounded_range(min: usize, max: usize) -> String {
    if max < min {
        // Invalid range constructed outside validation: keep the previous
        // empty enumeration instead of panicking on max - min.
        return String::new();
    }
    if max - min < RANGE_DESCRIBE_ENUM_LIMIT {
        let mut out = String::new();
        for n in min..=max {
            if n != min {
                out.push_str(" or ");
            }
            out.push_str(&n.to_string());
        }
        out
    } else {
        format!("between {} and {}", min, max)
    }
}
