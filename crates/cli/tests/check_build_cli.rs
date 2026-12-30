#![forbid(unsafe_code)]

mod common;

use common::{run_cli, run_cli_in, stderr, stdout, TempProject};

#[test]
fn cli_help_lists_check_and_build() {
    let out = run_cli(&["--help"], None);
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("lv check [--root DIR] [--no-plugins] [paths...]"), "{text}");
    assert!(text.contains("lv build [--root DIR] [--no-plugins] [paths...]"), "{text}");
}

#[test]
fn check_valid_program_and_module_graph() {
    let project = TempProject::new("check_ok");
    project.write("levitas.toml", "");
    let main = project.write(
        "main.lv",
        r#"
import utils.math as m
from utils.math import add, Point
function run() -> none {
    p: Point = Point { x: 1, y: 2 }
    n: int = add(1, 2)
    print(p.x, n, m.pi)
}
"#,
    );
    project.write(
        "utils/math.lv",
        r#"
record Point { x: int, y: int }
function add(a: int, b: int) -> int { return a + b }
pi: float = 3.14
"#,
    );
    let out = run_cli(&["check", "--root", project.dir.to_str().unwrap(), main.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "");
}

#[test]
fn check_reports_diagnostics_with_location_and_notes_and_exits_1() {
    let project = TempProject::new("check_err");
    let bad = project.write("bad.lv", "function f() -> int {\n    x: int = \"nope\"\n    return x\n}\n");
    let out = run_cli(&["check", bad.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    let err = stderr(&out);
    assert!(err.contains("bad.lv: 2:"), "{err}");
    assert!(err.contains("error:"), "{err}");
    assert!(err.contains("expected type: int"), "{err}");
    assert!(err.contains("found type: string"), "{err}");
    assert!(!err.contains("internal error"), "{err}");

    let syntax = project.write("syntax.lv", "function {\n");
    let out = run_cli(&["check", syntax.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    let syntax_err = stderr(&out);
    assert!(syntax_err.contains("syntax.lv: 1:"), "{syntax_err}");
    assert!(!syntax_err.contains(": error:"), "parse errors have no error wrapper: {syntax_err}");
}

#[test]
fn check_scan_directory_skips_hidden_and_target() {
    let project = TempProject::new("check_scan");
    project.write("levitas.toml", "");
    project.write("main.lv", "function main() -> none { print(1) }\n");
    project.write("sub/other.lv", "function g() -> none { print(2) }\n");
    project.write(".hidden/bad.lv", "x = \"unterminated\n");
    project.write("target/bad.lv", "x = \"unterminated\n");
    let out = run_cli_in(&["check"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stderr(&out), "");

    let out = run_cli(&["check", project.dir.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
}

#[test]
fn check_project_plugin_policy_and_error_paths() {
    let project = TempProject::new("check_plugin");
    project.write("levitas.toml", "");
    let plugin = project.write(
        "main.lv",
        "import myplugin\nfunction f() -> none { x = myplugin.thing\n print(x is int) }\n",
    );
    // With a plugin policy enabled but no matching library/source, the import
    // is a load-time module-not-found error, never an implicit any boundary.
    let out = run_cli_in(&["check", plugin.to_str().unwrap()], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("module 'myplugin' not found"), "{}", stderr(&out));
    let out = run_cli_in(&["check", "--no-plugins", plugin.to_str().unwrap()], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("dynamic plugin loading disabled"), "{}", stderr(&out));
}

#[test]
fn check_usage_errors_exit_2() {
    let out = run_cli(&["check", "--bogus-option"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: unknown option"), "{}", stderr(&out));
    let out = run_cli(&["check", "definitely-missing-file.lv"], None);
    assert_eq!(out.status.code(), Some(2));
    let out = run_cli(&["check", "--root"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: missing value for '--root'"), "{}", stderr(&out));
}

#[test]
fn build_valid_program_compiles_and_verifies() {
    let project = TempProject::new("build_ok");
    let file = project.write(
        "main.lv",
        r#"
record Point { x: int, y: int }
function add(a: int, b: int = 2) -> int { return a + b }
function main() -> none {
    p = Point { x: 1, y: 2 }
    xs: list<int> = [1, 2, 3]
    xs.append(4)
    f = (x: int) => x + 1
    print(add(1), p.x, xs.length(), f(3))
}
"#,
    );
    let out = run_cli(&["build", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "");

    // Multi-module build compiles every reachable source module.
    let project2 = TempProject::new("build_mods");
    project2.write("levitas.toml", "");
    project2.write(
        "lib.lv",
        "function add(a: int, b: int = 1) -> int { return a + b }\nitems: list<int> = [1]\n",
    );
    let main = project2.write(
        "main.lv",
        "import lib\nfrom lib import add, items\nfunction main() -> none { print(add(1), items[0], lib.add(2)) }\n",
    );
    let out = run_cli(
        &["build", "--root", project2.dir.to_str().unwrap(), main.to_str().unwrap()],
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stderr(&out), "");
}

#[test]
fn build_rejects_type_errors_without_running_generator() {
    let project = TempProject::new("build_err");
    let bad = project.write("main.lv", "function f() -> int { x: int = \"no\"\n return x }\n");
    let out = run_cli(&["build", bad.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    let err = stderr(&out);
    assert!(err.contains("error:"), "{err}");
    assert!(err.contains("type mismatch"), "{err}");
    assert!(!err.contains("internal compile error"), "{err}");
}

#[test]
fn check_and_build_accept_double_dash_paths() {
    let project = TempProject::new("dash_paths");
    let file = project.write("main.lv", "function main() -> none { print(1) }\n");
    let out = run_cli(&["check", "--", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let out = run_cli(&["build", "--", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
}

#[test]
fn check_and_build_compile_type_tests_typed_patterns_and_prelude_records() {
    let project = TempProject::new("type_tests_build");
    let file = project.write(
        "main.lv",
        r#"
record Point { x: int }
enum Shape { Dot, Line { len: int } }
function describe(shape: Shape) -> int {
    return match shape {
        Shape.Dot => 0
        Shape.Line { len } => len
    }
}
function main() -> none {
    p = Point { x: 1 }
    pair = Pair { first: "a", second: 2 }
    ok: bool = (p is Point) and (pair is Pair<string, int>)
    s: Shape = Shape.Line { len: 3 }
    n: int = describe(s)
    print(ok, pair.first, n)
}
"#,
    );
    let out = run_cli(&["build", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let out = run_cli(&["check", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
}

#[test]
fn check_explicit_file_without_manifest_uses_cwd_for_imports() {
    let project = TempProject::new("cwd_root");
    project.write("lib.lv", "value: int = 7\n");
    project.write("sub/main.lv", "from lib import value\nfunction main() -> none { print(value) }\n");
    let out = run_cli_in(&["check", "sub/main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
}

#[test]
fn run_executes_type_tests_typed_patterns_and_prelude_records() {
    let project = TempProject::new("run_type_tests");
    let file = project.write(
        "main.lv",
        r#"
from std.json import parse
record Point { x: int }
p = Point { x: 1 }
pair = Pair { first: "a", second: 2 }
print(p is Point, pair is Pair<string, int>, p is Pair<string, int>)
raw = parse("42")
print(raw is int, raw is float, raw is string)
if raw is int {
    print(raw + 1)
}
n = match raw {
    v: int => v
    _ => 0
}
print(n)
raw2 = parse("[1, 2]")
if raw2 is list<int> {
    print(raw2.length())
}
if raw2 is list<string> {
    print("bad")
} else {
    print("ok")
}
"#,
    );
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "true true false\ntrue false false\n43\n42\n2\nok\n"
    );
}

#[test]
fn run_type_tests_resolve_imported_nominal_types() {
    let project = TempProject::new("run_import_type_test");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "record Point { x: int }\nfunction make() -> Point { return Point { x: 1 } }\n",
    );
    project.write(
        "main.lv",
        "import lib\nfrom lib import Point\np = lib.Point { x: 2 }\nq = lib.make()\nprint(p is lib.Point, q is Point, q is lib.Point)\n",
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true true true\n");
}
