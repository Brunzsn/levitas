#![forbid(unsafe_code)]


use crate::common::{run_cli, run_cli_in, stderr, stdout, TempProject};

#[test]
fn cli_help_lists_check_and_build() {
    let out = run_cli(&["--help"], None);
    assert!(out.status.success());
    let text = stdout(&out);
    assert!(text.contains("lv check [--root DIR] [--no-native] [paths...]"), "{text}");
    assert!(text.contains("lv build [--root DIR] [--no-native] [entry.lv | paths...]"), "{text}");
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
fn check_deeply_nested_sources_report_errors_without_crashing() {
    let project = TempProject::new("check_depth");
    let depth = 5_000;
    let cases = [
        ("parens", format!("x = {}a{}\n", "(".repeat(depth), ")".repeat(depth))),
        ("unary", format!("x = {}1\n", "-".repeat(depth))),
        (
            "types",
            format!("x: {}int{} = 0\n", "list<".repeat(depth), ">".repeat(depth)),
        ),
        (
            "fstrings",
            format!("x = {}0{}\n", "f\"{".repeat(depth), "}\"".repeat(depth)),
        ),
        (
            "functions",
            format!("{}x = 0\n{}", "function f() {\n".repeat(depth), "}\n".repeat(depth)),
        ),
    ];
    for (name, source) in cases {
        let path = project.write(&format!("{name}.lv"), &source);
        let out = run_cli(&["check", path.to_str().unwrap()], None);
        assert_eq!(out.status.code(), Some(1), "{name}: stderr={}", stderr(&out));
        assert_eq!(stdout(&out), "", "{name}");
        let err = stderr(&out);
        assert!(err.contains("nesting is too deep"), "{name}: {err}");
        assert!(!err.contains("overflow"), "{name}: {err}");
    }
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
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert!(
        stderr(&out).contains("standalone runnable builds (lv build) are under construction"),
        "stderr={}",
        stderr(&out)
    );

    // Multi-module build runs the compile gate over every reachable module
    // before reporting the still-under-construction executable emission.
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
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert!(
        stderr(&out).contains("standalone runnable builds (lv build) are under construction"),
        "stderr={}",
        stderr(&out)
    );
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
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr(&out));
    assert!(
        stderr(&out).contains("standalone runnable builds (lv build) are under construction"),
        "stderr={}",
        stderr(&out)
    );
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
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr(&out));
    assert!(
        stderr(&out).contains("standalone runnable builds (lv build) are under construction"),
        "stderr={}",
        stderr(&out)
    );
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
function main() -> none {
    p = Point { x: 1 }
    pair = Pair { first: "a", second: 2 }
    print(p is Point, pair is Pair<string, int>)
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
}
main()
"#,
    );
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "true true\ntrue false false\n43\n42\n2\nok\n"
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
        "import lib\nfrom lib import Point\nfunction main() -> none {\n    p: lib.Point = lib.Point { x: 2 }\n    q: Point = lib.make()\n    print(p is lib.Point, q is Point, q is lib.Point)\n}\nmain()\n",
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true true true\n");
}

#[test]
fn check_rejects_generic_runtime_type_tests_and_run_reports_lowering_error() {
    let project = TempProject::new("generic_is");
    let file = project.write(
        "main.lv",
        "function f<T>(x: T) -> bool { return x is T }\n",
    );
    let out = run_cli(&["check", file.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(err.contains("generic type parameter"), "{err}");
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("type-test") || err.contains("generic"),
        "runtime lowering must reject generic type tests: {err}"
    );
}

#[test]
fn run_type_tests_reject_erased_generic_and_function_signature_checks() {
    let project = TempProject::new("dynamic_type_test_reject");
    project.write("levitas.toml", "");
    let repro = project.write(
        "box.lv",
        r#"
record Box<T> { value: T }
function read_as_int<T>(x: T) -> int {
    if x is Box<int> { return x.value }
    return 0
}
function main() -> none {
    b: Box<string> = Box { value: "hello" }
    print(read_as_int(b))
}
main()
"#,
    );
    let out = run_cli(&["check", repro.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot verify runtime type test"), "{}", stderr(&out));
    let out = run_cli(&["run", repro.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot verify runtime type test"), "{}", stderr(&out));
    assert_eq!(stdout(&out), "", "the repro must not execute or print hello");

    let signature = project.write(
        "signature.lv",
        r#"
function probe<T>(x: T) -> bool {
    return x is (a: int) -> int
}
function main() -> none {
    f = function(a: string) -> string { return a }
    print(probe(f))
}
main()
"#,
    );
    let out = run_cli(&["run", signature.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot verify runtime type test"), "{}", stderr(&out));
    assert_eq!(stdout(&out), "");
}

#[test]
fn run_type_tests_cell_is_boundary_only_and_task_result_type_is_precise() {
    let project = TempProject::new("precise_type_tests");
    project.write("levitas.toml", "");
    let cell_dynamic = project.write(
        "cell_dynamic.lv",
        r#"
from std.cell import cell
function is_int_cell<T>(x: T) -> bool { return x is cell<int> }
function main() -> none {
    c: cell<int> = cell(7)
    print(is_int_cell(c))
}
main()
"#,
    );
    let out = run_cli(&["run", cell_dynamic.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot verify runtime type test"), "{}", stderr(&out));
    assert_eq!(stdout(&out), "");

    for (name, source) in [
        (
            "cell_any_dynamic.lv",
            r#"
from std.cell import cell
function is_any_cell<T>(x: T) -> bool { return x is cell<any> }
function main() -> none {
    c: cell<int> = cell(7)
    print(is_any_cell(c))
}
main()
"#,
        ),
        (
            "channel_any_dynamic.lv",
            r#"
from std.channel import channel
function is_any_channel<T>(x: T) -> bool { return x is channel<any> }
async function main() -> none {
    ch: channel<int> = channel(1)
    print(is_any_channel(ch))
}
await main()
"#,
        ),
    ] {
        let file = project.write(name, source);
        let out = run_cli(&["run", file.to_str().unwrap()], None);
        assert_eq!(out.status.code(), Some(1), "{name}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("cannot verify runtime type test"),
            "{name}: {}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), "", "{name}");
    }

    let cell_static = project.write(
        "cell_static.lv",
        r#"
from std.cell import cell
function main() -> none {
    c: cell<int> = cell(7)
    print(c is cell<int>, c is cell<any>)
}
main()
"#,
    );
    let out = run_cli(&["run", cell_static.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true true\n");

    let file = project.write(
        "main.lv",
        r#"
async function int_task() -> int { return 1 }
async function string_task() -> string { return "x" }
record Marker { value: int }
record Other { value: int }
async function marker_task() -> Marker { return Marker { value: 1 } }
async function other_task() -> Other { return Other { value: 2 } }
function is_int_task<T>(x: T) -> bool { return x is task<int> }
function is_marker_task<T>(x: T) -> bool { return x is task<Marker> }
async function main() -> none {
    t1 = int_task()
    t2 = string_task()
    print(is_int_task(t1), is_int_task(t2))
    await t1
    await t2
    print(is_int_task(t1), is_int_task(t2))
    m = marker_task()
    o = other_task()
    print(is_marker_task(m), is_marker_task(o))
    await m
    await o
}
await main()
"#,
    );
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "true false\ntrue false\ntrue false\n"
    );
}

#[test]
fn run_type_tests_distinguish_callable_asyncness_for_scope_and_shield() {
    let project = TempProject::new("scope_callable_asyncness");
    project.write("levitas.toml", "");
    let file = project.write(
        "main.lv",
        r#"
from std.task import scope, shield
async function inner() -> int { return 5 }
async function outer() -> task<int> { return inner() }
function wrap() -> task<int> { return inner() }
function is_int_task<T>(x: T) -> bool { return x is task<int> }
function is_nested_int_task<T>(x: T) -> bool { return x is task<task<int>> }
function is_none_task<T>(x: T) -> bool { return x is task<none> }
async function main() -> none {
    sa = scope(outer)
    sb = shield(outer)
    sc = scope(wrap)
    sd = shield(wrap)
    print(is_int_task(sa), is_nested_int_task(sa), is_int_task(sb), is_nested_int_task(sb))
    print(is_int_task(sc), is_nested_int_task(sc), is_int_task(sd), is_nested_int_task(sd))
    print(is_none_task(sa), is_none_task(sc))
    na = await sa
    nb = await sb
    print(await na, await nb)
    print(await sc, await sd)
}
await main()
"#,
    );
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "false true false true\ntrue false true false\nfalse false\n5 5\n5 5\n"
    );
}

#[test]
fn run_type_tests_resolve_task_result_nominal_identity_across_modules() {
    let project = TempProject::new("task_nominal_modules");
    project.write("levitas.toml", "");
    project.write(
        "a.lv",
        "record Marker { value: int }\nasync function make_a() -> Marker { return Marker { value: 1 } }\n",
    );
    project.write(
        "b.lv",
        "record Marker { value: string }\nasync function make_b() -> Marker { return Marker { value: \"x\" } }\n",
    );
    project.write(
        "main.lv",
        r#"
import a
import b
function is_a_marker_task<T>(x: T) -> bool { return x is task<a.Marker> }
async function main() -> none {
    ta = a.make_a()
    tb = b.make_b()
    print(is_a_marker_task(ta), is_a_marker_task(tb))
    await ta
    await tb
}
await main()
"#,
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true false\n");
}

#[test]
fn run_type_test_nominal_identity_across_channels() {
    let project = TempProject::new("nominal_transfer");
    project.write("levitas.toml", "");
    let channel_script = project.write(
        "channel.lv",
        r#"
from std.channel import channel
async function main() -> none {
    p = Pair { first: 1, second: 2 }
    ch: channel<Pair<int, int>> = channel(1)
    await ch.send(p)
    r = await ch.receive()
    q = r.value
    if q is Pair<int, int> {
        print(q is Pair<int, int>, p is Pair<int, int>, p == q)
    }
}
await main()
"#,
    );
    let out = run_cli_in(&["run", channel_script.to_str().unwrap()], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true true true\n");


}

#[test]
fn process_record_types_check_build_and_run() {
    let project = TempProject::new("process_result_runtime");
    let file = project.write(
        "main.lv",
        r#"
from std.process import ProcessResult, ProcessStatus
function describe() -> none {
    r: ProcessResult = ProcessResult {
        exit_code: 0,
        signal: none,
        success: true,
        timed_out: false,
        stdout: b"hi",
        stderr: b"",
    }
    s: ProcessStatus = ProcessStatus {
        exit_code: 0,
        signal: none,
        success: true,
        timed_out: false,
    }
    print(r is ProcessResult, r.exit_code, r.success, s is ProcessStatus)
}
describe()
"#,
    );
    let out = run_cli(&["check", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let out = run_cli(&["build", file.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr(&out));
    assert!(
        stderr(&out).contains("standalone runnable builds (lv build) are under construction"),
        "stderr={}",
        stderr(&out)
    );
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true 0 true true\n");
}

#[test]
fn run_and_check_first_class_namespace_alias_calls() {
    let project = TempProject::new("namespace_alias_calls");
    project.write("levitas.toml", "");
    project.write("lib.lv", "function add(a: int) -> int { return a + 1 }\nitems: list<int> = [1]\nfrom std.cell import cell\nc: cell<int> = cell(0)\n");
    let main = project.write(
        "main.lv",
        r#"
import lib
function _get_ns() {
    return lib
}
function main() -> none {
    ns = lib
    a: int = ns.add(1)
    b: int = (lib).add(2)
    c: int = _get_ns().add(3)
    ns.c.set(4)
    print(a, b, c, lib.c.get())
}
main()
"#,
    );
    let out = run_cli_in(&["check", "--root", project.dir.to_str().unwrap(), main.to_str().unwrap()], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let out = run_cli_in(&["run", main.to_str().unwrap()], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "2 3 4 4\n");
}

#[test]
fn check_and_run_named_std_native_keywords() {
    let project = TempProject::new("std_named_keywords");
    let file = project.write(
        "main.lv",
        r#"
from std.math import idiv, floor
from std.json import parse, stringify
function main() -> none {
    print(idiv(a=7, b=2), floor(x=2.5), stringify(value=parse(text="1")))
}
main()
"#,
    );
    let out = run_cli(&["check", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "3 2 1\n");
}


#[test]
fn run_rejects_structured_generic_type_tests() {
    let project = TempProject::new("generic_structured_is");
    project.write("levitas.toml", "");
    let cases = [
        (
            "box.lv",
            "record Box<T> { value: T }\nfunction f<T>(x) { return x is Box<T> }\n",
        ),
        (
            "maybe.lv",
            "record Maybe<T> { value: T }\nfunction f<T>(x) { return x is Maybe<T>? }\n",
        ),
        (
            "fnty.lv",
            "function f<T>(x) { return x is (a: T) -> none }\n",
        ),
        (
            "pattern.lv",
            "function f<T>(x) { return match x { v: list<T> => v } }\n",
        ),
        (
            "nested.lv",
            "record T { x }\nfunction outer<T>() { return function(v) { return v is T } }\n",
        ),
    ];
    for (name, source) in cases {
        let file = project.write(name, source);
        let out = run_cli(&["run", file.to_str().unwrap()], None);
        assert_eq!(out.status.code(), Some(1), "{name}: stderr={}", stderr(&out));
        let err = stderr(&out);
        assert!(
            err.contains("type-test") || err.contains("generic"),
            "{name}: runtime lowering must reject generic type tests: {err}"
        );
    }
}

#[test]
fn user_record_named_process_result_stays_distinct_from_catalog_type() {
    let project = TempProject::new("user_process_result");
    project.write("levitas.toml", "");
    let file = project.write(
        "main.lv",
        r#"
import std.process as proc
record ProcessResult { exit_code: int?, signal: int?, success: bool, timed_out: bool, stdout: bytes, stderr: bytes }
function main() -> none {
    u: ProcessResult = ProcessResult { exit_code: 1, signal: none, success: false, timed_out: false, stdout: b"", stderr: b"" }
    s: proc.ProcessResult = proc.ProcessResult { exit_code: 1, signal: none, success: false, timed_out: false, stdout: b"", stderr: b"" }
    print(u is ProcessResult, s is proc.ProcessResult, u.exit_code == s.exit_code)
}
main()
"#,
    );
    let out = run_cli(&["run", file.to_str().unwrap()], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true true true\n");

    // Unrelated concrete nominal types are rejected by the compile gate.
    let bad = project.write(
        "bad.lv",
        "import std.process as proc\nrecord ProcessResult { exit_code: int? }\nfunction f(u: ProcessResult) -> bool { return u is proc.ProcessResult }\n",
    );
    let out = run_cli(&["run", bad.to_str().unwrap()], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("impossible type test"), "{}", stderr(&out));
}
