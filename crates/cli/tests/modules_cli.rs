#![forbid(unsafe_code)]

mod common;

use common::{run_cli, stderr, stdout, TempProject};

#[test]
fn topological_order_and_init_once_via_cli() {
    let project = TempProject::new("topo");
    project.write("levitas.toml", "");
    project.write("main.lv", "import a\nimport b\nprint(\"main\")\n");
    project.write("a.lv", "import b\nprint(\"a\")\n");
    project.write("b.lv", "print(\"b\")\n");
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out).lines().collect::<Vec<_>>(), ["b", "a", "main"]);
}

#[test]
fn load_errors_happen_before_any_user_code() {
    let project = TempProject::new("load-first");
    project.write("main.lv", "print(\"before\")\nimport nope.mod\n");
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "", "no user code may run before load completes");
    assert!(stderr(&out).contains("module 'nope.mod' not found (expected "), "{}", stderr(&out));
}

#[test]
fn dependency_parse_error_identifies_file_before_entry_code() {
    let project = TempProject::new("dep-parse");
    project.write("main.lv", "print(\"before\")\nimport bad\n");
    project.write("bad.lv", "x = \n");
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    let err = stderr(&out);
    assert!(err.contains("bad.lv"), "{}", err);
    assert!(err.contains(": 2:1:"), "{}", err);
}

#[test]
fn missing_from_import_is_compile_error_before_dependency_initializes() {
    let project = TempProject::new("from-missing-timing");
    project.write("a.lv", "print(\"a-init\")\nx: int = 1\n");
    project.write("main.lv", "from a import nope\nprint(\"main\")\n");
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "", "compile gate rejects before any module initializes");
    let err = stderr(&out);
    assert!(err.contains("module 'a' has no exported name 'nope'"), "{}", err);
    assert!(err.contains("error:"), "{}", err);
}

#[test]
fn run_subcommand_root_override_and_script_args() {
    let project = TempProject::new("root-override");
    project.write("elsewhere/util.lv", "v: int = 77\n");
    project.write("entry/util.lv", "v: int = 1\n");
    project.write("entry/main.lv", "from util import v\nprint(v)\nprint(args())\n");
    let entry = project.dir.join("entry").join("main.lv");
    let root = project.dir.join("elsewhere");
    let out = run_cli(
        &[
            "run",
            "--root",
            root.to_str().expect("root"),
            entry.to_str().expect("entry"),
            "hello",
            "world",
        ],
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("77"), "{}", text);
    assert!(text.contains("[\"hello\", \"world\"]"), "{}", text);
}

#[test]
fn single_file_shorthand_runs_file() {
    let project = TempProject::new("single");
    project.write("main.lv", "print(41 + 1)\n");
    let entry = project.dir.join("main.lv");
    let out = run_cli(&[entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");
    assert_eq!(stderr(&out), "");
}

#[test]
fn repl_imports_with_stdin_and_root() {
    let project = TempProject::new("repl");
    project.write("a.lv", "print(\"a-loaded\")\nx: int = 33\nfunction hi() -> string { return \"hi\" }\n");
    let root = project.dir.to_str().expect("root").to_string();
    let input = "import a\nprint(a.hi())\nprint(a.x)\nprint(type(a))\nexit\n";
    let out = run_cli(&["repl", "--root", &root], Some(input));
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(text.matches("a-loaded").count(), 1, "module initializes once: {}", text);
    assert!(text.contains("hi"), "{}", text);
    assert!(text.contains("33"), "{}", text);
    assert!(text.contains("module"), "{}", text);
}

#[test]
fn cli_enables_std_cell_bundled_module() {
    let project = TempProject::new("stdcell");
    project.write(
        "main.lv",
        "from std.cell import cell\nimport std.cell as sc\nfunction main() -> none {\n    c: cell<int> = cell(1)\n    c.set(42)\n    print(type(c))\n    print(c)\n    print(c.get())\n    print(sc.cell(7).get())\n    print(c == c.copy())\n}\nmain()\n",
    );
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out).lines().collect::<Vec<_>>(), ["cell", "<cell>", "42", "7", "true"]);
}

#[test]
fn repl_enables_std_cell_bundled_module() {
    let project = TempProject::new("stdcellrepl");
    let root = project.dir.to_str().expect("root").to_string();
    let input = "from std.cell import cell\nc: cell<int> = cell(3)\nc.set(4)\nprint(c.get())\nexit\n";
    let out = run_cli(&["repl", "--root", &root], Some(input));
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert!(stdout(&out).contains("4"), "{}", stdout(&out));
}
#[test]
fn cli_top_level_await_fifo_order_via_file() {
    let project = TempProject::new("asyncfifo");
    project.write(
        "main.lv",
        "from std.task import spawn, yield_now\nasync function worker(name: string) -> none { print(name + \"1\"); await yield_now(); print(name + \"2\") }\na: task<none> = worker(\"a\")\nb: task<none> = worker(\"b\")\nspawn(a)\nspawn(b)\nprint(\"root-yield\")\nawait yield_now()\nprint(\"root-after\")\nawait a\nawait b\n",
    );
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().collect::<Vec<_>>(),
        ["root-yield", "a1", "b1", "root-after", "a2", "b2"]
    );
}

#[test]
fn cli_async_uncaught_error_exits_one_with_line() {
    let project = TempProject::new("asyncerr");
    project.write(
        "main.lv",
        "async function bad() -> none {\n    throw \"boom\"\n}\nawait bad()\n",
    );
    let entry = project.dir.join("main.lv");
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(err.contains("line 2"), "{}", err);
    assert!(err.contains("boom"), "{}", err);
}

#[test]
fn repl_top_level_await_and_spawn_drain_via_stdin() {
    let project = TempProject::new("asyncfarerepl");
    let root = project.dir.to_str().expect("root").to_string();
    let input = "from std.task import spawn, yield_now\nasync function w() -> none { print(\"w1\"); await yield_now(); print(\"w2\") }\nt: task<none> = w()\nspawn(t)\nprint(\"repl-main\")\nawait t\nprint(\"repl-done\")\nexit\n";
    let out = run_cli(&["repl", "--root", &root], Some(input));
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    let p1 = text.find("w1").expect("w1 printed");
    let p2 = text.find("w2").expect("w2 printed");
    let pm = text.find("repl-main").expect("repl-main printed");
    let pd = text.find("repl-done").expect("repl-done printed");
    // The spawn input's root task drains its owned child before the
    // next REPL input runs; the already-completed task awaits cached.
    assert!(p1 < p2 && p2 < pm && pm < pd, "output: {}", text);
}