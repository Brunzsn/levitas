use crate::value::{error_kind_text, error_text_from_fmt, ErrorText, ErrorVal, StrVal, Value};
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

thread_local! {
    /// Bounded intern cache of immutable runtime-error payloads. Repeated
    /// identical errors (same kind, message, and line) share one payload so
    /// hot error paths allocate nothing after the first occurrence.
    static ERROR_CACHE: RefCell<Vec<Rc<ErrorVal>>> = const { RefCell::new(Vec::new()) };
}

const ERROR_CACHE_LIMIT: usize = 32;

/// A runtime failure carrying an error kind, a human-readable
/// message, and the source line that produced it.
///
/// The payload lives behind a single `Rc<ErrorVal>` so this type is one
/// pointer wide, keeping IResult<T> = Result<T, RuntimeError> compact on the
/// success path while sharing the payload directly with the caught
/// `Value::Error` (catch/rethrow allocates nothing when the line matches).
#[derive(Clone)]
pub struct RuntimeError {
    inner: Rc<ErrorVal>,
}

impl RuntimeError {
    fn from_kind_message(line: usize, kind: &str, message: ErrorText) -> Self {
        let line_matches = ERROR_CACHE.with(|cache| {
            let cache = cache.borrow();
            cache
                .iter()
                .rev()
                .find(|error| {
                    error.line() == line
                        && error.kind.as_str() == kind
                        && error.message.as_str() == message.as_str()
                })
                .cloned()
        });
        if let Some(error) = line_matches {
            return RuntimeError { inner: error };
        }
        let error = Rc::new(ErrorVal::from_text_at_line(
            error_kind_text(kind),
            message,
            line,
        ));
        ERROR_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= ERROR_CACHE_LIMIT {
                cache.remove(0);
            }
            cache.push(error.clone());
        });
        RuntimeError { inner: error }
    }

    fn with_kind_str(line: usize, kind: &str, msg: impl Into<String>) -> Self {
        Self::from_kind_message(line, kind, ErrorText::from_string(msg.into()))
    }

    pub fn new(line: usize, msg: impl Into<String>) -> Self {
        Self::with_kind_str(line, "value", msg)
    }

    pub fn with_kind(line: usize, kind: impl AsRef<str>, msg: impl Into<String>) -> Self {
        Self::with_kind_str(line, kind.as_ref(), msg)
    }

    /// Raise a failed string throw, reusing the thrown string's shared
    /// payload for the message instead of copying it.
    pub fn from_thrown_string(line: usize, message: &Rc<StrVal>) -> Self {
        Self::from_kind_message(line, "user", ErrorText::Shared(message.clone()))
    }

    /// The error kind (e.g. "type", "arity", "value").
    pub fn kind(&self) -> &str {
        self.inner.kind.as_str()
    }

    /// The human-readable error message, without the line prefix
    /// that Display adds.
    pub fn msg(&self) -> &str {
        self.inner.message.as_str()
    }

    /// The 1-based source line that raised the error, or 0 when no
    /// line is known.
    pub fn line(&self) -> usize {
        self.inner.line()
    }

    /// Consume the error, returning (kind, msg, line) and moving
    /// the owned strings out instead of cloning them when possible.
    pub fn into_parts(self) -> (String, String, usize) {
        let line = self.inner.line();
        match Rc::try_unwrap(self.inner) {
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
        Value::Error(self.inner.clone())
    }

    /// Raise a first-class error value at the given line, unchanged (kind + message).
    pub fn from_value(value: &Value, line: usize) -> Option<RuntimeError> {
        match value {
            Value::Error(payload) => {
                let inner = if payload.line() == line {
                    payload.clone()
                } else {
                    Rc::new(ErrorVal::from_text_at_line(
                        payload.kind.clone(),
                        payload.message.clone(),
                        line,
                    ))
                };
                Some(RuntimeError { inner })
            }
            _ => None,
        }
    }
}

impl fmt::Debug for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Field order matches the derived Debug representation: msg, line, kind.
        f.debug_struct("RuntimeError")
            .field("msg", &self.msg())
            .field("line", &self.line())
            .field("kind", &self.kind())
            .finish()
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line() > 0 {
            write!(f, "line {}: {}", self.line(), self.msg())
        } else {
            write!(f, "{}", self.msg())
        }
    }
}

impl std::error::Error for RuntimeError {}

pub type IResult<T> = Result<T, RuntimeError>;

pub fn err_kind(line: usize, kind: &str, msg: impl Into<String>) -> RuntimeError {
    RuntimeError::with_kind_str(line, kind, msg)
}

/// Error constructor that formats its message directly into inline storage
/// (no temporary heap `String`) and interns the resulting payload here.
pub fn err_kind_fmt(line: usize, kind: &str, args: fmt::Arguments<'_>) -> RuntimeError {
    RuntimeError::from_kind_message(line, kind, error_text_from_fmt(args))
}

/// Error constructor for a static message: no formatting, no message copy,
/// and repeated identical (line, kind, message) errors hit the intern cache.
pub fn err_kind_static(line: usize, kind: &str, msg: &'static str) -> RuntimeError {
    RuntimeError::from_kind_message(line, kind, ErrorText::Static(msg))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::Value;

    #[test]
    fn iresult_stays_compact() {
        // Layout invariant: the boxed payload is one pointer, so success
        // results fit in registers instead of forcing a wider sret return
        // on every fallible helper.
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

        // new defaults the kind to "value".
        let e = RuntimeError::new(0, "oops");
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
