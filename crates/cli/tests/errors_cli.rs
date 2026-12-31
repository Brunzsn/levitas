#![forbid(unsafe_code)]

mod common;

use common::{run_cli, stderr, stdout, TempProject};
use std::process::Output;

fn run_source(name: &str, source: &str) -> (TempProject, Output) {
    let project = TempProject::new(name);
    let path = project.write("main.lv", source);
    let output = run_cli(&["run", path.to_str().expect("path")], None);
    (project, output)
}

#[test]
fn uncaught_runtime_error_in_file_mode_prints_line_and_exits_1() {
    let (_project, output) = run_source("line", "_x: int = 1\n_y: float = 1 / 0\n");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "Error: line 2: division by zero\n");
}

#[test]
fn compile_top_level_return_reports_position_and_error() {
    let (project, output) = run_source("linezero", "return 1\n");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        stderr(&output),
        format!(
            "{}: 1:1: error: 'return' outside a function\n",
            project.entry().display()
        )
    );
}

#[test]
fn uncaught_throw_in_file_mode_prints_line_and_message() {
    let (_project, output) = run_source("throw", "throw \"boom\"\n");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "Error: line 1: boom\n");
}

#[test]
fn caught_try_catch_finally_prints_in_order() {
    let source = "function main() -> none {\n    try { print(\"t\"); x = 1 / 0 } catch e { print(\"c\") } finally { print(\"f\") }\n}\nmain()\n";
    let (_project, output) = run_source("order", source);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "t\nc\nf\n");
    assert_eq!(stderr(&output), "");
}

#[test]
fn parse_error_is_not_caught_by_try() {
    let source = "try { x = } catch e { print(\"caught\") }\n";
    let (project, output) = run_source("parse", source);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    let err = stderr(&output);
    assert!(err.contains("expected expression"), "stderr: {}", err);
    let path = project.entry();
    assert!(err.starts_with(&format!("{}:", path.display())), "stderr: {}", err);
}

#[test]
fn lex_error_is_not_caught_by_try() {
    let source = "try { x = \"unterminated } catch e { print(\"caught\") }\n";
    let (_project, output) = run_source("lex", source);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    let err = stderr(&output);
    assert!(err.contains("unterminated string"), "stderr: {}", err);
}

#[test]
fn exit_is_not_caught_and_finally_does_not_run() {
    let source = "function main() -> none {\n    try { exit(3) } catch e { print(\"caught\") } finally { print(\"fin\") }\n}\nmain()\n";
    let (_project, output) = run_source("exit", source);
    assert_eq!(output.status.code(), Some(3));
    assert_eq!(stdout(&output), "");
}

#[test]
fn repl_prints_message_without_line_and_continues_after_error() {
    let output = run_cli(&[], Some("1 / 0\n40 + 2\n"));
    assert_eq!(output.status.code(), Some(0));
    let err = stderr(&output);
    assert_eq!(err, "Error: division by zero\n");
    let out = stdout(&output);
    assert!(out.contains("42"), "stdout: {}", out);
}

#[test]
fn repl_runs_multiline_try_catch() {
    let output = run_cli(
        &[],
        Some("try {\n1 / 0\n} catch _e {\nprint(_e.kind)\n}\n"),
    );
    assert_eq!(output.status.code(), Some(0));
    let out = stdout(&output);
    assert!(out.contains("zero_division"), "stdout: {}", out);
}

#[test]
fn compile_gate_rejects_before_file_side_effect_and_prints_diagnostics() {
    let project = TempProject::new("gate_side_effect");
    let marker = project.dir.join("marker.txt");
    let marker_lit = marker.display().to_string().replace('\\', "\\\\");
    let source = format!(
        "import std.fs\nfunction main() -> none {{\n    print(\"before\")\n    fs.write_text(\"{}\", \"written\")\n    x: int = \"nope\"\n}}\nmain()\n",
        marker_lit
    );
    let entry = project.write("main.lv", &source);
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "", "no body code may run before the compile gate passes");
    assert!(!marker.exists(), "no filesystem side effect may run");
    let err = stderr(&out);
    let path = entry.display().to_string();
    assert!(err.contains(&format!("{}: 5:", path)), "{err}");
    assert!(err.contains(": error:"), "{err}");
    assert!(err.contains("expected type: int"), "{err}");
    assert!(err.contains("found type: string") || err.contains("type mismatch"), "{err}");
    assert!(!err.contains("Error: line"), "{err}");
}
