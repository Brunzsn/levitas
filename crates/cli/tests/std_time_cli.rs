#![forbid(unsafe_code)]

//! `std.time` through the CLI binary (SPEC 10.5/13.3): the CLI enables
//! all bundled modules and supplies the lazy std timer driver, so
//! `await sleep(ms)` works and synchronous scripts are unaffected.

mod common;

use common::{run_cli, stderr, stdout, TempProject};

#[test]
fn cli_run_std_time_sleep_and_unix() {
    let project = TempProject::new("run");
    project.write(
        "main.lv",
        "import std.time\nprint(type(time.sleep))\nprint(string(time.sleep))\nprint(time.unix() > 0.0)\nprint(time.unix_ms() > 0)\nawait time.sleep(20)\nprint(\"slept\")\n",
    );
    let entry = project.entry();
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out).lines().collect::<Vec<_>>(),
        ["function", "<native std.time.sleep>", "true", "true", "slept"]
    );
}

#[test]
fn cli_run_sync_script_without_sleep() {
    let project = TempProject::new("sync");
    project.write("main.lv", "print(1 + 1)\n");
    let entry = project.entry();
    let out = run_cli(&["run", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "2\n");
}

#[test]
fn cli_repl_std_time_sleep_and_multi_name_imports() {
    // Both REPL entry points wire the lazy timer driver; several
    // names imported in one REPL input all bind (regression pin for
    // the multi-name from-import REPL quirk) across later inputs.
    let input = "from std.math import pi, e\nprint(pi)\nprint(e)\nfrom std.time import sleep, unix_ms\nprint(type(sleep))\nawait sleep(5)\nprint(unix_ms() > 0)\nexit\n";
    let out = run_cli(&[], Some(input));
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "lv {} - type 'exit' to quit, multi-line blocks are joined automatically\nlv> lv> 3.141592653589793\nlv> 2.718281828459045\nlv> lv> function\nlv> lv> true\nlv> ",
            env!("CARGO_PKG_VERSION")
        )
    );
    assert_eq!(stderr(&out), "");
}

#[test]
fn cli_test_runs_std_time_sleep() {
    let project = TempProject::new("test");
    project.write(
        "time_test.lv",
        "from std.time import sleep, unix\nawait sleep(5)\nif unix() <= 0.0 { _x = 1 / 0 }\nprint(\"ran\")\n",
    );
    let entry = project.dir.join("time_test.lv");
    let out = run_cli(&["test", entry.to_str().expect("path")], None);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out), "ran\nok   time_test\n\n1 passed, 0 failed\n");
    assert_eq!(stderr(&out), "");
}
