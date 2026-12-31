#![forbid(unsafe_code)]

//! `std.fs` through the CLI binary (SPEC 10.5): bundled module is
//! enabled by the CLI and `std.fs.stderr` writes to process standard
//! error without touching standard output.

mod common;

use common::{lv_path, run_cli, stderr, stdout, TempProject};

#[test]
fn cli_run_std_fs_roundtrip_and_stderr_separation() {
    let project = TempProject::new("run");
    let data = project.dir.join("data.txt");
    let source = format!(
        r#"import std.fs
p: string = {}
fs.write_text(p, "hello")
print(fs.read_text(p))
fs.stderr("warn", 7)
"#,
        lv_path(&data)
    );
    let entry = project.write("main.lv", &source);
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "hello\n");
    assert_eq!(stderr(&out), "warn 7\n");
    assert_eq!(std::fs::read_to_string(&data).unwrap(), "hello");
}
