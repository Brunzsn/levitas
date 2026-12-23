//! Shared helpers for executor integration-test binaries.
//!
//! Each integration test file is compiled as its own crate, so this module is
//! included with `pub mod common;` and only the helpers used by that binary
//! are referenced.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

/// Serializes tests that mutate process-global state or measure global
/// allocation/drop counters.
pub fn serial_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub fn assert_send<T: Send>() {}

static PROJECT_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Temporary project directory for module/entry-file tests.
pub struct TempProject {
    pub dir: PathBuf,
}

impl TempProject {
    /// Creates a unique temp project directory with the default prefix.
    pub fn new(name: &str) -> TempProject {
        TempProject::with_prefix("executor", name)
    }

    /// Creates a unique temp directory named
    /// `levitas-<prefix>-<pid>-<name>-<counter>`.
    pub fn with_prefix(prefix: &str, name: &str) -> TempProject {
        let n = PROJECT_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "levitas-{}-{}-{}-{}",
            prefix,
            std::process::id(),
            name,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp project");
        TempProject { dir }
    }

    pub fn write(&self, rel: &str, contents: &str) {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, contents).expect("write file");
    }

    pub fn join(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    pub fn entry(&self) -> PathBuf {
        self.dir.join("main.lv")
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}

fn eval(interp: &mut Interpreter, src: &str) -> Value {
    let stmts = parse(src);
    interp
        .run_repl(&stmts)
        .expect("script should run")
        .expect("expected trailing value")
}

fn run_ok(interp: &mut Interpreter, src: &str) {
    let stmts = parse(src);
    interp.run_repl(&stmts).expect("script should run");
}

/// Run `snippets` wrapped in try/catch after `header` (one REPL chunk) and
/// return each caught `(kind, message)` pair.
pub fn run_errors(
    interp: &mut Interpreter,
    header: &str,
    snippets: &[&str],
) -> Vec<(String, String)> {
    if !header.is_empty() {
        run_ok(interp, header);
    }
    let mut src = String::from("seen = []\n");
    for snippet in snippets {
        src.push_str(&format!(
            "try {{ {snippet} }} catch e {{ seen.append([e.kind, e.message]) }}\n"
        ));
    }
    src.push_str("seen\n");
    let value = eval(interp, &src);
    match value {
        Value::List(items) => items
            .iter()
            .map(|item| match item {
                Value::List(pair) => match (pair.first(), pair.get(1)) {
                    (Some(Value::Str(k)), Some(Value::Str(m))) => {
                        ((**k).to_owned(), (**m).to_owned())
                    }
                    _ => panic!("expected [kind, message], got {}", item.repr()),
                },
                _ => panic!("expected pair, got {}", item.repr()),
            })
            .collect(),
        other => panic!("expected list, got {}", other.repr()),
    }
}

pub fn kinds_and_messages(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    pairs
        .iter()
        .map(|(k, m)| (k.as_str(), m.as_str()))
        .collect()
}
