#![forbid(unsafe_code)]

//! Regression tests for issue #247: execution must consume the parsed module
//! snapshot produced by the compile gate instead of re-reading changed files.

use levitas_core::Value;
use levitas_executor::{Interpreter, ModuleSnapshot};
use levitas_syntax::ast::Stmt;
use levitas_syntax::{lexer, parser};
use std::path::Path;

pub mod common;
use common::TempProject;

fn parse(src: &str) -> Vec<Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}

fn canonical_identity(path: &Path) -> String {
    let canonical = std::fs::canonicalize(path).expect("canonicalize");
    let text = canonical.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn nested_snapshot(project: &TempProject) -> ModuleSnapshot {
    let dep_path = project.join("dep.lv");
    let sub_path = project.join("sub.lv");
    let mut snapshot = ModuleSnapshot::new();
    let dep = snapshot.add_source(
        &canonical_identity(&dep_path),
        parse("import sub\nvalue: int = 10 + sub.offset\n"),
    );
    let sub = snapshot.add_source(
        &canonical_identity(&sub_path),
        parse("offset: int = 5\n"),
    );
    snapshot.bind_source("dep", dep);
    snapshot.bind_source("sub", sub);
    snapshot
}

fn remove_source_files(project: &TempProject) {
    std::fs::write(project.join("dep.lv"), "value: int = 999\n").expect("overwrite dep");
    std::fs::write(project.join("sub.lv"), "offset: int = 99\n").expect("overwrite sub");
    std::fs::remove_file(project.join("dep.lv")).expect("remove dep");
    std::fs::remove_file(project.join("sub.lv")).expect("remove sub");
}

#[test]
fn entry_run_uses_snapshot_after_dependency_files_change_and_disappear() {
    let project = TempProject::new("snapshot-entry");
    project.write("dep.lv", "import sub\nvalue: int = 10 + sub.offset\n");
    project.write("sub.lv", "offset: int = 5\n");
    let snapshot = nested_snapshot(&project);
    remove_source_files(&project);

    let mut interp = Interpreter::new();
    interp.set_project_root(project.dir.clone());
    let entry = parse("import dep\nresult: int = dep.value\n");
    interp
        .run_parsed_source_with_snapshot(&entry, "entry", &snapshot)
        .expect("entry should run from snapshot");
    let value = interp
        .run_repl(&parse("result"))
        .expect("eval result")
        .expect("trailing value");
    assert_eq!(value, Value::int(15));
}

#[test]
fn repl_run_and_load_module_use_snapshot_after_dependency_files_disappear() {
    let project = TempProject::new("snapshot-repl");
    project.write("dep.lv", "import sub\nvalue: int = 10 + sub.offset\n");
    project.write("sub.lv", "offset: int = 5\n");
    let snapshot = nested_snapshot(&project);
    remove_source_files(&project);

    let mut repl = Interpreter::new();
    repl.set_project_root(project.dir.clone());
    let entry = parse("import dep\nresult: int = dep.value\n");
    repl.run_with_snapshot(&entry, &snapshot).expect("repl-style run from snapshot");
    assert_eq!(repl.get_global("result"), Some(Value::int(15)));

    let mut loader = Interpreter::new();
    loader.set_project_root(project.dir.clone());
    let namespace = loader
        .load_module_by_name_with_snapshot("dep", &snapshot)
        .expect("load module from snapshot");
    assert_eq!(
        loader.module_export(&namespace, "value").expect("export value"),
        Value::int(15)
    );
}

#[test]
fn snapshot_plugin_resolution_does_not_fall_back_to_new_source_file() {
    // A snapshot that resolves a dotted name to a plugin must not fall back
    // to reading a source file that appeared after the compile gate.
    let project = TempProject::new("snapshot-plugin");
    let mut snapshot = ModuleSnapshot::new();
    snapshot.bind_plugin("plug");
    project.write("plug.lv", "function {\n");

    let mut interp = Interpreter::new();
    interp.set_project_root(project.dir.clone());
    let entry = parse("import plug\n");
    let err = interp
        .run_parsed_source_with_snapshot(&entry, "entry", &snapshot)
        .expect_err("plugin-only snapshot must not read the new source file");
    assert_eq!(err.kind(), "io", "{}", err.msg());
    assert!(err.msg().contains("module 'plug' not found"), "{}", err.msg());
}
