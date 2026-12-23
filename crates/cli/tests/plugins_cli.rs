#![forbid(unsafe_code)]

//! CLI integration tests for dynamic native plugin loading (SPEC 10.8).

mod common;

use common::{run_cli_in, stderr, stdout, TempProject};
use levitas_plugin_loader::library_filename;
use levitas_plugin_test_support::fixture_library;

fn install_fixture(project: &TempProject, module_name: &str) {
    let dest = project.dir.join("src").join(library_filename(module_name));
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).expect("create src");
    }
    std::fs::copy(
        fixture_library().expect("build lvtestplugin fixture"),
        dest,
    )
    .expect("copy fixture plugin");
}

fn write_fixture_bytes(project: &TempProject, rel: &str) {
    let path = project.dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent");
    }
    std::fs::copy(
        fixture_library().expect("build lvtestplugin fixture"),
        path,
    )
    .expect("copy fixture bytes");
}

#[test]
fn cli_loads_plugins_from_project_src_by_default_and_honors_no_plugins() {
    let project = TempProject::new("default");
    project.write("main.lv", "import lvtestplugin\nprint(lvtestplugin.add(20, 22))\n");
    install_fixture(&project, "lvtestplugin");

    // Explicit run command: enabled by default.
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");

    // 0.1.0-compatible shorthand: enabled by default.
    let out = run_cli_in(&["main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");

    // --no-plugins opts out for the shorthand and for run.
    let out = run_cli_in(&["--no-plugins", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert!(stderr(&out).contains("module 'lvtestplugin' not found"), "{}", stderr(&out));

    let out = run_cli_in(&["run", "--no-plugins", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert!(stderr(&out).contains("module 'lvtestplugin' not found"), "{}", stderr(&out));

    // Search dir is project-root relative, never CWD: running from elsewhere
    // with an absolute entry path still finds <entry-root>/src.
    let entry = project.dir.join("main.lv");
    let elsewhere = std::env::temp_dir();
    let out = run_cli_in(&[entry.to_str().expect("entry path")], &elsewhere, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");
}

#[test]
fn cli_plugin_errors_are_catchable_and_panics_become_host_errors() {
    let project = TempProject::new("errors");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        "import lvtestplugin\n\
         try { lvtestplugin.fail() } catch e { print(e.kind + \"|\" + e.message) }\n\
         try { lvtestplugin.panic_export() } catch e { print(e.kind + \"|\" + e.message) }\n\
         f = function(x) { return x + 1 }\n\
         print(lvtestplugin.call_with_script(f, 41))\n",
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "value|plugin failure\nhost|native plugin panicked\n42\n");
}

#[test]
fn cli_plugin_load_and_descriptor_errors_abort_before_user_code() {
    // Corrupt library file.
    let project = TempProject::new("badlib");
    project.write("main.lv", "print(\"before\")\nimport lvtestplugin\n");
    project.write(&format!("src/{}", library_filename("lvtestplugin")), "definitely not a shared library");
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert!(
        stderr(&out).contains("cannot load native module 'lvtestplugin'"),
        "{}",
        stderr(&out)
    );

    // Library built for lvtestplugin but imported under another name.
    let project = TempProject::new("mismatch");
    project.write("main.lv", "print(\"before\")\nimport other\n");
    write_fixture_bytes(&project, &format!("src/{}", library_filename("other")));
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert!(
        stderr(&out).contains("native module 'other' descriptor declares module name 'lvtestplugin'"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn cli_test_runner_enables_plugins_by_default_and_accepts_no_plugins() {
    let project = TempProject::new("runner");
    install_fixture(&project, "lvtestplugin");
    project.write("sample_test.lv", "import lvtestplugin\nprint(lvtestplugin.add(1, 2))\n");
    let out = run_cli_in(&["test", "--root", project.dir.to_str().expect("root")], &project.dir, None);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out), "3\nok   sample_test\n\n1 passed, 0 failed\n");

    let out = run_cli_in(
        &["test", "--no-plugins", "--root", project.dir.to_str().expect("root")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "FAIL sample_test\n\n0 passed, 1 failed\n");
}

#[test]
fn repl_imports_plugins_by_default_and_honors_no_plugins() {
    let project = TempProject::new("repl");
    install_fixture(&project, "lvtestplugin");
    let out = run_cli_in(
        &["repl"],
        &project.dir,
        Some("import lvtestplugin\nprint(lvtestplugin.add(4, 5))\nexit\n"),
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!(
            "lv {} - type 'exit' to quit, multi-line blocks are joined automatically\nlv> lv> 9\nlv> ",
            env!("CARGO_PKG_VERSION")
        )
    );

    let out = run_cli_in(
        &["repl", "--no-plugins"],
        &project.dir,
        Some("import lvtestplugin\nexit\n"),
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert!(stderr(&out).contains("module 'lvtestplugin' not found"), "{}", stderr(&out));
}

#[test]
fn cli_plugin_async_exports_and_host_types_work_end_to_end() {
    let project = TempProject::new("async-host");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        "import lvtestplugin\n\
         print(await lvtestplugin.async_double(21))\n\
         print(await lvtestplugin.async_later(41))\n\
         c = lvtestplugin.new_counter(5)\n\
         print(c, c.add(3), c.value, await c.later())\n\
         print(lvtestplugin.make_tag(\"x\").text())\n\
         print(await lvtestplugin.make_scope(function() { return 7 }))\n",
    );
    let mut out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "42\n42\ncounter(8) 8 8 9\nx\n7\n"
    );

    // Opting out still blocks plugins even when they provide async/host types.
    out = run_cli_in(&["run", "--no-plugins", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("module 'lvtestplugin' not found"), "{}", stderr(&out));
}
