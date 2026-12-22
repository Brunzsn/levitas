use crate::value::{error_kind_text, ErrorText, ErrorVal, StrVal, Value};
use std::fmt;
use std::rc::Rc;

/// A runtime failure carrying an error kind, a human-readable
/// message, and the source line that produced it.
///
/// The payload lives behind a Box so this type is a single
/// pointer wide. That keeps IResult<T> = Result<T, RuntimeError>
/// compact on the success path (it fits in registers instead of a
/// 56-byte sret slot) for every hot helper that returns it, while
/// the kind/msg/line values -- and their Display rendering -- are
/// unchanged. Construction happens only on the cold error path;
/// moving/cloning a success result never touches the box. The inner
/// `Rc<ErrorVal>` is shared with the caught `Value::Error` when a
/// handler catches or rethrows the failure, so catch/rethrow and
/// kind/message attribute reads do not clone kind/message text.
#[derive(Clone)]
pub struct RuntimeError {
    inner: Box<RuntimeErrorInner>,
}

#[derive(Clone)]
struct RuntimeErrorInner {
    error: Rc<ErrorVal>,
    line: usize,
}

impl RuntimeError {
    fn from_text(line: usize, kind: ErrorText, message: ErrorText) -> Self {
        RuntimeError {
            inner: Box::new(RuntimeErrorInner {
                error: Rc::new(ErrorVal::from_text(kind, message)),
                line,
            }),
        }
    }

    fn with_kind_str(line: usize, kind: &str, msg: impl Into<String>) -> Self {
        Self::from_text(line, error_kind_text(kind), ErrorText::Owned(msg.into()))
    }

    pub fn new(line: usize, msg: impl Into<String>) -> Self {
        Self::from_text(line, error_kind_text("value"), ErrorText::Owned(msg.into()))
    }

    pub fn with_kind(line: usize, kind: impl Into<String>, msg: impl Into<String>) -> Self {
        let kind = kind.into();
        Self::with_kind_str(line, &kind, msg)
    }

    /// Raise a failed string throw, reusing the thrown string's shared
    /// payload for the message instead of copying it.
    pub fn from_thrown_string(line: usize, message: &Rc<StrVal>) -> Self {
        Self::from_text(
            line,
            error_kind_text("user"),
            ErrorText::Shared(message.clone()),
        )
    }

    /// The error kind (e.g. "type", "arity", "value").
    pub fn kind(&self) -> &str {
        self.inner.error.kind.as_str()
    }

    /// The human-readable error message, without the line prefix
    /// that Display adds.
    pub fn msg(&self) -> &str {
        self.inner.error.message.as_str()
    }

    /// The 1-based source line that raised the error, or 0 when no
    /// line is known.
    pub fn line(&self) -> usize {
        self.inner.line
    }

    /// Consume the error, returning (kind, msg, line) and moving
    /// the owned strings out instead of cloning them when possible.
    pub fn into_parts(self) -> (String, String, usize) {
        let inner = *self.inner;
        let line = inner.line;
        match Rc::try_unwrap(inner.error) {
            Ok(error) => {
                let (kind, msg) = error.into_parts();
                (kind, msg, line)
            }
            Err(error) => (
                error.kind.as_str().to_owned(),
                error.message.as_str().to_owned(),
                line,
            ),
        }
    }

    /// The first-class error value carried by this failure (kind + message).
    pub fn to_value(&self) -> Value {
        Value::Error(self.inner.error.clone())
    }

    /// Raise a first-class error value at the given line, unchanged (kind + message).
    pub fn from_value(value: &Value, line: usize) -> Option<RuntimeError> {
        match value {
            Value::Error(payload) => Some(RuntimeError {
                inner: Box::new(RuntimeErrorInner { error: payload.clone(), line }),
            }),
            _ => None,
        }
    }
}

impl fmt::Debug for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Preserve the pre-boxing derived-Debug rendering exactly.
        f.debug_struct("RuntimeError")
            .field("msg", &self.msg())
            .field("line", &self.inner.line)
            .field("kind", &self.kind())
            .finish()
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.inner.line > 0 {
            write!(f, "line {}: {}", self.inner.line, self.msg())
        } else {
            write!(f, "{}", self.msg())
        }
    }
}

impl std::error::Error for RuntimeError {}

pub type IResult<T> = Result<T, RuntimeError>;

pub fn err(line: usize, msg: impl Into<String>) -> RuntimeError {
    RuntimeError::new(line, msg)
}

pub fn err_kind(line: usize, kind: &str, msg: impl Into<String>) -> RuntimeError {
    RuntimeError::with_kind_str(line, kind, msg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    #[test]
    fn iresult_stays_compact() {
        // Regression guard for #140: the boxed payload is one pointer,
        // so success results fit in registers instead of forcing a
        // 56-byte sret return on every fallible helper.
        assert_eq!(size_of::<RuntimeError>(), size_of::<usize>());
        assert_eq!(size_of::<IResult<()>>(), size_of::<usize>());
        assert_eq!(size_of::<IResult<usize>>(), 2 * size_of::<usize>());
        // Measured on x86_64: IResult<Value> is exactly Value-sized
        // (24 bytes), not Value + a discriminant word (32).
        assert_eq!(size_of::<IResult<Value>>(), size_of::<Value>());
        assert_eq!(size_of::<IResult<Value>>(), 24);
    }

    #[test]
    fn kind_msg_line_and_display_are_preserved() {
        let e = err_kind(7, "type", "bad thing");
        assert_eq!(e.kind(), "type");
        assert_eq!(e.msg(), "bad thing");
        assert_eq!(e.line(), 7);
        assert_eq!(format!("{e}"), "line 7: bad thing");
        assert_eq!(format!("{e:?}"), "RuntimeError { msg: \"bad thing\", line: 7, kind: \"type\" }");

        // new/err default the kind to "value", as before.
        let e = err(0, "oops");
        assert_eq!((e.kind(), e.msg(), e.line()), ("value", "oops", 0));
        assert_eq!(format!("{e}"), "oops");
    }

    #[test]
    fn value_round_trip_and_into_parts_preserve_payload() {
        let e = RuntimeError::with_kind(3, "user", "boom");
        let value = e.to_value();
        let raised = RuntimeError::from_value(&value, 9).expect("error value round-trips");
        assert_eq!((raised.kind(), raised.msg(), raised.line()), ("user", "boom", 9));

        let cloned = e.clone();
        assert_eq!((cloned.kind(), cloned.msg(), cloned.line()), ("user", "boom", 3));
        let (kind, msg, line) = e.into_parts();
        assert_eq!((kind.as_str(), msg.as_str(), line), ("user", "boom", 3));
    }
}
