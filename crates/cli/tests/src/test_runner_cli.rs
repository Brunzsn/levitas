#![forbid(unsafe_code)]


use crate::common::{lv_string, run_cli, stderr, stdout, TempProject};

#[test]
fn cli_test_runs_valid_typed_test_file_with_root_import() {
    let project = TempProject::new("typed_test");
    project.write("levitas.toml", "");
    project.write(
        "lib.lv",
        "function value() -> int { return 41 }\n",
    );
    project.write(
        "tests/math_test.lv",
        "from lib import value\nprint(value() + 1)\n",
    );
    let root = project.dir.to_str().expect("root");
    let out = run_cli(&["test", "--root", root], None);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out), "42\nok   math_test\n\n1 passed, 0 failed\n");
    assert_eq!(stderr(&out), "");
}

#[test]
fn cli_test_compile_failure_fails_file_without_executing_it() {
    let project = TempProject::new("compile_fail_test");
    project.write("levitas.toml", "");
    let marker = project.dir.join("ran.txt");
    let source = format!(
        "import std.fs\npath: string = {}\nfs.write_text(path, \"ran\")\nbad: int = \"not int\"\n",
        lv_string(&marker.to_string_lossy())
    );
    let file = project.write("tests/bad_test.lv", &source);
    let root = project.dir.to_str().expect("root");
    let out = run_cli(
        &["test", "--root", root, file.to_str().expect("test path")],
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "FAIL bad_test\n\n0 passed, 1 failed\n");
    let err = stderr(&out);
    assert!(err.contains("error:"), "stderr={err}");
    assert!(err.contains("bad_test.lv"), "stderr={err}");
    assert!(err.contains("expected type: int"), "stderr={err}");
    assert!(err.contains("found type: string"), "stderr={err}");
    assert!(!marker.exists(), "compile-failed test file must not execute");
}

#[test]
fn cli_test_filter_selects_files_before_gating() {
    let project = TempProject::new("filter_test");
    project.write("levitas.toml", "");
    project.write("tests/alpha_test.lv", "print(\"alpha\")\n");
    project.write("tests/beta_test.lv", "broken: int = \"no\"\n");
    let root = project.dir.to_str().expect("root");

    let out = run_cli(&["test", "--root", root, "--filter", "alpha"], None);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out), "alpha\nok   alpha_test\n\n1 passed, 0 failed\n");
    assert_eq!(stderr(&out), "");

    let out = run_cli(&["test", "--root", root, "--filter", "beta"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "FAIL beta_test\n\n0 passed, 1 failed\n");
    assert!(stderr(&out).contains("expected type: int"), "{}", stderr(&out));

    let out = run_cli(&["test", "--root", root, "--filter", "missing"], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "\n0 passed, 0 failed\n");
}

#[test]
fn cli_test_plugin_policy_gates_imports() {
    let project = TempProject::new("plugin_test_runner");
    project.write("levitas.toml", "");
    let file = project.write("sample_test.lv", "import missingplugin; print(1)\n");
    let root = project.dir.to_str().expect("root");
    let path = file.to_str().expect("path");

    let out = run_cli(&["test", "--root", root, path], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "FAIL sample_test\n\n0 passed, 1 failed\n");
    let err = stderr(&out);
    assert!(err.contains("module 'missingplugin' not found"), "stderr={err}");
    assert!(
        !err.contains("src"),
        "there are no implicit plugin search directories: {err}"
    );
    assert!(err.contains("missingplugin.lv"), "stderr={err}");

    let out = run_cli(&["test", "--no-native", "--root", root, path], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "FAIL sample_test\n\n0 passed, 1 failed\n");
    let err = stderr(&out);
    assert!(err.contains("dynamic plugin loading disabled"), "stderr={err}");
}
