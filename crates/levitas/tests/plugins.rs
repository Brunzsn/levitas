#![forbid(unsafe_code)]

//! Integration tests for dynamic native plugin loading through the embedding
//! API (SPEC 10.8).

mod common;

use common::{CaptureWriter, TempProject};
use levitas::Interpreter;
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

#[test]
fn embedder_dynamic_plugins_are_opt_in_and_resolve_from_search_dirs() {
    let project = TempProject::new("optin");
    install_fixture(&project, "lvtestplugin");

    // Default embedded interpreter: dynamic plugins are disabled.
    let mut disabled = Interpreter::builder()
        .project_root(&project.dir)
        .build()
        .expect("build default interpreter");
    let err = disabled
        .run_source("import lvtestplugin\n")
        .expect_err("plugins are opt-in for embedders");
    assert!(err.message().contains("module 'lvtestplugin' not found"), "{}", err.message());

    // Explicit opt-in with a relative search dir resolved against the project root.
    let out = CaptureWriter::default();
    let mut enabled = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .build()
        .expect("build plugin-enabled interpreter");
    enabled
        .run_source(
            "import lvtestplugin\n\
             from lvtestplugin import add\n\
             print(lvtestplugin.VERSION)\n\
             print(add(2, 3))\n\
             print(lvtestplugin.greet())\n\
             print(lvtestplugin.greet(\"Ada\"))\n\
             print(lvtestplugin.sum_list([1, 2, 3]))\n\
             print(lvtestplugin.make_pair(7))\n",
        )
        .expect("run with plugin");
    assert_eq!(
        out.text(),
        "1.2.3\n5\nhello, world\nhello, Ada\n6\n{\"key\": 7}\n"
    );
}

#[test]
fn embedder_plugin_errors_panics_callbacks_and_type_checks() {
    let project = TempProject::new("errors");
    install_fixture(&project, "lvtestplugin");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .build()
        .expect("build interpreter");
    interp
        .run_source(
            "import lvtestplugin\n\
             try { lvtestplugin.fail() } catch e { print(e.kind + \"|\" + e.message) }\n\
             try { lvtestplugin.add(\"x\", 2) } catch e { print(e.kind + \"|\" + e.message) }\n\
             try { lvtestplugin.add(1) } catch e { print(e.kind + \"|\" + e.message) }\n\
             try { lvtestplugin.panic_export() } catch e { print(e.kind + \"|\" + e.message) }\n\
             f = function(x) { return x * 10 }\n\
             print(lvtestplugin.call_with_script(f, 4))\n\
             bad = function() { return 1 / 0 }\n\
             try { lvtestplugin.call_with_script(bad) } catch e { print(e.kind + \"|\" + e.message) }\n",
        )
        .expect("run error script");
    assert_eq!(
        out.text(),
        "value|plugin failure\n\
         type|expected integer, got string\n\
         arity|add() expects 2 argument(s), got 1\n\
         host|native plugin panicked\n\
         40\n\
         zero_division|division by zero\n"
    );
}

#[test]
fn embedder_plugin_named_exports_accept_keyword_arguments() {
    let project = TempProject::new("pluginkw");
    install_fixture(&project, "lvtestplugin");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .build()
        .expect("build interpreter");
    interp
        .run_source(
            r#"
import lvtestplugin
from lvtestplugin import add
print(lvtestplugin.add(a = 2, b = 3))
print(add(4, b = 5))
print(lvtestplugin.greet(name = "Ada"))
print(lvtestplugin.greet())
print(lvtestplugin.probe(a = 1, c = 3))
print(lvtestplugin.probe(a = 1))
print(await lvtestplugin.async_double(x = 21))
f = lvtestplugin.add
print(f(b = 10, a = 1))
seen = []
try { lvtestplugin.add(1, b = 2, a = 3) } catch e { seen = seen + [e.kind + "|" + e.message] }
try { lvtestplugin.add(1, z = 2) } catch e { seen = seen + [e.kind + "|" + e.message] }
try { lvtestplugin.add(a = 1) } catch e { seen = seen + [e.kind + "|" + e.message] }
try { lvtestplugin.probe(b = 2) } catch e { seen = seen + [e.kind + "|" + e.message] }
print(seen)
"#,
        )
        .expect("run keyword plugin script");
    assert_eq!(
        out.text(),
        "5\n9\nhello, Ada\nhello, world\n[\"int\", \"none\", \"int\"]\n[\"int\"]\n42\n11\n[\"arity|native function lvtestplugin.add() got multiple values for argument 'a'\", \"arity|native function lvtestplugin.add() got an unexpected keyword argument 'z'\", \"arity|native function lvtestplugin.add() missing required argument(s): 'b'\", \"arity|native function lvtestplugin.probe() missing required argument(s): 'a'\"]\n"
    );
}

#[test]
fn embedder_source_module_shadows_plugin_of_same_name() {
    let project = TempProject::new("shadow");
    install_fixture(&project, "lvtestplugin");
    project.write("lvtestplugin.lv", "x = 99\n");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .build()
        .expect("build interpreter");
    interp
        .run_source("import lvtestplugin\nprint(lvtestplugin.x)\n")
        .expect("source mapping wins over plugin search");
    assert_eq!(out.text(), "99\n");
}

#[test]
fn embedder_disabled_plugin_never_probes_corrupt_library_without_import() {
    let project = TempProject::new("lazy");
    project.write(
        &format!("src/{}", library_filename("lvtestplugin")),
        "not a real library",
    );
    project.write("main.lv", "print(7)\n");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .build()
        .expect("build interpreter");
    // No import of lvtestplugin: the corrupt candidate is never opened.
    interp.run_file(project.dir.join("main.lv")).expect("run script without plugin import");
    assert_eq!(out.text(), "7\n");
}

#[test]
fn embedder_plugin_functions_and_imports_transfer_to_child_isolates() {
    let project = TempProject::new("isolate");
    install_fixture(&project, "lvtestplugin");
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .enable_bundled_module("std.isolate")
        .thread_safe_stdio(Box::new(levitas::ProcessStdio::new()))
        .build()
        .expect("build isolate-enabled interpreter");
    interp
        .run_source(
            "import lvtestplugin\n\
             from lvtestplugin import add\n\
             from std.isolate import spawn\n\
             async function by_import(x) { return [add(x, 1), lvtestplugin.VERSION] }\n\
             async function by_value(f, x) { return f(x, 2) }\n\
             async function by_kwargs(f, x) { return f(b = x, a = 1) }\n\
             r1 = await spawn(by_import, 41)\n\
             r2 = await spawn(by_value, add, 40)\n\
             r3 = await spawn(by_kwargs, add, 40)\n",
        )
        .expect("run isolates with plugin");
    let r1 = interp.get_global("r1").expect("r1 bound");
    let r2 = interp.get_global("r2").expect("r2 bound");
    let r3 = interp.get_global("r3").expect("r3 bound");
    assert_eq!(r1.repr(), "[42, \"1.2.3\"]");
    assert_eq!(r2.repr(), "42");
    assert_eq!(r3.repr(), "41");
}

#[test]
fn embedder_plugin_async_host_types_and_context_bridge() {
    let project = TempProject::new("full");
    install_fixture(&project, "lvtestplugin");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .build()
        .expect("build interpreter");
    interp
        .run_source(
            "import lvtestplugin\n\
             print(await lvtestplugin.async_double(21))\n\
             print(await lvtestplugin.async_later(41))\n\
             handler = function(x) { return x + 1 }\n\
             print(await lvtestplugin.async_invoke_later(handler, 40))\n\
             c = lvtestplugin.new_counter(5)\n\
             print(type(c), c, c.get(), c.value)\n\
             print(c.add(3), c.get(), c.value, await c.later())\n\
             print(lvtestplugin.host_ref_counter(c))\n\
             try { lvtestplugin.host_ref_counter(lvtestplugin.make_tag(\"x\")) } catch e { print(e.kind + \"|\" + e.message) }\n\
             seq = lvtestplugin.make_seq([1, 2, 3])\n\
             vals = []\n\
             for x in seq { vals.append(x) }\n\
             print(vals)\n\
             seq.close()\n\
             try { seq.next() } catch e { print(e.kind + \"|\" + e.message) }\n\
             s = lvtestplugin.make_shared_counter(10)\n\
             print(s, s.add(5), s.get())\n\
             t = lvtestplugin.make_tag(\"abc\")\n\
             print(t, t.text())\n\
             p1 = lvtestplugin.make_point(1, 2)\n\
             p2 = lvtestplugin.make_point(1, 2)\n\
             m = {}\n\
             m[p1] = \"point\"\n\
             print(p1 == p2, p1 != p2, m[p2])\n\
             h = lvtestplugin.make_callback_holder(function(x) { return x + 1 })\n\
             print(h.invoke(41))\n\
             cell = lvtestplugin.make_cell(10)\n\
             print(lvtestplugin.cell_add(cell, 5), cell)\n\
             print(await lvtestplugin.yield_now())\n\
             async function worker(x) { await lvtestplugin.yield_now(); return x + 1 }\n\
             print(await lvtestplugin.spawn_worker(worker, 41))\n\
             async function scoped(x) { return x * 2 }\n\
             print(await lvtestplugin.make_scope(scoped, 21))\n\
             print(await lvtestplugin.make_shield(scoped, 21))\n\
             ch = lvtestplugin.make_channel(1)\n\
             await ch.send(9)\n\
             print(await ch.receive())\n\
             print(await lvtestplugin.yield_now())\n",
        )
        .expect("run full plugin feature script");
    assert_eq!(
        out.text(),
        "42\n\
         42\n\
         42\n\
         host counter(5) 5 5\n\
         8 8 8 9\n\
         8\n\
         type|expected host value of type 'counter', got host\n\
         [1, 2, 3]\n\
         host|host value of type 'seq' is closed\n\
         shared_counter(15) 15 15\n\
         tag(abc) abc\n\
         true false point\n\
         42\n\
         15 <cell>\n\
         none\n\
         42\n\
         42\n\
         42\n\
         RecvResult { done: false, value: 9 }\n\
         none\n"
    );
}

#[test]
fn embedder_plugin_read_line_bridge() {
    let project = TempProject::new("readline");
    install_fixture(&project, "lvtestplugin");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .output(out.clone())
        .input(std::io::Cursor::new(b"hello line\n"))
        .build()
        .expect("build interpreter");
    interp
        .run_source("import lvtestplugin\nprint(lvtestplugin.read_input())\n")
        .expect("run read_line script");
    assert_eq!(out.text(), "hello line\n\n");
}

#[test]
fn embedder_plugin_isolate_shared_and_transfer_values() {
    let project = TempProject::new("isolate-values");
    install_fixture(&project, "lvtestplugin");
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("src")
        .enable_bundled_module("std.isolate")
        .thread_safe_stdio(Box::new(levitas::ProcessStdio::new()))
        .build()
        .expect("build isolate interpreter");
    interp
        .run_source(
            "import lvtestplugin\n\
             from std.isolate import spawn\n\
             s = lvtestplugin.make_shared_counter(10)\n\
             async function child_shared(v) { v.add(5); return v.get() }\n\
             shared_result = await spawn(child_shared, s)\n\
             shared_after = s.get()\n\
             t = lvtestplugin.make_tag(\"payload\")\n\
             async function child_tag(v) { return v.text() }\n\
             transferred_result = await spawn(child_tag, t)\n\
             async function child_async(x) { return await lvtestplugin.async_later(x) }\n\
             async_result = await spawn(child_async, 41)\n\
             async function local_child(v) { return v.get() }\n\
             local_kind = \"none\"\n\
             try { await spawn(local_child, lvtestplugin.new_counter(1)) } catch e { local_kind = e.kind + \"|\" + e.message }\n\
             async function iso_worker(x) { return x + 2 }\n\
             iso_task = lvtestplugin.make_isolate(iso_worker, 40)\n\
             iso_result = await iso_task\n",
        )
        .expect("run isolate plugin script");
    assert_eq!(interp.get_global("shared_result").expect("shared_result").repr(), "15");
    assert_eq!(interp.get_global("shared_after").expect("shared_after").repr(), "15");
    assert_eq!(interp.get_global("transferred_result").expect("transferred_result").repr(), "\"payload\"");
    assert_eq!(interp.get_global("async_result").expect("async_result").repr(), "42");
    assert_eq!(interp.get_global("iso_result").expect("iso_result").repr(), "42");
    let local_err = interp.get_global("local_kind").expect("local_kind").repr();
    assert!(local_err.contains("cannot transfer host value"), "{}", local_err);
}
