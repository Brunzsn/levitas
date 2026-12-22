#![forbid(unsafe_code)]

//! Shared helpers for the internal Levitas criterion benchmark crate.

pub mod cases;
pub mod host;

use levitas_core::host::{HostAsyncDriver, LazyTimerDriver, ScriptStdio};
use levitas_executor::Interpreter;
use levitas_syntax::ast::Stmt;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::OnceLock;

pub use cases::{script_cases, ScriptCase};

/// Generated source samples used by the front-end (lexer/parser/analysis/
/// compiler) benchmarks.
pub struct Sources {
    pub small: String,
    pub medium: String,
    pub large: String,
    pub grammar: String,
    pub comments: String,
    pub literals: String,
}

pub fn feature_source(repetitions: usize) -> String {
    let mut source = String::from(
        "record Point { x, y }\nenum Shape { Circle { radius }, Rect { width, height }, Empty }\n",
    );
    for i in 0..repetitions {
        source.push_str(&format!(
            r#"
function f{i}(a, b = 1, c = 2) {{
  total = 0
  for k in range(8) {{
    if k % 2 == 0 {{ total += a + b * k }} elif k == 3 {{ total -= c }} else {{ total += 1 }}
  }}
  xs = [1, 2, 3, 4]
  m = {{"a": total, "b": c}}
  text = f"f{i}={{total}}"
  data = b"abc\x00"
  slice = xs[1:3]
  point = Point {{ x: total, y: c }}
  shape = Shape.Circle {{ radius: total }}
  return total + length(xs) + length(m) + length(text) + length(data) + length(slice) + point.x + length(type(shape))
}}
async function af{i}(x) {{
  y = await x
  return y + {i}
}}
"#
        ));
    }
    if repetitions > 0 {
        source.push_str("value = f0(1)\nfuture = af0(value)\nsettled = await future\n");
    }
    source
}

pub fn frontend_sources() -> Sources {
    let mut comments = String::new();
    for i in 0..250 {
        comments.push_str(&format!(
            "// line comment {i}: the quick brown fox\n/* block /* nested */ comment {i} */\nvalue_{i} = {i} + 1\n"
        ));
    }
    let mut literals = String::new();
    for i in 0..200 {
        literals.push_str(&format!(
            "s{i} = \"text {i} \\n \\t \\\" quoted\"\nb{i} = b\"bytes {i} \\x00 \\xff\"\nf{i} = f\"value={i} plus {{{{braces}}}}\"\nn{i} = {i}.5e+2\n"
        ));
    }
    let grammar = String::from(
        r#"
record Point { x, y }
enum Expr { Num { value }, Add { left, right }, Neg { operand } }
function eval_expr(e) {
  return match e {
    Expr.Num { value } => value
    Expr.Add { left, right } => eval_expr(left) + eval_expr(right)
    Expr.Neg { operand } => -eval_expr(operand)
  }
}
function classify(x, low = 0, high = 10) {
  if x < low { return "low" } elif x > high { return "high" } else { return "mid" }
}
function demo(a, b) {
  try {
    p = Point { x: a, y: b }
    m = {"k": [1, 2, 3], "p": p}
    f = (x, y = 2) => x * y + m.k[0]
    xs = [1, 2, 3, 4, 5]
    ys = xs[1:4:1]
    text = f"sum={f(a, b)} p={p.x}"
    data = b"abc\x00\xff"
    if length(text) > 0 and not false { return [p, text, data, ys] }
  } catch e {
    return [e.kind, e.message]
  } finally {
    z = 1
  }
}
tree = Expr.Add { left: Expr.Num { value: 1 }, right: Expr.Neg { operand: Expr.Num { value: 2 } } }
result = [eval_expr(tree), classify(5), demo(1, 2)]
async function later(x) {
  return await x
}
async_id = async x => await x
top = await later(1)
"#,
    );
    Sources {
        small: feature_source(1),
        medium: feature_source(20),
        large: feature_source(200),
        grammar,
        comments,
        literals,
    }
}

/// Directory containing benchmark fixture projects.
pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

/// Thread-safe silent stdio: EOF input and discarded stdout/stderr. Being
/// `Send` lets benchmark scripts spawn child isolates that inherit it.
struct SinkStdio;

impl ScriptStdio for SinkStdio {
    fn read_line(&mut self, _buf: &mut String) -> io::Result<usize> {
        Ok(0)
    }
    fn write(&mut self, _text: &str) -> io::Result<()> {
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write_stderr(&mut self, _text: &str) -> io::Result<()> {
        Ok(())
    }
    fn flush_stderr(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Fresh interpreter configured like the CLI (bundled modules enabled, the
/// benchmark host module registered, quiet thread-safe stdio, and a lazy
/// std timer driver for `std.time.sleep`).
///
/// Constructing this is intentionally outside the timed routine in script
/// benchmarks; the script loop itself is what is measured.
pub fn quiet_interpreter(root: Option<&str>) -> Interpreter {
    let mut interp = Interpreter::new();
    interp
        .register_bundled_modules()
        .expect("bundled std modules must register");
    interp
        .register_native_module(host::bench_host_module())
        .expect("bench.host must register");
    interp.set_stdio_send(Box::new(SinkStdio));
    let driver: std::sync::Arc<dyn HostAsyncDriver> =
        std::sync::Arc::new(LazyTimerDriver::new());
    interp.set_host_async_driver(Some(driver));
    if let Some(rel) = root {
        interp.set_project_root(fixtures_dir().join(rel));
    }
    interp
}

fn plugin_filename(module: &str) -> String {
    if cfg!(windows) {
        format!("{module}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{module}.dylib")
    } else {
        format!("lib{module}.so")
    }
}

fn fixture_build_profile_dir() -> (PathBuf, PathBuf, &'static str) {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .expect("crates")
        .parent()
        .expect("workspace")
        .to_path_buf();
    let exe = std::env::current_exe().expect("current benchmark exe");
    let profile_dir = exe
        .ancestors()
        .skip(1)
        .find(|ancestor| {
            matches!(
                ancestor.file_name().and_then(|name| name.to_str()),
                Some("debug") | Some("release")
            )
        })
        .map(|path| path.to_path_buf())
        .unwrap_or_else(|| {
            let fallback = if cfg!(debug_assertions) { "debug" } else { "release" };
            let base = std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| workspace_root.join("target"));
            base.join(fallback)
        });
    let target_root = profile_dir.parent().expect("target root").to_path_buf();
    let profile = profile_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("debug")
        .to_string();
    // Keep the &'static str for cargo flags; both profile names are static.
    let profile_static: &'static str = if profile == "release" { "release" } else { "debug" };
    (workspace_root, target_root, profile_static)
}

fn fixture_is_stale(artifact: &std::path::Path, workspace_root: &std::path::Path) -> bool {
    let Ok(artifact_time) = std::fs::metadata(artifact).and_then(|meta| meta.modified()) else {
        return true;
    };
    [
        "crates/abi/src/lib.rs",
        "crates/plugin/src/lib.rs",
        "crates/plugin-fixture/src/lib.rs",
    ]
    .iter()
    .any(|relative| {
        std::fs::metadata(workspace_root.join(relative))
            .and_then(|meta| meta.modified())
            .map(|source_time| source_time > artifact_time)
            .unwrap_or(true)
    })
}

/// Build (when missing/stale) and return the dynamic plugin fixture library
/// used by the `lang_plugin` criterion group.
pub fn plugin_fixture_library() -> PathBuf {
    static ARTIFACT: OnceLock<PathBuf> = OnceLock::new();
    ARTIFACT
        .get_or_init(|| {
            let (workspace_root, target_root, profile) = fixture_build_profile_dir();
            let profile_dir = target_root.join(profile);
            let artifact = profile_dir.join(plugin_filename("lvtestplugin"));
            if fixture_is_stale(&artifact, &workspace_root) {
                let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
                let mut cmd = Command::new(cargo);
                cmd.arg("build")
                    .arg("-p")
                    .arg("levitas-plugin-fixture")
                    .current_dir(&workspace_root)
                    .env("CARGO_TARGET_DIR", &target_root);
                if profile == "release" {
                    cmd.arg("--release");
                }
                let status = cmd.status().expect("run cargo build for fixture plugin");
                assert!(status.success(), "fixture plugin build failed");
            }
            assert!(
                artifact.is_file(),
                "fixture plugin artifact missing: {}",
                artifact.display()
            );
            artifact
        })
        .clone()
}

/// Fresh interpreter configured like `quiet_interpreter`, additionally
/// enabling dynamic plugin loading from the built `lvtestplugin` fixture.
pub fn quiet_plugin_interpreter() -> Interpreter {
    let artifact = plugin_fixture_library();
    let plugin_dir = artifact.parent().expect("plugin artifact directory").to_path_buf();
    let mut interp = quiet_interpreter(None);
    interp.set_dynamic_plugin_loading(true);
    interp.set_plugin_search_dirs(vec![plugin_dir]);
    // Materialize the fixture once in setup so the timed script iteration
    // measures interop calls rather than first-import/descriptor setup.
    interp
        .load_module_by_name("lvtestplugin")
        .expect("lvtestplugin fixture must load");
    interp
}

/// Parse source, panicking with a readable message on syntax errors.
pub fn parse_program(source: &str) -> Vec<Stmt> {
    levitas_syntax::parse_source(source).unwrap_or_else(|e| {
        panic!("benchmark source failed to parse at {}:{}: {}\n--- source ---\n{}", e.line, e.col, e.message, source)
    })
}

/// Run one script case once in a fresh interpreter.
pub fn run_case(case: &ScriptCase) {
    let stmts = parse_program(case.source);
    let mut interp = quiet_interpreter(case.root);
    interp
        .run_parsed_source(&stmts, case.name)
        .unwrap_or_else(|e| panic!("benchmark '{}' failed: {}\n--- source ---\n{}", case.name, e.msg(), case.source));
}
