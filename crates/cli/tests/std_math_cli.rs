#![forbid(unsafe_code)]

//! `std.math` through the release CLI binary (SPEC 10.5): the CLI enables
//! all bundled modules; `import std.math` and `from std.math import ...`
//! both work, the `std` segment never resolves to a file, and unknown
//! `std.*` modules stay not found.

mod common;

use common::{run_cli, stderr, stdout, TempProject};

#[test]
fn cli_run_import_and_from_import_std_math_over_std_file() {
    let project = TempProject::new("run");
    // Decoy file: the std segment must resolve to the native registry.
    project.write("std/math.lv", "v = 999\npi = 0\n");
    project.write(
        "main.lv",
        "import std.math\nfrom std.math import idiv, divmod, floor, ceil, round, pi, e\nfunction main() -> none {\n    print(math.pi)\n    print(pi)\n    print(e)\n    print(idiv(-7, 2))\n    print(divmod(-7, 2))\n    d = divmod(7, -2)\n    q = d.first\n    r = d.second\n    print(q)\n    print(r)\n    print(floor(2.5))\n    print(ceil(2.5))\n    print(round(-2.5))\n    print(string(math.idiv))\n    print(type(math.idiv))\n    print(string(math))\n}\nmain()\n",
    );
    let entry = project.entry();
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().collect::<Vec<_>>(),
        [
            "3.141592653589793",
            "3.141592653589793",
            "2.718281828459045",
            "-4",
            "Pair { first: -4, second: 1 }",
            "-4",
            "-1",
            "2",
            "3",
            "-3",
            "<native std.math.idiv>",
            "function",
            "<module std.math>",
        ]
    );
}

#[test]
fn cli_run_subcommand_also_enables_std_math() {
    let project = TempProject::new("runsub");
    project.write(
        "main.lv",
        "from std.math import round\nprint(round(2.5))\nprint(round(-2.5))\n",
    );
    let entry = project.entry();
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out).lines().collect::<Vec<_>>(), ["3", "-3"]);
}

#[test]
fn cli_unknown_std_module_and_missing_export_are_load_errors() {
    let project = TempProject::new("unknown");
    project.write("main.lv", "print(\"before\")\nimport std.nothere\n");
    let entry = project.entry();
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "", "no user code runs before load completes");
    assert!(
        stderr(&out).contains("module 'std.nothere' not found"),
        "{}",
        stderr(&out)
    );

    let project2 = TempProject::new("missingexport");
    project2.write("main.lv", "from std.math import sin\nprint(sin(1))\n");
    let entry2 = project2.entry();
    let out2 = run_cli(&["run", entry2.to_str().expect("path")], None);
    assert_eq!(out2.status.code(), Some(1));
    assert!(
        stderr(&out2).contains("module 'std.math' has no exported name 'sin'"),
        "{}",
        stderr(&out2)
    );

    let project3 = TempProject::new("noextra");
    // `std` alone is not a binding; use the namespace binding instead.
    project3.write("main.lv", "import std.math\nprint(math.sqrt(4))\n");
    let entry3 = project3.entry();
    let out3 = run_cli(&["run", entry3.to_str().expect("path")], None);
    assert_eq!(out3.status.code(), Some(1));
    assert!(
        stderr(&out3).contains("module 'std.math' has no exported name 'sqrt'"),
        "{}",
        stderr(&out3)
    );
}

#[test]
fn cli_repl_imports_std_math() {
    let project = TempProject::new("repl");
    let root = project.dir.to_str().expect("root").to_string();
    let input =
        "from std.math import idiv, divmod\nprint(idiv(-7, 2))\nprint(divmod(7, -2))\nexit\n";
    let out = run_cli(&["repl", "--root", &root], Some(input));
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("-4"), "stdout: {text}");
    assert!(text.contains("Pair { first: -4, second: -1 }"), "stdout: {text}");
}
