#![forbid(unsafe_code)]

//! CLI integration tests for dynamic native plugin loading (SPEC 10.8).


use crate::common::{run_cli_in, stderr, stdout, TempProject};
use levitas_plugin_loader::{library_filename, PluginModule};
use levitas_plugin_test_support::{
    arity_fixture_library, collision_fixture_library, entry_panic_fixture_library, fixture_library,
    protocol_close_fixture_library, protocol_next_fixture_library, reserved_host_type_fixture_library,
    signature_panic_fixture_library,
};

fn install_fixture(project: &TempProject, module_name: &str) {
    install_library(
        project,
        module_name,
        &fixture_library().expect("build lvtestplugin fixture"),
    );
}

fn install_library(project: &TempProject, module_name: &str, library: &std::path::Path) {
    let bytes = std::fs::read(library).expect("read fixture plugin");
    install_library_bytes(project, module_name, module_name, &bytes);
}

fn install_library_bytes(
    project: &TempProject,
    alias: &str,
    plugin_name: &str,
    library_bytes: &[u8],
) {
    let plugin_rel = format!("plugin_deps/{alias}");
    let plugin_dir = project.dir.join(&plugin_rel);
    let prebuilt = plugin_dir
        .join("prebuilt")
        .join(levitas_plugin::host_target_triple());
    std::fs::create_dir_all(&prebuilt).expect("create plugin prebuilt dir");
    std::fs::write(prebuilt.join(library_filename(plugin_name)), library_bytes)
        .expect("write fixture plugin");
    std::fs::write(
        plugin_dir.join("levitas.toml"),
        format!(
            "[plugin]\nname = \"{plugin_name}\"\nversion = \"0.1.0\"\nlevitas = \">=0.2.0\"\n"
        ),
    )
    .expect("write plugin manifest");
    register_path_dependency(project, alias, &plugin_rel);
}

fn register_path_dependency(project: &TempProject, alias: &str, rel_path: &str) {
    let manifest_path = project.dir.join("levitas.toml");
    let existing = std::fs::read_to_string(&manifest_path).unwrap_or_default();
    let entry = format!("{alias} = {{ path = \"{rel_path}\" }}\n");
    if existing.contains(&format!("{alias} =")) {
        // Dependency already declared; just ensure the lockfile is current.
    } else {
        let mut updated = existing;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        if updated.is_empty() {
            updated.push_str("[dependencies]\n");
        } else if !updated.contains("[dependencies]") {
            updated.push_str("\n[dependencies]\n");
        }
        updated.push_str(&entry);
        std::fs::write(&manifest_path, updated).expect("write root manifest");
    }
    let root = project.dir.to_str().expect("root");
    let out = run_cli_in(&["install", "--root", root], &project.dir, None);
    assert!(
        out.status.success(),
        "install path dependency failed: stdout={} stderr={}",
        stdout(&out),
        stderr(&out)
    );
}

#[test]
fn cli_loads_plugins_from_project_src_by_default_and_honors_no_plugins() {
    let project = TempProject::new("default");
    project.write(
        "main.lv",
        "import lvtestplugin\nfunction main() -> none {\n    x = lvtestplugin.add(20, 22)\n    if x is int { print(x) }\n}\nmain()\n",
    );
    install_fixture(&project, "lvtestplugin");

    // Explicit run command: enabled by default.
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");

    // Bare script path works as run shorthand.
    let out = run_cli_in(&["main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "42\n");
    assert_eq!(stderr(&out), "");

    // --no-native opts out of loading compiled plugin libraries for run.
    let out = run_cli_in(&["run", "--no-native", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout(&out), "");
    assert!(
        stderr(&out).contains("native plugin modules are disabled"),
        "{}",
        stderr(&out)
    );

    // Manifest/lock resolution is project-root relative, never CWD: running
    // from elsewhere with an absolute entry path still finds the project root.
    let entry = project.dir.join("main.lv");
    let elsewhere = std::env::temp_dir();
    let out = run_cli_in(&["run", entry.to_str().expect("entry path")], &elsewhere, None);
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
         function main() -> none {\n\
             try { lvtestplugin.fail() } catch e { print(e.kind + \"|\" + e.message) }\n\
             try { lvtestplugin.panic_export() } catch e { print(e.kind + \"|\" + e.message) }\n\
             f = function(x: int) -> int { return x + 1 }\n\
             r = lvtestplugin.call_with_script(f, 41)\n\
             if r is int { print(r) }\n\
         }\n\
         main()\n",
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
    install_library_bytes(&project, "lvtestplugin", "lvtestplugin", b"definitely not a shared library");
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
    let fixture_bytes =
        std::fs::read(fixture_library().expect("build lvtestplugin fixture")).expect("read fixture");
    install_library_bytes(&project, "other", "other", &fixture_bytes);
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
    project.write(
        "sample_test.lv",
        "import lvtestplugin\n_value = lvtestplugin.add(1, 2)\nif _value is int {\n    print(_value)\n}\n",
    );
    let out = run_cli_in(&["test", "--root", project.dir.to_str().expect("root")], &project.dir, None);
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert_eq!(stdout(&out), "3\nok   sample_test\n\n1 passed, 0 failed\n");

    let out = run_cli_in(
        &["test", "--no-native", "--root", project.dir.to_str().expect("root")],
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
        Some(
            "import lvtestplugin\n_value = lvtestplugin.add(4, 5); if _value is int { print(_value) }\nexit\n",
        ),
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
        &["repl", "--no-native"],
        &project.dir,
        Some("import lvtestplugin\nexit\n"),
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert!(
        stderr(&out).contains("native plugin modules are disabled"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn cli_plugin_async_exports_and_host_types_work_end_to_end() {
    let project = TempProject::new("async-host");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        "import lvtestplugin\n\
         async function main() -> none {\n\
             a = await lvtestplugin.async_double(21)\n\
             if a is int { print(a) }\n\
             b = await lvtestplugin.async_later(41)\n\
             if b is int { print(b) }\n\
             c = lvtestplugin.new_counter(5)\n\
             if c is lvtestplugin.counter {\n\
                 x = c.add(3)\n\
                 v = c.value\n\
                 l = await c.later()\n\
                 if x is int {\n\
                     if v is int {\n\
                         if l is int { print(c, x, v, l) }\n\
                     }\n\
                 }\n\
             }\n\
             t = lvtestplugin.make_tag(\"x\")\n\
             if t is lvtestplugin.tag {\n\
                 s = t.text()\n\
                 if s is string { print(s) }\n\
             }\n\
             qt = lvtestplugin.make_scope(function() -> int { return 7 })\n\
             if qt is task<int> {\n\
                 q = await qt\n\
                 if q is int { print(q) }\n\
             }\n\
         }\n\
         await main()\n",
    );
    let mut out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(
        stdout(&out),
        "42\n42\ncounter(8) 8 8 9\nx\n7\n"
    );

    // Opting out still blocks plugins even when they provide async/host types.
    out = run_cli_in(&["run", "--no-native", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("native plugin modules are disabled"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn cli_check_probes_validates_metadata_privacy_and_reports_plugin_load_errors() {
    let project = TempProject::new("plugin_check");
    project.write("levitas.toml", "");
    install_fixture(&project, "lvtestplugin");
    let main = project.write(
        "main.lv",
        r#"
import lvtestplugin
async function run() -> none {
    x = lvtestplugin.add(1, 2)
    y = lvtestplugin.add(a=1, b=2)
    z = lvtestplugin.greet(name="ada")
    r = await lvtestplugin.async_double(21)
    v = lvtestplugin.VERSION
    print(x is int, y is int, z is string, r is int, v is string)
}
"#,
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), main.to_str().expect("main")],
        &project.dir,
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "");

    // Metadata arity/keyword names are enforced statically.
    let bad_arity = project.write(
        "bad_arity.lv",
        "import lvtestplugin\nfunction f() -> none { x = lvtestplugin.add(1) }\n",
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), bad_arity.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("missing required argument"), "{}", stderr(&out));

    let bad_kw = project.write(
        "bad_kw.lv",
        "import lvtestplugin\nfunction f() -> none { x = lvtestplugin.sum_list(xs=[1]) }\n",
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), bad_kw.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("does not accept keyword arguments"),
        "{}",
        stderr(&out)
    );

    // Private plugin exports and missing names are rejected.
    let private = project.write(
        "private.lv",
        "import lvtestplugin\nfunction f() -> none { x = lvtestplugin._hidden() }\n",
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), private.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("is private"), "{}", stderr(&out));

    let from_private = project.write(
        "from_private.lv",
        "from lvtestplugin import _hidden\n",
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), from_private.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("is private"), "{}", stderr(&out));

    let missing = project.write(
        "missing.lv",
        "import lvtestplugin\nfunction f() -> none { x = lvtestplugin.nope() }\n",
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), missing.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("no exported name"), "{}", stderr(&out));

    // Plugin variadic exports accept raw boundary any arguments like fixed
    // any parameters and typed native boundary functions.
    let variadic = project.write(
        "variadic.lv",
        r#"
from std.json import parse
import lvtestplugin
function f() -> bool {
    raw = parse("1")
    x = lvtestplugin.call_with_script(raw)
    y = lvtestplugin.fail(raw)
    print(x is int, y is int)
    return true
}
"#,
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), variadic.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));

    // Plugin-declared host types are part of the checked module interface:
    // narrowing exposes their methods and properties.
    let host_type = project.write(
        "host_type.lv",
        r#"
import lvtestplugin
from lvtestplugin import counter
function _host_param(c: counter) -> bool { return c.value is int }
async function g() -> bool {
    c = lvtestplugin.new_counter(5)
    if c is lvtestplugin.counter {
        x = c.add(3)
        y = c.value
        z = await c.later()
        return (x is int) and (y is int) and (z is int)
    }
    return false
}
"#,
    );
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), host_type.to_str().expect("path")],
        &project.dir,
        None,
    );
    assert!(out.status.success(), "stderr={}", stderr(&out));

    // --no-native fails before probing even when the library is installed.
    let out = run_cli_in(
        &["check", "--no-native", "--root", project.dir.to_str().expect("root"), main.to_str().expect("main")],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("native plugin modules are disabled"),
        "{}",
        stderr(&out)
    );

    // Load-time validation failures surface from the check gate.
    let corrupt = TempProject::new("plugin_check_corrupt");
    corrupt.write("main.lv", "import lvtestplugin\nfunction f() -> none { }\n");
    install_library_bytes(&corrupt, "lvtestplugin", "lvtestplugin", b"definitely not a library");
    let out = run_cli_in(
        &["check", "--root", corrupt.dir.to_str().expect("root"), "main.lv"],
        &corrupt.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("cannot load native module 'lvtestplugin'"), "{}", stderr(&out));

    let mismatch = TempProject::new("plugin_check_mismatch");
    mismatch.write("main.lv", "import other\nfunction f() -> none { }\n");
    let fixture_bytes = std::fs::read(fixture_library().expect("build lvtestplugin fixture"))
        .expect("read fixture");
    install_library_bytes(&mismatch, "other", "other", &fixture_bytes);
    let out = run_cli_in(
        &["check", "--root", mismatch.dir.to_str().expect("root"), "main.lv"],
        &mismatch.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("descriptor declares module name 'lvtestplugin'"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn cli_run_plugin_host_type_narrowing_and_methods() {
    let project = TempProject::new("plugin_host_type_run");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        r#"
import lvtestplugin
async function main() -> none {
    c = lvtestplugin.new_counter(5)
    if c is lvtestplugin.counter {
        a = c.add(3)
        v = c.value
        l = await c.later()
        if a is int {
            if v is int {
                if l is int { print(a, v, l) }
            }
        }
    } else {
        print("no")
    }
}
await main()
"#,
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "8 8 9\n");
}


#[test]
fn cli_run_from_imported_plugin_host_types_and_iterator_loop() {
    let project = TempProject::new("plugin_host_type_from_import");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        r#"
from lvtestplugin import counter, seq
import lvtestplugin
function use_counter(c: counter) -> bool {
    if c is counter {
        return c.value is int
    }
    return false
}
function main() -> none {
    raw = lvtestplugin.new_counter(5)
    if raw is counter {
        print(use_counter(raw), raw is lvtestplugin.counter)
    }
    s = lvtestplugin.make_seq([1, 2, 3])
    out: list<bool> = []
    if s is seq {
        if s is iterator<any> {
            for x in s {
                out.append(x is int)
            }
        }
    }
    print(out)
}
main()
"#,
    );
    let out = run_cli_in(&["check", "--root", project.dir.to_str().unwrap(), "main.lv"], &project.dir, None);
    assert!(out.status.success(), "check stderr={}", stderr(&out));
    let out = run_cli_in(&["build", "--root", project.dir.to_str().unwrap(), "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1), "build stderr={}", stderr(&out));
    assert!(
        stderr(&out).contains("standalone runnable builds (lv build) are under construction"),
        "build stderr={}",
        stderr(&out)
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "run stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "true true\n[true, true, true]\n");
}


#[test]
fn cli_rejects_plugin_host_type_and_value_export_name_collision() {
    let project = TempProject::new("plugin_collision");
    project.write("levitas.toml", "");
    project.write("main.lv", "import lvcollide\n");
    install_library(
        &project,
        "lvcollide",
        &collision_fixture_library().expect("build lvcollide fixture"),
    );

    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), "main.lv"],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("lvcollide")
            && err.contains("host type 'clash'")
            && err.contains("same name as a value export"),
        "check must reject colliding plugin metadata: {err}"
    );

    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("lvcollide")
            && err.contains("host type 'clash'")
            && err.contains("same name as a value export"),
        "run must reject colliding plugin metadata: {err}"
    );
}

#[test]
fn cli_rejects_plugin_host_type_reserved_builtin_name() {
    let project = TempProject::new("plugin_reserved_host_type");
    project.write("levitas.toml", "");
    project.write(
        "main.lv",
        "import lvreservedhost\n\
         function main() -> none {\n\
             f = lvreservedhost.make_file()\n\
             s = f.read_text()\n\
             print(s)\n\
         }\n\
         main()\n",
    );
    install_library(
        &project,
        "lvreservedhost",
        &reserved_host_type_fixture_library().expect("build lvreservedhost fixture"),
    );

    // Before reserved-name validation, the typed export's unqualified
    // `ty::host("file")` resolved to the built-in std.fs `file` type and this
    // check accepted `read_text` on the plugin host value.
    let out = run_cli_in(
        &["check", "--root", project.dir.to_str().expect("root"), "main.lv"],
        &project.dir,
        None,
    );
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("lvreservedhost")
            && err.contains("host type 'file'")
            && err.contains("reserved for a built-in host type"),
        "check must reject reserved plugin host type metadata: {err}"
    );

    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert_eq!(out.status.code(), Some(1));
    let err = stderr(&out);
    assert!(
        err.contains("lvreservedhost")
            && err.contains("host type 'file'")
            && err.contains("reserved for a built-in host type"),
        "run must reject reserved plugin host type metadata: {err}"
    );
}

#[test]
fn repl_plugin_and_source_identity_eviction_stays_distinct() {
    let project = TempProject::new("repl_plugin_source_identity");
    install_fixture(&project, "lvtestplugin");
    let source_path = project.dir.join("lvtestplugin.lv");
    let escaped = crate::common::lv_string(&source_path.to_string_lossy());
    let bad_source = crate::common::lv_string("value: string = \"old\"\nthrow \"src-boom\"\n");
    let good_source = crate::common::lv_string("value: int = 7\n");
    let input = format!(
        "import lvtestplugin\nimport std.fs\nfs.write_text({escaped}, {bad_source})\nimport lvtestplugin as a2\nfs.write_text({escaped}, {good_source})\nimport lvtestplugin as a3\na3.value + 1\nexit\n"
    );
    let out = run_cli_in(&["repl"], &project.dir, Some(&input));
    assert!(out.status.success(), "stdout={} stderr={}", stdout(&out), stderr(&out));
    assert!(stdout(&out).contains("8\n"), "stdout={}", stdout(&out));
    assert!(stderr(&out).contains("src-boom"), "stderr={}", stderr(&out));
    assert!(!stderr(&out).contains("type mismatch"), "stderr={}", stderr(&out));
}

#[test]
fn plugin_loader_rejects_host_type_protocol_method_collisions() {
    let next_path =
        protocol_next_fixture_library().expect("build lvprotocolnext fixture");
    let err = match PluginModule::load(&next_path, "lvprotocolnext") {
        Ok(_) => panic!("iterator+next collision must be rejected by PluginModule::load"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), "host");
    assert!(
        err.message().contains("method 'next'")
            && err.message().contains("iterator hook")
            && err.message().contains("bad_next"),
        "{}",
        err.message()
    );

    let close_path =
        protocol_close_fixture_library().expect("build lvprotocolclose fixture");
    let err = match PluginModule::load(&close_path, "lvprotocolclose") {
        Ok(_) => panic!("close+close collision must be rejected by PluginModule::load"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), "host");
    assert!(
        err.message().contains("method 'close'")
            && err.message().contains("close hook")
            && err.message().contains("bad_close"),
        "{}",
        err.message()
    );
}

#[test]
fn plugin_loader_rejects_unbounded_arity_metadata_before_typecheck_or_call() {
    let path = arity_fixture_library().expect("build lvbadarity fixture");
    let err = match PluginModule::load(&path, "lvbadarity") {
        Ok(_) => panic!("unbounded arity metadata must be rejected by PluginModule::load"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), "host");
    assert!(
        err.message().contains("invalid arity for export 'huge'")
            && err.message().contains("exceeds maximum supported arity"),
        "{}",
        err.message()
    );

    // The static check gate and runtime import path reject the plugin at load
    // time instead of materializing an unbounded callable signature.
    let project = TempProject::new("plugin_bad_arity");
    project.write("levitas.toml", "");
    project.write("main.lv", "print(\"before\")\nimport lvbadarity\n");
    install_library(&project, "lvbadarity", &path);

    for args in [
        vec!["check", "--root", project.dir.to_str().expect("root"), "main.lv"],
        vec!["run", "main.lv"],
    ] {
        let out = run_cli_in(&args, &project.dir, None);
        assert_eq!(out.status.code(), Some(1), "args={args:?} stderr={}", stderr(&out));
        assert_eq!(stdout(&out), "", "args={args:?}");
        let err = stderr(&out);
        assert!(
            err.contains("invalid arity for export 'huge'")
                && err.contains("exceeds maximum supported arity"),
            "args={args:?} stderr={err}"
        );
    }
}

#[test]
fn cli_disasm_typechecks_plugin_import_from_project_src() {
    let project = TempProject::new("disasm_plugin");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        "import lvtestplugin\nfunction main() -> none {\n    x = lvtestplugin.add(1, 2)\n    if x is int { print(x) }\n}\nmain()\n",
    );
    let out = run_cli_in(&["disasm", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    let text = stdout(&out);
    assert!(text.contains("=== core proto"), "{text}");
}

#[test]
fn cli_plugin_entry_setup_panics_become_load_errors() {
    for (package, module, library) in [
        (
            "host-type factory",
            "lvpanicentry",
            entry_panic_fixture_library().expect("build lvpanicentry fixture"),
        ),
        (
            "signature expression",
            "lvpanicsig",
            signature_panic_fixture_library().expect("build lvpanicsig fixture"),
        ),
    ] {
        let project = TempProject::new(&format!("panic_entry_{module}"));
        project.write("levitas.toml", "");
        project.write("main.lv", &format!("import {module}\n"));
        install_library(&project, module, &library);

        let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{package} panic must become a load error: stderr={}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), "");
        let err = stderr(&out);
        assert!(
            err.contains(&format!("native module '{module}' entry point failed"))
                || err.contains(&format!("native module '{module}' entry point panicked")),
            "{package} panic must surface as a host load error: {err}"
        );

        let out = run_cli_in(
            &["check", "--root", project.dir.to_str().expect("root"), "main.lv"],
            &project.dir,
            None,
        );
        assert_eq!(
            out.status.code(),
            Some(1),
            "check must report {package} panic as a load error: stderr={}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), "");
        assert!(stderr(&out).contains(module), "{}", stderr(&out));
    }
}

#[test]
fn cli_plugin_host_state_drop_panic_is_contained() {
    let project = TempProject::new("panic_state_drop");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        r#"import lvtestplugin
function make_and_drop() -> none {
    state = lvtestplugin.make_boom_state()
    if state is lvtestplugin.boom_state {
        print(state.value())
    }
}
function main() -> none {
    make_and_drop()
    print(lvtestplugin.boom_state_drops())
}
main()
"#,
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "1\n1\n");
    assert!(
        stderr(&out).contains("fixture host state drop panic"),
        "destructor panic must have run: {}",
        stderr(&out)
    );
}

#[test]
fn cli_plugin_async_op_drop_panic_is_contained() {
    let project = TempProject::new("panic_op_drop");
    install_fixture(&project, "lvtestplugin");
    project.write(
        "main.lv",
        r#"import lvtestplugin
async function main() -> none {
    r = await lvtestplugin.async_boom_drop()
    if r is int { print(r) }
    print(lvtestplugin.boom_op_drops())
}
await main()
"#,
    );
    let out = run_cli_in(&["run", "main.lv"], &project.dir, None);
    assert!(out.status.success(), "stderr={}", stderr(&out));
    assert_eq!(stdout(&out), "13\n1\n");
    assert!(
        stderr(&out).contains("fixture host op drop panic"),
        "operation destructor panic must have run: {}",
        stderr(&out)
    );
}
