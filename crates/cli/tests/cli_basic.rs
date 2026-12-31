#![forbid(unsafe_code)]

mod common;

use common::{run_cli, run_cli_in, stderr, stdout, TempProject};

#[test]
fn cli_help_and_version_flags_and_words() {
    for args in [&["--help"][..], &["-h"][..], &["help"][..]] {
        let out = run_cli(args, None);
        assert!(out.status.success(), "args={args:?} stderr={}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains("Usage:"), "args={args:?} stdout={text}");
        assert!(text.contains("lv lint [--root DIR] [--deny-warnings] [paths...]"), "{text}");
        assert!(
            text.contains("lv disasm [--root DIR] [--stage hir|ssa|lir|bytecode] <paths...>"),
            "{text}"
        );
    }
    for args in [&["--version"][..], &["-V"][..], &["version"][..]] {
        let out = run_cli(args, None);
        assert!(out.status.success(), "args={args:?} stderr={}", stderr(&out));
        assert_eq!(stdout(&out), format!("lv {}\n", env!("CARGO_PKG_VERSION")));
    }
    let out = run_cli(&["--help", "extra"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("usage: lv "), "{}", stderr(&out));
}

#[test]
fn cli_bare_script_path_is_run_shorthand() {
    let project = TempProject::new("bare_run");
    let file = project.write("main.lv", "print(7)\n");
    let path = file.to_str().expect("path");

    let out = run_cli(&[path], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "7\n");

    let out = run_cli(&["--definitely-unknown"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("usage: lv "), "{}", stderr(&out));
}

#[test]
fn cli_rejects_unknown_options_and_missing_values() {
    let out = run_cli(&["--definitely-unknown"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("usage: lv "), "{}", stderr(&out));

    let out = run_cli(&["-"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("usage: lv "), "{}", stderr(&out));

    let out = run_cli(&["lint", "--definitely-unknown"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: unknown option '--definitely-unknown'\n"), "{}", stderr(&out));

    let out = run_cli(&["run", "--root"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: missing value for '--root'\n"), "{}", stderr(&out));

    let out = run_cli(&["test", "--filter"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: missing value for '--filter'\n"), "{}", stderr(&out));

    let out = run_cli(&["run"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("usage: lv "), "{}", stderr(&out));
}

#[test]
fn cli_lint_reports_diagnostics_and_deny_warnings() {
    let project = TempProject::new("lint");
    let clean = project.write("clean.lv", "print(1)\n");
    let out = run_cli(&["lint", clean.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert_eq!(stderr(&out), "");

    let warned = project.write("warned.lv", "if 1 == 1 {\n}\n");
    let out = run_cli(&["lint", warned.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");
    assert!(
        stderr(&out).contains("warning[empty-block]: empty if branch"),
        "{}",
        stderr(&out)
    );

    let out = run_cli(&["lint", "--deny-warnings", warned.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("warning[empty-block]: empty if branch"), "{}", stderr(&out));

    let broken = project.write("broken.lv", "x = nope\n");
    let out = run_cli(&["lint", broken.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("undefined variable 'nope'"), "{}", stderr(&out));
}

#[test]
fn cli_fmt_check_and_write_modes() {
    let project = TempProject::new("fmt");
    let source = "x = 1   \n\n\n\nprint(x)\n";
    let formatted = "x = 1\n\nprint(x)\n";
    let file = project.write("main.lv", source);
    let path = file.to_str().expect("path");

    let out = run_cli(&["fmt", "--check", path], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), format!("{}\n", file.display()));
    assert_eq!(std::fs::read_to_string(&file).expect("read"), source);

    let out = run_cli(&["fmt", path], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&file).expect("read"), formatted);

    let out = run_cli(&["fmt", "--check", path], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");

    let broken = project.write("broken.lv", "function {\n");
    let out = run_cli(&["fmt", broken.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("broken.lv:"), "{}", stderr(&out));
}

#[test]
fn cli_disasm_dumps_bytecode_and_validates_arguments() {
    let project = TempProject::new("disasm");
    let file = project.write("main.lv", "function add(a: int, b: int) -> int { return a + b }\nprint(add(1, 2))\n");
    let path = file.to_str().expect("path");

    let out = run_cli(&["disasm", path], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("=== core proto"), "{text}");
    assert!(text.contains("[function]"), "{text}");
    assert!(text.contains("[module]"), "{text}");
    assert!(text.contains("ADD"), "{text}");
    assert!(text.contains("CALL"), "{text}");

    for (stage, marker) in [
        ("hir", "hir fn"),
        ("ssa", "ssa fn"),
        ("lir", "== LIR program"),
        ("bytecode", "=== core proto"),
    ] {
        let out = run_cli(&["disasm", "--stage", stage, path], None);
        assert!(out.status.success(), "stage={stage} stderr={}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains(marker), "stage={stage} stdout={text}");
    }

    let out = run_cli(&["disasm", "--stage", "bogus", path], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).starts_with("error: unknown disasm stage 'bogus'"),
        "{}",
        stderr(&out)
    );

    let out = run_cli(&["disasm", "--stage"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(
        stderr(&out).starts_with("error: missing value for '--stage'\n"),
        "{}",
        stderr(&out)
    );

    let out = run_cli(&["disasm"], None);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).starts_with("error: disasm needs at least one file\n"), "{}", stderr(&out));
}

#[test]
fn cli_disasm_typechecks_first_rejects_errors_without_dump() {
    let project = TempProject::new("disasm_err");
    let bad = project.write(
        "bad.lv",
        "function bad() -> int {\n    return \"no\"\n}\n",
    );
    let out = run_cli(&["disasm", bad.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "", "no disassembly dump on compile errors");
    let err = stderr(&out);
    assert!(err.contains(&format!("{}: ", bad.display())), "{err}");
    assert!(err.contains(": error:"), "{err}");
    assert!(err.contains("type mismatch"), "{err}");
}

#[test]
fn cli_disasm_resolves_manifest_root_for_absolute_entry_from_other_cwd() {
    let project = TempProject::new("disasm_manifest");
    project.write("levitas.toml", "");
    project.write("lib.lv", "value: int = 3\n");
    let main = project.write(
        "main.lv",
        "import lib\nfunction main() -> none { print(lib.value) }\nmain()\n",
    );
    let elsewhere = TempProject::new("disasm_elsewhere");
    let out = run_cli_in(
        &["disasm", main.to_str().expect("path")],
        &elsewhere.dir,
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("=== core proto"), "{text}");
    assert!(text.contains("[module]"), "{text}");
}

#[test]
fn cli_disasm_honors_root_override_for_imports() {
    let project = TempProject::new("disasm_root");
    project.write("other/util.lv", "v: int = 1\n");
    let main = project.write(
        "main.lv",
        "from util import v\nfunction main() -> none { print(v) }\nmain()\n",
    );
    // Without the override, main.lv has no util.lv sibling and fails.
    let out = run_cli(&["disasm", main.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");

    let root = project.dir.join("other");
    let out = run_cli(
        &[
            "disasm",
            "--root",
            root.to_str().expect("root"),
            main.to_str().expect("path"),
        ],
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert!(stdout(&out).contains("=== core proto"), "{}", stdout(&out));
}
