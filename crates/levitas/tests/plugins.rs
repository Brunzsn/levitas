#![forbid(unsafe_code)]

//! Integration tests for dynamic native plugin loading through the embedding
//! API (SPEC 10.8).

mod common;

use common::{CaptureWriter, TempProject};
use std::path::PathBuf;
use levitas::{Interpreter, Value};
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
             function main() -> none {\n\
                 v = lvtestplugin.VERSION\n\
                 if v is string { print(v) }\n\
                 a = add(2, 3)\n\
                 if a is int { print(a) }\n\
                 g = lvtestplugin.greet()\n\
                 if g is string { print(g) }\n\
                 g2 = lvtestplugin.greet(\"Ada\")\n\
                 if g2 is string { print(g2) }\n\
                 s = lvtestplugin.sum_list([1, 2, 3])\n\
                 if s is int { print(s) }\n\
                 p = lvtestplugin.make_pair(7)\n\
                 if p is map<string, int> { print(p) }\n\
             }\n\
             main()\n",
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
             function main() -> none {\n\
                 try { lvtestplugin.fail() } catch e { print(e.kind + \"|\" + e.message) }\n\
                 try { lvtestplugin.add(\"x\", 2) } catch e { print(e.kind + \"|\" + e.message) }\n\
                 try { lvtestplugin.panic_export() } catch e { print(e.kind + \"|\" + e.message) }\n\
                 f = function(x: int) -> int { return x * 10 }\n\
                 r = lvtestplugin.call_with_script(f, 4)\n\
                 if r is int { print(r) }\n\
                 bad = function() -> float { return 1 / 0 }\n\
                 try { lvtestplugin.call_with_script(bad) } catch e { print(e.kind + \"|\" + e.message) }\n\
             }\n\
             main()\n",
        )
        .expect("run error script");
    assert_eq!(
        out.text(),
        "value|plugin failure\n\
         type|expected integer, got string\n\
         host|native plugin panicked\n\
         40\n\
         zero_division|division by zero\n"
    );

    // Arity/keyword errors against plugin metadata are compile-gate rejections.
    let before = out.text();
    let err = interp
        .run_source("import lvtestplugin\nfunction main() -> none { lvtestplugin.add(1) }\nmain()\n")
        .expect_err("arity must be rejected by compile gate");
    assert_eq!(err.kind(), "compile");
    assert!(err.message().contains("missing required argument"), "{}", err.message());
    assert_eq!(out.text(), before, "rejected compile must not execute");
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
async function main() -> none {
    a = lvtestplugin.add(a = 2, b = 3)
    if a is int { print(a) }
    b = add(4, b = 5)
    if b is int { print(b) }
    g = lvtestplugin.greet(name = "Ada")
    if g is string { print(g) }
    g2 = lvtestplugin.greet()
    if g2 is string { print(g2) }
    p = lvtestplugin.probe(a = 1, c = 3)
    if p is list<any> { print(p) }
    p2 = lvtestplugin.probe(a = 1)
    if p2 is list<any> { print(p2) }
    d = await lvtestplugin.async_double(x = 21)
    if d is int { print(d) }
    f = add
    k = f(b = 10, a = 1)
    if k is int { print(k) }
}
await main()
"#,
        )
        .expect("run keyword plugin script");
    assert_eq!(
        out.text(),
        "5\n9\nhello, Ada\nhello, world\n[\"int\", \"none\", \"int\"]\n[\"int\"]\n42\n11\n"
    );

    // Metadata arity/keyword violations are rejected by the compile gate.
    let before = out.text();
    let cases = [
        (
            "lvtestplugin.add(1, b = 2, a = 3)",
            "multiple values",
        ),
        (
            "lvtestplugin.add(1, z = 2)",
            "unexpected keyword",
        ),
        (
            "lvtestplugin.add(a = 1)",
            "missing required argument",
        ),
        (
            "lvtestplugin.probe(b = 2)",
            "missing required argument",
        ),
    ];
    for (call, needle) in cases {
        let source = format!(
            "import lvtestplugin\nfunction main() -> none {{ {} }}\nmain()\n",
            call
        );
        let err = interp.run_source(&source).expect_err("compile gate must reject");
        assert_eq!(err.kind(), "compile", "{}: {}", call, err.render());
        let rendered = err.render();
        assert!(rendered.contains(needle), "{}: {}", call, rendered);
        assert_eq!(out.text(), before, "rejected compile must not execute");
    }
}

#[test]
fn embedder_source_module_shadows_plugin_of_same_name() {
    let project = TempProject::new("shadow");
    install_fixture(&project, "lvtestplugin");
    project.write("lvtestplugin.lv", "x: int = 99\n");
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
             async function _by_import(x: int) -> int {\n\
                 r = add(x, 1)\n\
                 if r is int { return r }\n\
                 return 0\n\
             }\n\
             async function _by_kwargs(x: int) -> int {\n\
                 r = add(b = x, a = 1)\n\
                 if r is int { return r }\n\
                 return 0\n\
             }\n\
             async function _version_worker() -> string {\n\
                 v = lvtestplugin.VERSION\n\
                 if v is string { return v }\n\
                 return \"\"\n\
             }\n\
             async function _by_value_transfer() -> int {\n\
                 r = await spawn(add, 40, 2)\n\
                 if r is int { return r }\n\
                 return 0\n\
             }\n\
             r1: int = await spawn(_by_import, 41)\n\
             r2: int = await _by_value_transfer()\n\
             r3: int = await spawn(_by_kwargs, 40)\n\
             r4: string = await spawn(_version_worker)\n",
        )
        .expect("run isolates with plugin");
    let r1 = interp.get_global("r1").expect("r1 bound");
    let r2 = interp.get_global("r2").expect("r2 bound");
    let r3 = interp.get_global("r3").expect("r3 bound");
    let r4 = interp.get_global("r4").expect("r4 bound");
    assert_eq!(r1.repr(), "42");
    assert_eq!(r2.repr(), "42", "plugin function value transfers to child isolate");
    assert_eq!(r3.repr(), "41");
    assert_eq!(r4.repr(), "\"1.2.3\"", "plugin VERSION constant available in child isolate");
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
            r#"import lvtestplugin
async function _scoped(x: int) -> int { return x * 2 }
async function _worker(x: int) -> int {
    y = lvtestplugin.yield_now()
    if y is task<none> { await y }
    return x + 1
}
async function main() -> none {
    a = await lvtestplugin.async_double(21)
    if a is int { print(a) }
    b = await lvtestplugin.async_later(41)
    if b is int { print(b) }
    handler = function(x: int) -> int { return x + 1 }
    iv = await lvtestplugin.async_invoke_later(handler, 40)
    if iv is int { print(iv) }
    c = lvtestplugin.new_counter(5)
    if c is lvtestplugin.counter {
        t0 = type(c)
        g0 = c.get()
        v0 = c.value
        if g0 is int {
            if v0 is int { print(t0, c, g0, v0) }
        }
        x = c.add(3)
        g1 = c.get()
        v1 = c.value
        l = await c.later()
        if x is int {
            if g1 is int {
                if v1 is int {
                    if l is int { print(x, g1, v1, l) }
                }
            }
        }
        hr = lvtestplugin.host_ref_counter(c)
        if hr is int { print(hr) }
    }
    tag0 = lvtestplugin.make_tag("x")
    try { lvtestplugin.host_ref_counter(tag0) } catch e { print(e.kind + "|" + e.message) }
    seq = lvtestplugin.make_seq([1, 2, 3])
    vals: list<int> = []
    if seq is lvtestplugin.seq {
        for item in seq {
            if item is int { vals.append(item) }
        }
        print(vals)
        seq.close()
        try { seq.next() } catch e { print(e.kind + "|" + e.message) }
    }
    s = lvtestplugin.make_shared_counter(10)
    if s is lvtestplugin.shared_counter {
        sr = s.add(5)
        sg = s.get()
        if sr is int {
            if sg is int { print(s, sr, sg) }
        }
    }
    t = lvtestplugin.make_tag("abc")
    if t is lvtestplugin.tag {
        tt = t.text()
        if tt is string { print(t, tt) }
    }
    p1 = lvtestplugin.make_point(1, 2)
    p2 = lvtestplugin.make_point(1, 2)
    if p1 is lvtestplugin.point {
        if p2 is lvtestplugin.point {
            m: map<lvtestplugin.point, string> = {}
            m[p1] = "point"
            mv = m[p2]
            if mv is string {
                print(p1 == p2, p1 != p2, mv)
            }
        }
    }
    h = lvtestplugin.make_callback_holder(function(x: int) -> int { return x + 1 })
    if h is lvtestplugin.callback_holder {
        hi = h.invoke(41)
        if hi is int { print(hi) }
    }
    cell = lvtestplugin.make_cell_int(10)
    if cell is cell<int> {
        ca = lvtestplugin.cell_add(cell, 5)
        if ca is int { print(ca, cell) }
    }
    y1 = lvtestplugin.yield_now()
    if y1 is task<none> {
        yr = await y1
        if yr is none { print(yr) }
    }
    sw = lvtestplugin.spawn_worker(_worker, 41)
    if sw is task<int> {
        sr2 = await sw
        if sr2 is int { print(sr2) }
    }
    sc = lvtestplugin.make_scope(_scoped, 21)
    if sc is task<int> {
        scr = await sc
        if scr is int { print(scr) }
    }
    sh = lvtestplugin.make_shield(_scoped, 21)
    if sh is task<int> {
        shr = await sh
        if shr is int { print(shr) }
    }
    ch = lvtestplugin.make_channel_int(1)
    if ch is channel<int> {
        await ch.send(9)
        recv = await ch.receive()
        print(recv)
    }
    y2 = lvtestplugin.yield_now()
    if y2 is task<none> {
        yr2 = await y2
        if yr2 is none { print(yr2) }
    }
}
await main()
"#,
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
        .run_source(
            "import lvtestplugin\nfunction main() -> none {\n    s = lvtestplugin.read_input()\n    if s is string { print(s) }\n}\nmain()\n",
        )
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
            r#"import lvtestplugin
from std.isolate import spawn
_s = lvtestplugin.make_shared_counter(10)
async function _child_shared(v: lvtestplugin.shared_counter) -> int {
    r = v.add(5)
    if r is int {
        g = v.get()
        if g is int { return g }
    }
    return 0
}
shared_result: int = 0
shared_after: int = 0
if _s is lvtestplugin.shared_counter {
    _sr = await spawn(_child_shared, _s)
    if _sr is int { shared_result = _sr }
    _g = _s.get()
    if _g is int { shared_after = _g }
}
_t = lvtestplugin.make_tag("payload")
async function _child_tag(v: lvtestplugin.tag) -> string {
    r = v.text()
    if r is string { return r }
    return ""
}
transferred_result: string = ""
if _t is lvtestplugin.tag {
    _tr = await spawn(_child_tag, _t)
    if _tr is string { transferred_result = _tr }
}
async function _child_async(x: int) -> int {
    r = await lvtestplugin.async_later(x)
    if r is int { return r }
    return 0
}
async_result: int = await spawn(_child_async, 41)
async function _local_child(v: lvtestplugin.counter) -> int {
    g = v.get()
    if g is int { return g }
    return 0
}
async function _local_transfer_error() -> string {
    c = lvtestplugin.new_counter(1)
    if c is lvtestplugin.counter {
        try {
            await spawn(_local_child, c)
        } catch e {
            return e.kind + "|" + e.message
        }
    }
    return "none"
}
local_kind: string = await _local_transfer_error()
async function _iso_worker(x: int) -> int { return x + 2 }
_iso_task = lvtestplugin.make_isolate(_iso_worker, 40)
iso_result: int = 0
if _iso_task is task<int> {
    _ir = await _iso_task
    iso_result = _ir
}
"#,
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

#[test]
fn embedder_plugin_transfer_payload_drop_panic_is_contained() {
    let project = TempProject::new("payload-drop-panic");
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
            r#"import lvtestplugin
from std.isolate import spawn
async function _child(v: lvtestplugin.boom_tag) -> string {
    r = v.text()
    if r is string { return r }
    return ""
}
async function _run() -> int {
    t = lvtestplugin.make_boom_tag("payload")
    r = await spawn(_child, t)
    if r is string {
        if r == "payload" {
            return lvtestplugin.boom_payload_drops()
        }
    }
    return -1
}
payload_drops: int = await _run()
"#,
        )
        .expect("transfer payload drop panic must be contained");
    assert_eq!(
        interp.get_global("payload_drops").expect("payload_drops").repr(),
        "1"
    );
}

#[test]
fn plugin_typed_async_tasks_verify_result_types_and_untyped_generic_tests_reject() {
    let project = TempProject::new("typed-task-results");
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
            r#"import lvtestplugin
function is_int_task<T>(x: T) -> bool { return x is task<int> }
function is_string_task<T>(x: T) -> bool { return x is task<string> }
async function main() -> none {
    t = lvtestplugin.typed_async_double(21)
    print(is_int_task(t), is_string_task(t))
    print(await t)
    c = lvtestplugin.new_typed_counter(1)
    if c is lvtestplugin.typed_counter {
        later = c.later()
        print(is_int_task(later), is_string_task(later))
        print(await later)
    }
}
await main()
"#,
        )
        .expect("run typed async task type-test script");
    assert_eq!(out.text(), "true false\n42\ntrue false\n2\n");

    for source in [
        "import lvtestplugin\nfunction main() -> none {\n    ch = lvtestplugin.make_channel(1)\n    if ch is channel<int> { print(1) }\n}\nmain()\n",
        "import lvtestplugin\nfunction main() -> none {\n    ch = lvtestplugin.make_channel(1)\n    if ch is channel<any> { print(1) }\n}\nmain()\n",
        "import lvtestplugin\nfunction main() -> none {\n    c = lvtestplugin.make_cell(1)\n    if c is cell<int> { print(1) }\n}\nmain()\n",
        "import lvtestplugin\nfunction main() -> none {\n    c = lvtestplugin.make_cell(1)\n    if c is cell<any> { print(1) }\n}\nmain()\n",
    ] {
        let err = interp
            .run_source(source)
            .expect_err("untyped shared-handle generic argument test must be rejected");
        assert_eq!(err.kind(), "compile");
        assert!(
            err.message().contains("cannot verify runtime type test"),
            "{}",
            err.message()
        );
    }
}

#[test]
fn public_check_apis_use_plugin_policy_and_search_dirs() {
    let project = TempProject::new("check-plugin-api");
    let dest = project.dir.join("plugins").join(library_filename("lvtestplugin"));
    std::fs::create_dir_all(dest.parent().expect("plugins dir")).expect("create plugins");
    std::fs::copy(
        fixture_library().expect("build lvtestplugin fixture"),
        &dest,
    )
    .expect("copy plugin");

    let disabled = Interpreter::builder()
        .project_root(&project.dir)
        .build()
        .expect("build disabled");
    let denied = disabled.check_source(
        "import lvtestplugin\nfunction main() -> none {\n    x = lvtestplugin.add(1, 2)\n}\n",
    );
    assert!(denied.has_errors(), "dynamic plugins are disabled by default");
    assert!(
        denied
            .diagnostics
            .iter()
            .any(|d| d.message.contains("lvtestplugin") || d.message.contains("module")),
        "{:?}",
        denied.diagnostics
    );

    let enabled = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("plugins")
        .build()
        .expect("build enabled");
    let ok = enabled.check_source(
        "import lvtestplugin\nfunction main() -> none {\n    x = lvtestplugin.add(1, 2)\n}\n",
    );
    assert!(!ok.has_errors(), "{:?}", ok.diagnostics);
}

#[test]
fn embedder_custom_plugin_dirs_work_for_run_source_file_load_module_and_check() {
    let project = TempProject::new("custom-dir");
    let dest = project.dir.join("plugins").join(library_filename("lvtestplugin"));
    std::fs::create_dir_all(dest.parent().expect("plugins dir")).expect("create plugins");
    std::fs::copy(fixture_library().expect("build fixture"), &dest).expect("copy plugin");
    project.write(
        "main.lv",
        "import lvtestplugin\nfunction main() -> none {\n    x = lvtestplugin.add(20, 22)\n    if x is int { print(x) }\n}\nmain()\n",
    );
    let main = project.path("main.lv");
    let out = CaptureWriter::default();
    let mut interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("plugins")
        .output(out.clone())
        .build()
        .expect("build custom dir interpreter");

    let checked = interp.check_file(&main);
    assert!(!checked.has_errors(), "{:?}", checked.diagnostics);
    let compiled = interp
        .compile_file(&main)
        .expect("compile_file with plugin import");
    assert!(
        compiled
            .compiled_modules()
            .iter()
            .any(|m| m.dotted == "main" && !m.protos.is_empty()),
        "{:?}",
        compiled
            .compiled_modules()
            .iter()
            .map(|m| &m.dotted)
            .collect::<Vec<_>>()
    );
    interp.run_file(&main).expect("run_file custom plugin dir");
    assert_eq!(out.text(), "42\n");

    interp
        .run_source(
            "import lvtestplugin\nfunction main() -> none {\n    x = lvtestplugin.add(1, 2)\n    if x is int { print(x) }\n}\nmain()\n",
        )
        .expect("run_source custom plugin dir");
    assert_eq!(out.text(), "42\n3\n");

    let ns = interp.load_module("lvtestplugin").expect("load_module custom plugin dir");
    let add = interp.get_module_export(&ns, "add").expect("add export");
    assert_eq!(
        interp.call_function(&add, &[Value::int(2), Value::int(3)]).expect("call plugin add"),
        Value::int(5)
    );
}

#[test]
fn embedder_plugin_search_precedence_missing_paths_and_no_probe() {
    let temp_root = std::env::temp_dir();
    let mirror_entries = || -> std::collections::HashSet<PathBuf> {
        std::fs::read_dir(&temp_root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("levitas-check-mirror-"))
            })
            .collect()
    };
    let before_mirrors = mirror_entries();

    // First existing directory wins even when its library is invalid.
    let project = TempProject::new("precedence-first-wins");
    let a = project.dir.join("plugins_a");
    let b = project.dir.join("plugins_b");
    std::fs::create_dir_all(&a).expect("dir a");
    std::fs::create_dir_all(&b).expect("dir b");
    let bad = a.join(library_filename("lvtestplugin"));
    std::fs::write(&bad, "definitely not a library").expect("write bad lib");
    std::fs::copy(
        fixture_library().expect("build fixture"),
        b.join(library_filename("lvtestplugin")),
    )
    .expect("copy valid lib");
    let interp = Interpreter::builder()
        .project_root(&project.dir)
        .plugin_search_dir("plugins_a")
        .plugin_search_dir("plugins_b")
        .build()
        .expect("build precedence interpreter");
    // No import: corrupt candidate is never probed.
    let clean = interp.check_source("function main() -> none { print(7) }\nmain()\n");
    assert!(!clean.has_errors(), "{:?}", clean.diagnostics);
    let rejected = interp.check_source("import lvtestplugin\n");
    assert!(rejected.has_errors());
    let rendered = rejected
        .diagnostics
        .iter()
        .map(|d| d.render_with_notes())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("cannot load native module 'lvtestplugin'"), "{rendered}");
    assert!(
        rendered.contains(&bad.display().to_string()),
        "first directory real path must appear: {rendered}"
    );

    // Reversing the order succeeds (valid first directory wins).
    let project2 = TempProject::new("precedence-second-order");
    let a2 = project2.dir.join("plugins_a");
    let b2 = project2.dir.join("plugins_b");
    std::fs::create_dir_all(&a2).expect("dir a2");
    std::fs::create_dir_all(&b2).expect("dir b2");
    std::fs::copy(
        fixture_library().expect("build fixture"),
        a2.join(library_filename("lvtestplugin")),
    )
    .expect("copy valid lib first");
    std::fs::write(b2.join(library_filename("lvtestplugin")), "not a library").expect("write bad");
    let interp2 = Interpreter::builder()
        .project_root(&project2.dir)
        .plugin_search_dir("plugins_a")
        .plugin_search_dir("plugins_b")
        .build()
        .expect("build precedence interpreter 2");
    let ok = interp2.check_source("import lvtestplugin\n");
    assert!(!ok.has_errors(), "{:?}", ok.diagnostics);

    // Missing plugin diagnostics list real configured candidate paths.
    let project3 = TempProject::new("missing-plugin-paths");
    let interp3 = Interpreter::builder()
        .project_root(&project3.dir)
        .plugin_search_dir("missing_a")
        .plugin_search_dir("missing_b")
        .build()
        .expect("build missing interpreter");
    let missing = interp3.check_source("import lvtestplugin\n");
    assert!(missing.has_errors());
    let missing_text = missing
        .diagnostics
        .iter()
        .map(|d| d.render_with_notes())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        missing_text.contains(
            &project3
                .dir
                .join("missing_a")
                .join(library_filename("lvtestplugin"))
                .display()
                .to_string()
        ),
        "{missing_text}"
    );
    assert!(
        missing_text.contains(
            &project3
                .dir
                .join("missing_b")
                .join(library_filename("lvtestplugin"))
                .display()
                .to_string()
        ),
        "{missing_text}"
    );
    assert!(!missing_text.contains("levitas-check-mirror"), "{missing_text}");

    assert_eq!(
        mirror_entries(),
        before_mirrors,
        "plugin checking must not create temporary mirror directories"
    );
}

#[test]
fn embedder_plugin_typed_exports_and_host_types_are_checked() {
    let project = TempProject::new("typedplugin");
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
async function main() -> none {
    a = lvtestplugin.typed_add(2, 3)
    print(a + 1)
    print(lvtestplugin.TYPED_VERSION + "!")
    c = lvtestplugin.new_typed_counter(5)
    if c is lvtestplugin.typed_counter {
        g = c.get() + c.value
        x = c.add(2) + 1
        l = await c.later()
        print(g, x, l + 1)
    }
    s = lvtestplugin.make_typed_seq([1, 2, 3])
    total = 0
    for item in s {
        total = total + item
    }
    print(total)
    d = await lvtestplugin.typed_async_double(21)
    print(d + 1)
    f = function(x: int) -> int { return x * 2 }
    print(lvtestplugin.typed_call(f, 21) + 1)
}
await main()
"#,
        )
        .expect("run typed plugin script");
    assert_eq!(out.text(), "6\n2.0!\n10 8 9\n6\n43\n43\n");

    // Typed metadata rejects mismatches at the compile gate; untyped legacy
    // exports keep the any boundary and still require narrowing.
    let before = out.text();
    let cases = [
        "import lvtestplugin\nfunction main() -> none { lvtestplugin.typed_add(\"x\", 2) }\nmain()\n",
        "import lvtestplugin\nfunction main() -> none { print(lvtestplugin.TYPED_VERSION + 1) }\nmain()\n",
        "import lvtestplugin\nfunction main() -> none {\n    c = lvtestplugin.new_typed_counter(1)\n    c.add(\"x\")\n}\nmain()\n",
        "import lvtestplugin\nfunction main() -> none { print(lvtestplugin.VERSION + \"!\") }\nmain()\n",
        "import lvtestplugin\nfunction main() -> none {\n    f = function(x: string) -> int { return 0 }\n    lvtestplugin.typed_call(f, 1)\n}\nmain()\n",
    ];
    for source in cases {
        let err = interp.run_source(source).expect_err("compile gate must reject");
        assert_eq!(err.kind(), "compile", "{}", err.render());
        assert_eq!(out.text(), before, "rejected compile must not execute");
    }
}
