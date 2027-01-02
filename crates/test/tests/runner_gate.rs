#![forbid(unsafe_code)]

use levitas_test::run_files_with_root_plugins;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempProject {
    dir: PathBuf,
}

impl TempProject {
    fn new(name: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "levitas-test-gate-{}-{}-{}",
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

#[test]
fn valid_typed_test_file_runs_with_project_root_imports() {
    let project = TempProject::new("valid");
    project.write(
        "lib.lv",
        "value: int = 41\nfunction plus_one(n: int) -> int { return n + 1 }\n",
    );
    let marker = project.dir.join("ran.txt");
    let test_file = project.write(
        "tests/typed_test.lv",
        &format!(
            "import std.fs\nfrom lib import plus_one\nout: string = {}\nfs.write_text(out, string(plus_one(41)))\n",
            lv_string(&marker.to_string_lossy())
        ),
    );
    let report = run_files_with_root_plugins(&[test_file], None, Some(&project.dir), true);
    assert!(report.all_passed(), "outcomes: {:?}", report.outcomes);
    assert_eq!(report.passed(), 1);
    assert_eq!(std::fs::read_to_string(&marker).expect("marker"), "42");
}

#[test]
fn compile_error_fails_without_executing_any_statement() {
    let project = TempProject::new("compile_fail");
    let marker = project.dir.join("ran.txt");
    let test_file = project.write(
        "tests/bad_test.lv",
        &format!(
            "import std.fs\nout: string = {}\nfs.write_text(out, \"ran\")\nbad: int = \"not an int\"\n",
            lv_string(&marker.to_string_lossy())
        ),
    );
    let report = run_files_with_root_plugins(&[test_file], None, Some(&project.dir), true);
    assert_eq!(report.failed(), 1);
    let outcome = &report.outcomes[0];
    assert!(!outcome.passed);
    let error = outcome.error.as_deref().unwrap_or("");
    assert!(error.contains("error:"), "error: {error}");
    assert!(error.contains("bad_test.lv"), "error: {error}");
    assert!(error.contains("expected type: int"), "error: {error}");
    assert!(!marker.exists(), "test file body must not execute on compile error");
}

#[test]
fn syntax_error_fails_without_execution() {
    let project = TempProject::new("syntax_fail");
    let marker = project.dir.join("ran.txt");
    let test_file = project.write(
        "tests/syntax_test.lv",
        &format!(
            "import std.fs\nout: string = {}\nfs.write_text(out, \"ran\")\nfunction {{\n",
            lv_string(&marker.to_string_lossy())
        ),
    );
    let report = run_files_with_root_plugins(&[test_file], None, Some(&project.dir), true);
    assert_eq!(report.failed(), 1);
    let outcome = &report.outcomes[0];
    assert!(!outcome.passed);
    let error = outcome.error.as_deref().unwrap_or("");
    assert!(error.contains("syntax_test.lv: 4:"), "error: {error}");
    assert!(!marker.exists(), "syntax errors reject the file before execution");
}

#[test]
fn plugin_policy_matches_runner_project_root_without_implicit_search_dirs() {
    let project = TempProject::new("plugin_policy");
    let test_file = project.write(
        "tests/plugin_test.lv",
        "import missingplugin\nprint(1)\n",
    );
    let enabled = run_files_with_root_plugins(
        std::slice::from_ref(&test_file),
        None,
        Some(&project.dir),
        true,
    );
    assert_eq!(enabled.failed(), 1);
    let enabled_error = enabled.outcomes[0].error.as_deref().unwrap_or("");
    assert!(
        enabled_error.contains("module 'missingplugin' not found"),
        "error: {enabled_error}"
    );
    assert!(
        enabled_error.contains("missingplugin.lv"),
        "expected root module candidate: {enabled_error}"
    );
    assert!(
        !enabled_error.contains("src"),
        "there are no implicit plugin search directories: {enabled_error}"
    );

    let disabled = run_files_with_root_plugins(&[test_file], None, Some(&project.dir), false);
    assert_eq!(disabled.failed(), 1);
    let disabled_error = disabled.outcomes[0].error.as_deref().unwrap_or("");
    assert!(
        disabled_error.contains("dynamic plugin loading disabled"),
        "error: {disabled_error}"
    );
}

#[test]
fn filter_selects_by_file_name_before_gating_and_execution() {
    let project = TempProject::new("filter");
    let alpha_marker = project.dir.join("alpha.txt");
    let bad_marker = project.dir.join("bad.txt");
    let alpha = project.write(
        "tests/alpha_test.lv",
        &format!(
            "import std.fs\nout: string = {}\nfs.write_text(out, \"alpha\")\n",
            lv_string(&alpha_marker.to_string_lossy())
        ),
    );
    let bad = project.write(
        "tests/bad_test.lv",
        &format!(
            "import std.fs\nout: string = {}\nfs.write_text(out, \"bad\")\nbroken: int = \"no\"\n",
            lv_string(&bad_marker.to_string_lossy())
        ),
    );
    let report = run_files_with_root_plugins(
        &[alpha, bad],
        Some("alpha"),
        Some(&project.dir),
        true,
    );
    assert_eq!(report.total(), 1);
    assert_eq!(report.outcomes[0].name, "alpha_test");
    assert!(report.all_passed(), "outcomes: {:?}", report.outcomes);
    assert_eq!(std::fs::read_to_string(&alpha_marker).expect("alpha marker"), "alpha");
    assert!(!bad_marker.exists(), "filtered-out file must not run");

    let none = run_files_with_root_plugins(
        &[project.dir.join("tests/alpha_test.lv"), project.dir.join("tests/bad_test.lv")],
        Some("does_not_match"),
        Some(&project.dir),
        true,
    );
    assert_eq!(none.total(), 0);
    assert!(none.all_passed());
}
