#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::io::{self, BufRead, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempProject {
    dir: PathBuf,
}

impl TempProject {
    fn new(name: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "levitas-repl-gate-{}-{}-{}",
            std::process::id(),
            name,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp project");
        TempProject { dir }
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, contents).expect("write file");
        path
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn lv_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn run_repl(root: Option<&Path>, plugins_enabled: bool, input: &str) -> (i32, String, String) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = levitas_repl::run_io(
        "0.2.0-test",
        root.map(Path::to_path_buf),
        plugins_enabled,
        Cursor::new(input.as_bytes()),
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8(stdout).expect("utf8 stdout"),
        String::from_utf8(stderr).expect("utf8 stderr"),
    )
}


struct ScriptedInput {
    actions: VecDeque<(Option<(PathBuf, String)>, String)>,
    current: Vec<u8>,
}

impl ScriptedInput {
    fn new(actions: Vec<(Option<(PathBuf, String)>, String)>) -> Self {
        ScriptedInput {
            actions: actions.into(),
            current: Vec::new(),
        }
    }
}

impl Read for ScriptedInput {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let data = self.fill_buf()?;
        let n = data.len().min(buf.len());
        buf[..n].copy_from_slice(&data[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for ScriptedInput {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.current.is_empty() {
            if let Some((edit, line)) = self.actions.pop_front() {
                if let Some((path, content)) = edit {
                    std::fs::write(path, content).expect("edit scripted file");
                }
                self.current = line.into_bytes();
            }
        }
        Ok(&self.current)
    }

    fn consume(&mut self, amt: usize) {
        let n = amt.min(self.current.len());
        self.current.drain(..n);
    }
}

#[test]
fn persistent_globals_functions_and_annotations_across_inputs() {
    let project = TempProject::new("persistent");
    let input = "\
x: int = 5
x
function f(a: int) -> int { return a + x }
f(1)
function f(a: int) -> int { return a * x }
f(2)
x = 99; bad: int = \"no\"; 888
x
x: string = \"wrong\"; 777
f(3)
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("5\n"), "stdout={stdout}");
    assert!(stdout.contains("6\n"), "stdout={stdout}");
    assert!(stdout.contains("10\n"), "stdout={stdout}");
    assert!(stdout.contains("15\n"), "stdout={stdout}");
    assert!(!stdout.contains("888"), "rejected input must execute nothing: {stdout}");
    assert!(!stdout.contains("777"), "rejected input must execute nothing: {stdout}");
    assert!(!stdout.contains("99\n"), "rejected assignment must not persist: {stdout}");
    assert!(stderr.contains("Error:"), "stderr={stderr}");
    assert!(stderr.contains("type mismatch"), "stderr={stderr}");
    assert!(stderr.contains("expected type: int"), "stderr={stderr}");
    assert!(stderr.contains("found type: string"), "stderr={stderr}");
}

#[test]
fn top_level_global_reads_require_definite_assignment_across_repl_inputs() {
    let project = TempProject::new("global-definite");
    let input = "\
x: int = 5
x
print(y); y: int = 1
x
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    // Persisted globals stay readable in later inputs; the rejected input
    // containing a read before assignment executes nothing.
    assert_eq!(stdout.matches("5\n").count(), 2, "stdout={stdout}");
    assert!(stderr.contains("Error:"), "stderr={stderr}");
    assert!(
        stderr.contains("global variable 'y' is used before assignment"),
        "stderr={stderr}"
    );
}

#[test]
fn incompatible_function_redeclaration_is_rejected_and_keeps_runtime_function() {
    let project = TempProject::new("redeclare");
    let input = "\
function f(a: int) -> int { return a + 1 }
f(2)
function f(a: string) -> string { return a }
f(3)
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("3\n"), "stdout={stdout}");
    assert!(stdout.contains("4\n"), "stdout={stdout}");
    assert!(stderr.contains("Error:"), "stderr={stderr}");
    assert!(stderr.contains("type mismatch"), "stderr={stderr}");
}

#[test]
fn imports_are_static_cached_and_failed_imports_execute_nothing() {
    let project = TempProject::new("imports");
    let log = project.dir.join("init.log");
    project.write(
        "a.lv",
        &format!(
            "import std.fs\nlog: string = {}\nfs.append_text(log, \"x\")\nvalue: int = 33\nfunction hi() -> string {{ return \"hi\" }}\n",
            lv_string(&log.to_string_lossy())
        ),
    );
    project.write("bad.lv", "broken: int = \"no\"\n");
    let input = "\
import a
a.value
a.hi()
from a import value as av
av
import bad; 555
1 + 1
exit
";

    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stdout.matches("33\n").count(), 2, "stdout={stdout}");
    assert!(stdout.contains("\"hi\"\n"), "stdout={stdout}");
    assert!(stdout.contains("2\n"), "REPL continues after compile error: {stdout}");
    assert!(!stdout.contains("555"), "failed import must execute nothing: {stdout}");
    assert_eq!(std::fs::read_to_string(&log).expect("init log"), "x");
    assert!(stderr.contains("Error:"), "stderr={stderr}");
    assert!(stderr.contains("bad.lv"), "stderr={stderr}");
}

#[test]
fn compile_error_reports_diagnostics_and_does_not_execute_any_statement() {
    let project = TempProject::new("diagnostics");
    let input = "\
x: int = 1
x = 99; bad: int = \"no\"; 888
function {
x
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(!stdout.contains("888"), "stdout={stdout}");
    assert!(!stdout.contains("99\n"), "stdout={stdout}");
    assert_eq!(stdout.matches("1\n").count(), 1, "global environment survives parse errors: {stdout}");
    assert!(stderr.contains("Error:"), "stderr={stderr}");
    assert!(stderr.contains("expected type: int"), "stderr={stderr}");
    assert!(stderr.contains("found type: string"), "stderr={stderr}");
    assert!(stderr.contains("1:10"), "parse error reported: {stderr}");
}

#[test]
fn top_level_await_is_typed_and_rejections_skip_execution() {
    let project = TempProject::new("await");
    let input = "\
from std.task import spawn, yield_now
async function w() -> int { await yield_now(); return 7 }
t: task<int> = w()
spawn(t)
await t
await 1; 888
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("7\n"), "stdout={stdout}");
    assert!(!stdout.contains("888"), "stdout={stdout}");
    assert!(stderr.contains("await expects a task"), "stderr={stderr}");
}

#[test]
fn plugin_policy_gates_repl_imports() {
    let project = TempProject::new("plugin");
    let input = "import missingplugin; 888\n1 + 1\nexit\n";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(!stdout.contains("888"), "stdout={stdout}");
    assert!(stdout.contains("2\n"), "stdout={stdout}");
    assert!(stderr.contains("module 'missingplugin' not found"), "stderr={stderr}");
    assert!(
        !stderr.contains("src"),
        "there are no implicit plugin search directories: {stderr}"
    );
    assert!(stderr.contains("missingplugin.lv"), "stderr={stderr}");

    let (code, stdout, stderr) = run_repl(Some(&project.dir), false, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("2\n"), "stdout={stdout}");
    assert!(stderr.contains("dynamic plugin loading disabled"), "stderr={stderr}");
}

#[test]
fn generic_function_signature_resolves_without_stale_solver_variables() {
    let project = TempProject::new("generic_persist");
    let input = "\
function _f<T>(a, b) -> T { if true { return a } else { return b } }
_f(1, 2)
_f(\"a\", \"b\")
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("1\n"), "stdout={stdout}");
    assert!(stdout.contains("\"a\"\n"), "stdout={stdout}");
    assert_eq!(stderr, "");
}

#[test]
fn generic_function_redeclaration_checks_structure_and_constraints() {
    let project = TempProject::new("generic_redeclare");
    let input = "\
function id<T: Eq>(x: T) -> T { return x }
id(5)
function id<T>(x: T) -> T { return x }
id(6)
function id<T: Ord>(x: T) -> T { if x < x { return x } else { return x } }
id(7)
function id<T: Eq>(x: T) -> T { return x }
id(8)
function id<T>(x: T) -> string { return \"no\" }
id(9)
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    for expected in ["5\n", "6\n", "7\n", "8\n", "9\n"] {
        assert!(stdout.contains(expected), "missing {expected:?} in stdout={stdout}");
    }
    assert!(!stdout.contains("no\n"), "incompatible body must not run: {stdout}");
    assert!(stderr.contains("type mismatch"), "stderr={stderr}");
    assert!(stderr.contains("strengthens constraints"), "stderr={stderr}");
}

#[test]
fn generic_redeclaration_cannot_strengthen_constraints_for_prior_callers() {
    let project = TempProject::new("generic_constraint_regression");
    let input = "\
function apply(f: (x: int) -> int) -> int { return f(41) }
function id<T>(x: T) -> T { return x }
function g<T>(x: T) -> T { return id(x) }
function id<T: Ord>(x: T) -> T { if x < x { return x } else { return x } }
apply(g((x: int) => x))
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("41\n"), "old function must remain usable: {stdout}");
    assert!(stderr.contains("strengthens constraints"), "stderr={stderr}");
    assert!(
        !stderr.contains("Error: cannot order") && !stderr.contains("Error: line "),
        "new ordering body must not execute: {stderr}"
    );
}

#[test]
fn runtime_error_keeps_preexisting_binding_type() {
    let project = TempProject::new("runtime_existing_type");
    let input = "\
function f() -> int? { return none }
throw \"boom\"; function f() -> int { return 1 }
f() + 1
f() == none
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("true\n"), "old runtime f remains optional: {stdout}");
    assert!(
        stderr.contains("Error: <source>:"),
        "f()+1 must be rejected at compile time with old type: {stderr}"
    );
    assert!(stderr.contains("Error: boom"), "stderr={stderr}");
}

#[test]
fn unexecuted_conditional_declaration_does_not_enter_typed_environment() {
    let project = TempProject::new("conditional_decl");
    let input = "\
if false { y: int = 2 }
y
y: int = 3
y
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("3\n"), "stdout={stdout}");
    assert!(!stdout.contains("2\n"), "stdout={stdout}");
    assert!(stderr.contains("undefined name 'y'"), "stderr={stderr}");
    assert!(stderr.contains("<source>:"), "compile diagnostic expected: {stderr}");
}

#[test]
fn unexecuted_conditional_redeclaration_keeps_existing_binding_type() {
    let project = TempProject::new("conditional_redeclare");
    let input = "\
function f() -> int? { return none }
if false { function f() -> int { return 1 } }
f() + 1
f() == none
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("true\n"), "stdout={stdout}");
    assert!(stderr.contains("Error: <source>:"), "stderr={stderr}");
}

#[test]
fn failed_import_dependency_cache_stays_aligned_with_interpreter() {
    let project = TempProject::new("import_dependency_cache");
    project.write("a.lv", "import b\nthrow \"a-boom\"\n");
    project.write("b.lv", "value: int = 1\n");
    let b_path = project.dir.join("b.lv");
    let edit_b = Some((b_path, "value: string = \"changed\"\n".to_string()));
    let actions = vec![
        (None, "import a\n".to_string()),
        (edit_b, "import b\n".to_string()),
        (None, "b.value + 1\n".to_string()),
        (None, "exit\n".to_string()),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = levitas_repl::run_io(
        "0.2.0-test",
        Some(project.dir.clone()),
        true,
        ScriptedInput::new(actions),
        &mut stdout,
        &mut stderr,
    );
    let stdout = String::from_utf8(stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(stderr).expect("utf8 stderr");
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("2\n"), "cached old b interface/value expected: {stdout}");
    assert!(stderr.contains("a-boom"), "stderr={stderr}");
    assert!(!stderr.contains("type mismatch"), "stderr={stderr}");
}

#[test]
fn repeated_failed_imports_compact_checker_state_and_retry_cleanly() {
    let project = TempProject::new("repeat_failed_import");
    project.write(
        "a.lv",
        "record ARec { x: int }\nimport b\nthrow \"a-boom\"\n",
    );
    project.write(
        "b.lv",
        "record BRec { v: int }\nvalue: int = 1\n",
    );
    let a_path = project.dir.join("a.lv");
    let edit_a = Some((
        a_path,
        "record ARec { x: int }\nimport b\nvalue: int = 5\n".to_string(),
    ));
    let actions = vec![
        (None, "import a\n".to_string()),
        (None, "import a\n".to_string()),
        (None, "import a\n".to_string()),
        (edit_a, "import a\n".to_string()),
        (None, "a.value + 1\n".to_string()),
        (None, "exit\n".to_string()),
    ];
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = levitas_repl::run_io(
        "0.2.0-test",
        Some(project.dir.clone()),
        true,
        ScriptedInput::new(actions),
        &mut stdout,
        &mut stderr,
    );
    let stdout = String::from_utf8(stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(stderr).expect("utf8 stderr");
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stderr.matches("a-boom").count(), 3, "stderr={stderr}");
    assert!(stdout.contains("6\n"), "retry after fix should work: {stdout}");
}

#[test]
fn duplicate_function_declaration_in_one_input_is_rejected() {
    let project = TempProject::new("duplicate_same_input");
    let input = "\
function dup() -> int { return 1 }; function dup() -> int { return 2 }; 999
4 + 4
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(!stdout.contains("999"), "stdout={stdout}");
    assert!(stdout.contains("8\n"), "stdout={stdout}");
    assert!(
        stderr.contains("duplicate declaration 'dup' in this module"),
        "stderr={stderr}"
    );
}

#[test]
fn runtime_error_reconciles_typed_bindings_with_installed_runtime_state() {
    let project = TempProject::new("runtime_reconcile");
    let input = "\
x: int = 1; function f() -> int { return 5 }; throw \"boom\"; y: int = 2
x
f()
y
y: int = 3
y
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("1\n"), "stdout={stdout}");
    assert!(stdout.contains("5\n"), "stdout={stdout}");
    assert!(stdout.contains("3\n"), "stdout={stdout}");
    assert!(stderr.contains("Error: boom"), "stderr={stderr}");
    assert!(stderr.contains("undefined name 'y'"), "stderr={stderr}");
    assert!(stderr.contains("<source>:"), "compile diagnostic expected: {stderr}");
}

#[test]
fn failed_import_runtime_error_does_not_leave_typed_import_binding() {
    let project = TempProject::new("import_runtime_reconcile");
    project.write(
        "boommod.lv",
        "v: int = 1\nthrow \"module-boom\"\n",
    );
    let input = "\
import boommod
boommod.v
2 + 2
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("4\n"), "stdout={stdout}");
    assert!(stderr.contains("module-boom"), "stderr={stderr}");
    assert!(
        stderr.contains("undefined name 'boommod'"),
        "failed import must not leave typed binding: {stderr}"
    );
}

#[test]
fn failed_input_nominal_ids_are_not_reused_by_retained_bindings() {
    let project = TempProject::new("nominal_reuse");
    let input = "\
record R { x: int }; r: R = R { x: 1 }; throw \"boom\"
record R { y: string }
r.y
r: R = R { y: \"ok\" }; r.y
enum E { A, B }; e: E = E.A; throw \"boom\"
enum E { C }
e
e: E = E.C; e == E.C
record Q { z: int }; function make(v: Q) -> int { return v.z }; 1 + 1; throw \"boom\"
make
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("\"ok\"\n"), "stdout={stdout}");
    assert!(stdout.contains("true\n"), "stdout={stdout}");
    assert!(stderr.contains("undefined name 'r'"), "stderr={stderr}");
    assert!(stderr.contains("undefined name 'e'"), "stderr={stderr}");
    assert!(stderr.contains("undefined name 'make'"), "stderr={stderr}");
    assert_eq!(stderr.matches("nominal").count(), 0, "stderr={stderr}");
}

#[test]
fn failed_import_escaped_task_keeps_original_runtime_environment() {
    let project = TempProject::new("task_escape");
    project.write(
        "b.lv",
        "from std.cell import cell\nasync function seed() -> int { return 0 }\ntstore: cell<task<int>> = cell(seed())\n",
    );
    project.write(
        "a.lv",
        "import b\n_offset: int = 10\nasync function _w() -> int { return _offset }\nb.tstore.set(_w())\nthrow \"a-boom\"\n",
    );
    project.write("c.lv", "value: int = 1\n");
    let input = "\
import b
import a
import c
await b.tstore.get()
exit
";
    let (code, stdout, stderr) = run_repl(Some(&project.dir), true, input);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("10\n"), "stdout={stdout} stderr={stderr}");
    assert!(stderr.contains("a-boom"), "stderr={stderr}");
}
