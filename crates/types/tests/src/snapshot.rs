#![forbid(unsafe_code)]

use levitas_types::{
    check_file, check_file_parsed, check_file_source, CheckOptions, CheckerSession,
    DiagnosticStyle, SnapshotResolution,
};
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
            "levitas-types-snapshot-{}-{}-{}",
            std::process::id(),
            name,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempProject { dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&path, content).expect("write file");
        path
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn canonical_identity(path: &PathBuf) -> String {
    let canonical = std::fs::canonicalize(path).expect("canonicalize");
    let text = canonical.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

#[test]
fn check_file_parsed_checks_supplied_source_without_rereading_disk() {
    let project = TempProject::new("parsed-entry");
    let entry = project.write("main.lv", "value: int = 1\n");
    let options = CheckOptions::new().root(project.dir.clone());

    // Disk has a valid entry; the supplied source has a type error. The gate
    // must check the supplied source (the old path re-read disk and passed).
    let bad_source = "value: int = \"bad\"\n";
    let bad_stmts = levitas_syntax::parse_source(bad_source).expect("parse");
    let rejected = check_file_parsed(&entry, bad_source, bad_stmts, &options);
    assert!(rejected.has_errors(), "expected supplied type error: {:?}", rejected.diagnostics);
    assert!(
        rejected.diagnostics.iter().any(|d| {
            d.path.as_deref() == Some(entry.display().to_string().as_str())
                && d.message.contains("type mismatch")
        }),
        "{:?}",
        rejected.diagnostics
    );

    // Disk has a type error; the supplied source is valid. The gate must
    // accept the supplied source without re-reading the bad disk version.
    project.write("main.lv", "value: int = \"bad\"\n");
    let good_source = "value: int = 2\n";
    let good_stmts = levitas_syntax::parse_source(good_source).expect("parse");
    let accepted = check_file_parsed(&entry, good_source, good_stmts, &options);
    assert!(!accepted.has_errors(), "{:?}", accepted.diagnostics);
}

#[test]
fn check_file_source_reports_supplied_syntax_error_without_disk_reread() {
    let project = TempProject::new("source-entry");
    let entry = project.write("main.lv", "value: int = 1\n");
    let options = CheckOptions::new().root(project.dir.clone());
    let bad_source = "value: int = \n";
    let result = check_file_source(&entry, bad_source, &options);
    assert!(result.has_errors());
    assert!(
        result.diagnostics.iter().any(|d| {
            d.path.as_deref() == Some(entry.display().to_string().as_str())
                && d.style == DiagnosticStyle::Syntax
                && d.line == 2
        }),
        "{:?}",
        result.diagnostics
    );
}

#[test]
fn checked_result_snapshot_captures_dependency_sources_and_identities() {
    let project = TempProject::new("snapshot-deps");
    project.write("dep.lv", "value: int = 1\n");
    let entry = project.write("main.lv", "import dep\nx: int = dep.value\n");
    let options = CheckOptions::new().root(project.dir.clone());
    let result = check_file(&entry, &options);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);

    let dep_identity = canonical_identity(&project.dir.join("dep.lv"));
    match result.source_snapshot().resolution("dep") {
        Some(SnapshotResolution::Source(index)) => {
            let source = result.source_snapshot().source(index).expect("snapshot source");
            assert_eq!(source.identity, dep_identity);
            assert!(!source.stmts.is_empty());
        }
        other => panic!("expected dep source resolution, got {other:?}"),
    }
}

#[test]
fn checker_session_snapshot_captures_new_dependency_imports() {
    let project = TempProject::new("session-snapshot");
    project.write("dep.lv", "value: int = 1\n");
    let mut session = CheckerSession::new(CheckOptions::new().root(project.dir.clone()));
    let checked = session.check_source("import dep\nx: int = dep.value\n");
    assert!(!checked.has_errors(), "{:?}", checked.diagnostics);
    match checked.source_snapshot().resolution("dep") {
        Some(SnapshotResolution::Source(index)) => {
            let source = checked.source_snapshot().source(index).expect("snapshot source");
            assert_eq!(source.identity, canonical_identity(&project.dir.join("dep.lv")));
        }
        other => panic!("expected dep source resolution, got {other:?}"),
    }
}
