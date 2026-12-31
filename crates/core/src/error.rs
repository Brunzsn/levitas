use crate::value::{error_kind_text, ErrorText, ErrorVal, StrVal, Value};
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// A runtime failure carrying an error kind, a human-readable
/// message, and the source line that produced it.
///
/// The payload lives behind an `Rc` so this type is a single
/// pointer wide. That keeps IResult<T> = Result<T, RuntimeError>
/// compact on the success path (it fits in registers instead of a
/// 56-byte sret slot) for every hot helper that returns it, while the
/// kind/msg/line values and their Display rendering stay identical.
/// Construction happens only on the cold error path;
/// moving/cloning a success result never touches the payload. The inner
/// `Rc<ErrorVal>` is shared with the caught `Value::Error` when a
/// handler catches or rethrows the failure, so catch/rethrow and
/// kind/message attribute reads do not clone kind/message text. Fixed
/// diagnostics are cached per thread by `(kind, message, line)`, so
/// repeatedly raising the same static diagnostic allocates nothing.
#[derive(Clone)]
pub struct RuntimeError {
    inner: Rc<RuntimeErrorInner>,
}

struct RuntimeErrorInner {
    error: Rc<ErrorVal>,
    line: usize,
}

/// Direct-mapped cache size for repeated static error payloads per thread.
/// Fixed diagnostics are a small closed set of source locations and hot
/// loops repeat the same few locations; collisions simply evict and rebuild.
const STATIC_ERROR_CACHE_SLOTS: usize = 128;

thread_local! {
    static STATIC_ERRORS: RefCell<Vec<Option<((usize, usize, usize), Rc<RuntimeErrorInner>)>>> =
        RefCell::new(Vec::new());
}

fn static_error_hash(key: (usize, usize, usize)) -> usize {
    let mut h = key.0
        .wrapping_mul(0x9E37_79B1_85EB_CA87)
        ^ key.1.rotate_left(17)
        ^ key.2.wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
    h ^= h >> 29;
    h & (STATIC_ERROR_CACHE_SLOTS - 1)
}

fn static_error_inner(
    line: usize,
    kind: &'static str,
    msg: &'static str,
) -> Rc<RuntimeErrorInner> {
    // Static string literals have stable addresses for the program's
    // lifetime; the key avoids string comparisons on the repeated-error
    // fast path and is exact for distinct literals.
    let key = (kind.as_ptr() as usize, msg.as_ptr() as usize, line);
    let slot = static_error_hash(key);
    STATIC_ERRORS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.is_empty() {
            cache.resize_with(STATIC_ERROR_CACHE_SLOTS, || None);
        }
        if let Some((existing_key, inner)) = &cache[slot] {
            if *existing_key == key {
                return inner.clone();
            }
        }
        let inner = Rc::new(RuntimeErrorInner {
            error: Rc::new(ErrorVal::from_text(
                error_kind_text(kind),
                ErrorText::Static(msg),
            )),
            line,
        });
        cache[slot] = Some((key, inner.clone()));
        inner
    })
}

impl RuntimeError {
    fn from_text(line: usize, kind: ErrorText, message: ErrorText) -> Self {
        RuntimeError {
            inner: Rc::new(RuntimeErrorInner {
                error: Rc::new(ErrorVal::from_text(kind, message)),
                line,
            }),
        }
    }

    fn from_kind_message(line: usize, kind: &str, message: ErrorText) -> Self {
        Self::from_text(line, error_kind_text(kind), message)
    }

    fn with_kind_str(line: usize, kind: &str, msg: impl Into<String>) -> Self {
        Self::from_kind_message(line, kind, ErrorText::Owned(msg.into()))
    }

    /// Construct a runtime error whose message is a static string, avoiding
    /// the message String allocation on hot fixed-diagnostic error paths.
    /// The shared payload is cached per `(kind, message, line)`, so raising,
    /// catching, and rethrowing repeated fixed diagnostics allocate nothing.
    pub fn with_kind_static(line: usize, kind: &'static str, msg: &'static str) -> Self {
        RuntimeError {
            inner: static_error_inner(line, kind, msg),
        }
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
        match Rc::try_unwrap(self.inner) {
            Ok(inner) => {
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
            Err(inner) => (
                inner.error.kind.as_str().to_owned(),
                inner.error.message.as_str().to_owned(),
                inner.line,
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
                inner: Rc::new(RuntimeErrorInner { error: payload.clone(), line }),
            }),
            _ => None,
        }
    }
}

impl fmt::Debug for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Field order matches the derived Debug representation: msg, line, kind.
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

pub fn err_kind(line: usize, kind: &str, msg: impl Into<String>) -> RuntimeError {
    RuntimeError::with_kind_str(line, kind, msg)
}

pub fn err_kind_static(line: usize, kind: &'static str, msg: &'static str) -> RuntimeError {
    RuntimeError::with_kind_static(line, kind, msg)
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

    #[test]
    fn static_errors_share_payload_and_keep_values() {
        let a = RuntimeError::with_kind_static(1, "zero_division", "division by zero");
        let b = RuntimeError::with_kind_static(1, "zero_division", "division by zero");
        assert!(Rc::ptr_eq(&a.inner, &b.inner));
        let va = a.to_value();
        let vb = b.to_value();
        match (&va, &vb) {
            (Value::Error(a), Value::Error(b)) => assert!(Rc::ptr_eq(a, b)),
            _ => panic!("expected error values"),
        }
        assert_eq!(a.msg(), "division by zero");
        let raised = RuntimeError::from_value(&va, 3).expect("error value round-trips");
        assert_eq!((raised.kind(), raised.msg(), raised.line()), ("zero_division", "division by zero", 3));
        let (kind, msg, line) = raised.into_parts();
        assert_eq!((kind.as_str(), msg.as_str(), line), ("zero_division", "division by zero", 3));
    }
}
