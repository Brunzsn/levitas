use super::*;


// ---- tests --------------------------------------------------------------------

#[test]
fn basic_spawn_returns_transferred_result() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function add(a, b) { return a + b }
async function main() {
    t = spawn(add, 20, 22)
    kind = type(t)
    return [kind, await t, await spawn(add, 1, 2)]
}
await main()
"#,
    );
    assert_eq!(v, "[\"task\", 42, 3]");
}


#[test]
fn spawn_native_and_builtin_callables_and_async_adoption() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.isostate import add1
async function af(x) { return x + 1 }
function wrap(x) { return af(x) }
async function main() {
    return [await spawn(add1, 41), await spawn(af, 41), await spawn(wrap, 41), await spawn(length, [1, 2, 3])]
}
await main()
"#,
    );
    assert_eq!(v, "[42, 42, 42, 3]");
}


#[test]
fn child_cell_and_heap_mutations_are_isolated() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.cell import cell
function cell_work(c, v) { c.set(c.get() + v); return c.get() }
function list_work(xs) { xs.append(99); return xs }
async function main() {
    c = cell(10)
    xs = [1, 2]
    a = await spawn(cell_work, c, 5)
    b = await spawn(list_work, xs)
    return [a, c.get(), b, xs]
}
await main()
"#,
    );
    // Cell copies are independent; list args copy by value.
    assert_eq!(v, "[15, 10, [1, 2, 99], [1, 2]]");
}


#[test]
fn result_transfer_preserves_cell_aliasing_and_cycles() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.cell import cell
function make_pair() {
    c = cell(0)
    return [c, c]
}
function make_cycle() {
    c = cell(none)
    c.set([c])
    return c
}
async function main() {
    p = await spawn(make_pair)
    same = p[0] == p[1]
    p[0].set(9)
    cyc = await spawn(make_cycle)
    is_cycle = cyc.get()[0] == cyc
    return [same, p[1].get(), is_cycle]
}
await main()
"#,
    );
    assert_eq!(v, "[true, 9, true]");
}


#[test]
fn shared_and_transfer_host_policies_across_isolates() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_shared_counter, make_transfer_counter
function shared_work(c) { c.inc(); c.inc(); return c.get() }
function transfer_work(c) { c.inc(); return c.get() }
async function main() {
    s = make_shared_counter(10)
    a = await spawn(shared_work, s)
    b = s.get()
    t = make_transfer_counter(5)
    d = await spawn(transfer_work, t)
    e = t.get()
    return [a, b, d, e]
}
await main()
"#,
    );
    // Shared: same resource (12 seen in parent). Transfer: independent
    // local handle in the child (parent source still 5).
    assert_eq!(v, "[12, 12, 6, 5]");
}


#[test]
fn channel_handles_transfer_as_same_shared_channel() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_channel
function echo(x) { return x }
async function main() {
    ch = make_channel()
    r = await spawn(echo, ch)
    return [r == ch, type(r)]
}
await main()
"#,
    );
    assert_eq!(v, "[true, \"channel\"]");
}


/// Handoff race: a channel created in the child and
/// returned as the spawn result ΓÇö with no parent wrapper existing
/// before completion ΓÇö must survive the child interpreter's Drop
/// sweep (which runs before the parent materializes the result):
/// the result snapshot's registered internal edge blocks the sweep,
/// the parent converts it to its one external reference, and the
/// channel stays operable after the child is gone.
#[test]
fn spawn_snapshot_channel_protected_from_parent_sweep_until_child_adopts() {
    let _serial = serial_lock();
    let gate = Arc::new(GateState { open: Mutex::new(false), cv: Condvar::new() });
    *SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(gate.clone());
    let mut interp = repl_interp();
    interp.register_native_module(gate_module()).expect("gate module");
    interp.set_isolate_spawner(Some(Arc::new(GatedSpawner { gate })));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.channel import channel
from std.task import yield_now
from myapp.gate import release
async function worker(ch) {
    await ch.send(42)
    return "ok"
}
async function main() {
    tmp = channel(1)
    t = spawn(worker, tmp)
    tmp = none
    for i in range(15) { x = channel(0) }
    await yield_now()
    release()
    out = []
    try { out.append(await t) } catch e { out.append([e.kind, e.message]) }
    return out
}
await main()
"#,
    );
    *SPAWN_GATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    assert_eq!(v, r#"["ok"]"#);
}


#[test]
fn child_created_channel_survives_result_handoff() {
    let _serial = serial_lock();
    clear_created_channels();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_channel
function make() { return make_channel() }
held = await spawn(make)
type(held)
"#,
    );
    assert_eq!(v, "\"channel\"");
    let shared = created_channel_at(0);
    assert!(!shared.is_swept(), "child Drop sweep took the result channel");
    assert_eq!(shared.internal_ref_count(), 0, "internal edge converted exactly once");
    assert_eq!(shared.external_ref_count(), 1, "only the parent wrapper charge remains");

    // Still operable after child exit (buffered capacity 1).
    let snap = TransferSnapshot::from_value(&Value::int(7)).expect("snap");
    assert!(matches!(shared.try_send(snap, false), Ok(levitas_core::TrySend::Committed)));
    match shared.try_receive(false).expect("receive") {
        TryReceive::Received(snapshot) => {
            assert_eq!(snapshot.materialize_default().expect("mat"), Value::int(7));
        }
        _ => panic!("expected buffered message"),
    }

    // Releasing the parent wrapper releases the last charge and sweeps.
    let stmts = parse("held = none\n");
    interp.run_repl(&stmts).expect("release held");
    // Evict the completed spawn task runtime (its cached outcome is
    // the last holder of the parent wrapper), then collect.
    interp.live_task_count();
    let report = interp.collect_channel_graph();
    assert_eq!(report.channels_swept, 1);
    assert_eq!(shared.external_ref_count(), 0);
    assert!(shared.is_swept());
}


#[test]
fn parallel_isolates_synchronize_through_shared_counter() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // Each worker increments, then blocks until both have incremented.
    // Serial execution would deadlock into the bounded wait timeout.
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_shared_counter
function worker(c) { c.inc(); c.wait_until(2); return c.get() }
async function main() {
    c = make_shared_counter(0)
    a = spawn(worker, c)
    b = spawn(worker, c)
    return [await a, await b, c.get()]
}
await main()
"#,
    );
    assert_eq!(v, "[2, 2, 2]");
}


#[test]
fn nested_isolate_spawn_inside_child() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function inner(x) { return x * 2 }
async function outer(x) {
    t = spawn(inner, x)
    return await t
}
async function main() { return await spawn(outer, 21) }
await main()
"#,
    );
    assert_eq!(v, "42");
}


#[test]
fn counting_spawner_intercepts_successful_spawn() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let calls = Arc::new(AtomicUsize::new(0));
    interp.set_isolate_spawner(Some(Arc::new(CountingSpawner { calls: calls.clone() })));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function f() { return 3 }
async function main() { return await spawn(f) }
await main()
"#,
    );
    assert_eq!(v, "3");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}


#[test]
fn module_env_transfer_fresh_native_no_top_level_rerun() {
    let _serial = serial_lock();
    let boots_before = BOOT_CALLS.load(Ordering::SeqCst);
    let (_project, interp) = run_project(
        "module-transfer",
        &[
            ("leaf.lv", LEAF),
            (
                "main.lv",
                "\
import leaf\n\
from std.isolate import spawn\n\
async function main() {\n\
    parent_info = [leaf.info()[0], leaf.info()[1]]\n\
    info = await spawn(leaf.info)\n\
    a = await spawn(leaf.set_g, 555)\n\
    b = await spawn(leaf.cell_set, 777)\n\
    return [parent_info, info, leaf.g, leaf.cellbox.get()]\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    let boots_after = BOOT_CALLS.load(Ordering::SeqCst);
    assert_eq!(boots_after, boots_before + 1, "leaf top-level ran once (parent only)");
    // [parent boots, parent instance], [child boots, child instance, child g,
    // child cell], parent g, parent cell. Child boots copied (no re-run),
    // child instance freshly initialized (parent + 1), child mutations of
    // leaf globals/cells do not leak back.
    let items = result.as_list().expect("result list");
    assert_eq!(items.len(), 4);
    let parent_info = items[0].as_list().expect("parent info");
    let child_info = items[1].as_list().expect("child info");
    assert_eq!(parent_info[0], child_info[0], "boots copied without re-running top-level");
    assert_eq!(
        child_info[1].as_i64().unwrap(),
        parent_info[1].as_i64().unwrap() + 1,
        "child native instance freshly initialized"
    );
    assert_eq!(child_info[2], Value::int(10));
    assert_eq!(child_info[3], Value::int(0));
    assert_eq!(items[2], Value::int(10), "parent leaf.g unchanged by child");
    assert_eq!(items[3], Value::int(0), "parent leaf cell unchanged by child");
}


#[test]
fn module_namespace_as_data_is_rejected() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "namespace-data",
        &[
            ("leaf.lv", "value = 1\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.isolate import spawn\n\
function ident(x) { return x }\n\
async function main() {\n\
    out = []\n\
    try { await spawn(ident, leaf) } catch e { out.append([e.kind, e.message]) }\n\
    return out\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    let items = result.as_list().expect("result list");
    let first = items[0].as_list().expect("error pair");
    assert_eq!(first[0], Value::str("value"));
    assert_eq!(first[1], Value::str("cannot transfer module namespace across isolate boundary"));
}


#[test]
fn child_inherits_thread_safe_stdio_and_script_args() {
    let _serial = serial_lock();
    struct CaptureStdio {
        out: Arc<Mutex<Vec<u8>>>,
    }
    impl levitas_core::host::ScriptStdio for CaptureStdio {
        fn read_line(&mut self, _buf: &mut String) -> Result<usize, std::io::Error> {
            Ok(0)
        }
        fn write(&mut self, text: &str) -> Result<(), std::io::Error> {
            use std::io::Write as _;
            self.out.lock().unwrap().write_all(text.as_bytes())
        }
        fn flush(&mut self) -> Result<(), std::io::Error> {
            Ok(())
        }
        fn write_stderr(&mut self, text: &str) -> Result<(), std::io::Error> {
            use std::io::Write;
            std::io::stderr().write_all(text.as_bytes())
        }
        fn flush_stderr(&mut self) -> Result<(), std::io::Error> {
            use std::io::Write;
            std::io::stderr().flush()
        }
    }
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut interp = repl_interp();
    interp.set_script_args(vec!["a".to_string(), "b".to_string()]);
    interp.set_stdio_send(Box::new(CaptureStdio { out: out.clone() }));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function say() { print("child"); return args() }
async function main() {
    print("parent")
    return await spawn(say)
}
await main()
"#,
    );
    assert_eq!(v, "[\"a\", \"b\"]", "child inherits script args");
    let text = String::from_utf8(out.lock().unwrap().clone()).expect("utf8 output");
    assert!(text.contains("parent"), "parent print captured: {:?}", text);
    assert!(text.contains("child"), "child print inherits stdio: {:?}", text);
}

#[test]
fn returned_record_and_enum_rebind_to_parent_type_identity() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
record Point { x, y }
enum Color { Red, Green }
function make_point() { return Point { x: 1, y: 2 } }
function make_color() { return Color.Red }
async function main() {
    p = await spawn(make_point)
    c = await spawn(make_color)
    return [p == Point { x: 1, y: 2 }, c == Color.Red]
}
await main()
"#,
    );
    assert_eq!(v, "[true, true]");
}

#[test]
fn isolate_child_enum_match_and_construction_plans_are_fresh_and_correct() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
enum Shape { Circle { radius }, Rect { width, height }, Empty }
function area(s) {
    return match s {
        Shape.Circle { radius } => radius * radius
        Shape.Rect { width, height } => width * height
        Shape.Empty => 0
    }
}
function child_work(n) {
    s = 0
    i = 0
    while i < n {
        s += area(Shape.Circle { radius: i })
        s += area(Shape.Rect { width: i, height: 2 })
        s += area(Shape.Empty)
        i += 1
    }
    return s
}
function make_rect() { return Shape.Rect { width: 3, height: 4 } }
async function main() {
    child = await spawn(child_work, 5)
    local = child_work(5)
    val = await spawn(make_rect)
    return [child, local, child == local, area(val)]
}
await main()
"#,
    );
    assert_eq!(v, "[50, 50, true, 12]");
}

#[test]
fn returned_many_record_and_enum_types_rebind_to_parent_identities() {
    let _serial = serial_lock();
    // Structural scaling: 128 distinct record types and
    // 128 distinct enum types (256 total) cross the isolate boundary
    // in one result. Record/enum equality is allocation identity
    // (Rc::ptr_eq on the type), so whole-list equality against
    // parent-constructed values proves every type rebound to its
    // parent allocation through the hash-keyed registry. No timing
    // assertion (flaky); a quadratic registry build and per-node linear
    // resolver scans would each perform 256*256 key/variant comparisons
    // at this size.
    let mut interp = repl_interp();
    let mut decls = String::new();
    let mut values = String::new();
    for i in 0..128 {
        decls.push_str(&format!("record R{i} {{ x, y }}\n"));
        decls.push_str(&format!("enum E{i} {{ A, B {{ x }} }}\n"));
        if i > 0 {
            values.push_str(", ");
        }
        values.push_str(&format!("R{i} {{ x: {i}, y: {i} }}"));
        values.push_str(", ");
        if i % 2 == 0 {
            values.push_str(&format!("E{i}.A"));
        } else {
            values.push_str(&format!("E{i}.B {{ x: {i} }}"));
        }
    }
    let src = format!(
        "from std.isolate import spawn\n{decls}function make_all() {{ return [{values}] }}\nasync function main() {{\n    got = await spawn(make_all)\n    exp = make_all()\n    return [got == exp, got[0].x, got[2].x]\n}}\nawait main()\n"
    );
    let v = eval_repr(&mut interp, &src);
    assert_eq!(v, "[true, 0, 1]");
}

#[test]
fn returned_enum_same_variants_different_names_stay_distinct() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
enum E1 { A, B { x } }
enum E2 { A, B { x } }
function make1() { return E1.B { x: 1 } }
function make2() { return E2.B { x: 1 } }
async function main() {
    r1 = await spawn(make1)
    r2 = await spawn(make2)
    return [r1 == E1.B { x: 1 }, r2 == E2.B { x: 1 }, r1 == r2]
}
await main()
"#,
    );
    assert_eq!(v, "[true, true, false]");
}

#[test]
fn returned_enum_same_name_different_variants_stay_distinct() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "enum-same-name",
        &[
            ("c.lv", "enum Kind { A }\nfunction make() { return Kind.A }\n"),
            (
                "d.lv",
                "enum Kind { A, B }\nfunction make() { return Kind.B }\n",
            ),
            (
                "main.lv",
                "import c\nimport d\nfrom std.isolate import spawn\nasync function main() {\n    rc = await spawn(c.make)\n    rd = await spawn(d.make)\n    return [rc == c.Kind.A, rd == d.Kind.B, rc == d.Kind.A]\n}\nresult = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[true, true, false]");
}

#[test]
fn distinct_same_shape_record_declarations_keep_distinct_destination_identities() {
    let _serial = serial_lock();
    // Modules a and b each declare a distinct record Point { x, y }
    // allocation with identical name/fields; declaration identity includes
    // the defining module, so values from b rebind to b's declaration and
    // stay distinct from a's.
    let (_project, interp) = run_project(
        "duplicate-point",
        &[
            (
                "a.lv",
                "record Point { x, y }\nPointAlias = Point\nfunction make() { return Point { x: 1, y: 2 } }\n",
            ),
            (
                "b.lv",
                "record Point { x, y }\nfunction make() { return Point { x: 1, y: 2 } }\n",
            ),
            (
                "main.lv",
                "import a\nimport b\nfrom std.isolate import spawn\nasync function main() {\n    from_a = await spawn(a.make)\n    from_b = await spawn(b.make)\n    direct = a.Point { x: 1, y: 2 }\n    return [from_a == direct, from_b == direct, from_b == b.Point { x: 1, y: 2 }, from_a == from_b]\n}\nresult = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[true, false, true, false]");
}

#[test]
fn user_record_and_enum_identity_and_same_shape_declarations_survive_isolates() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
record A { x }
record B { x }
enum E1 { V { x }, U }
enum E2 { V { x }, U }
function make_a() { return A { x: 1 } }
function make_b() { return B { x: 1 } }
function make_e1() { return E1.V { x: 2 } }
function make_e2() { return E2.V { x: 2 } }
async function main() {
    ra = await spawn(make_a)
    rb = await spawn(make_b)
    re1 = await spawn(make_e1)
    re2 = await spawn(make_e2)
    return [ra == A { x: 1 }, ra is A, ra is B, rb == B { x: 1 }, rb is B, rb is A, ra == rb, re1 == E1.V { x: 2 }, re1 is E1, re1 is E2, re2 == E2.V { x: 2 }, re1 == re2]
}
await main()
"#,
    );
    assert_eq!(
        v,
        "[true, true, false, true, true, false, false, true, true, false, true, false]"
    );
}

#[test]
fn spawn_returned_function_rebinds_to_parent_module() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // Child creates a closure over a copied module global; the returned
    // function must execute in the parent against the parent's global.
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
base = 100
function make_adder(v) { return function(x) { return x + v + base } }
async function main() {
    adder = await spawn(make_adder, 5)
    return adder(37)
}
await main()
"#,
    );
    assert_eq!(v, "142");
}

#[test]
fn spawn_returned_named_function_is_parent_binding() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // A named module function returned from a child isolate resolves
    // through the parent's module environment: the returned handle
    // is identical to the parent's own binding and reads the
    // parent's globals (same transfer semantics as channel sends).
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
base = 100
function addbase(x) { return x + base }
function maker() { return addbase }
async function main() {
    f = await spawn(maker)
    return [f == addbase, f(37)]
}
await main()
"#,
    );
    assert_eq!(v, "[true, 137]");
}


#[test]
fn function_sent_over_channel_from_child_rebinds_before_completion() {
    let _serial = serial_lock();
    // Predicted module aliases recorded at spawn time must map the
    // child's module ids back to the parent's source modules; the two
    // directions share one key space without overwriting each other,
    // so a closure defined in the entry module rebinds to the right
    // module even when the parent calls it before the completion event
    // lands.
    let (_project, interp) = run_project(
        "chanfn-child",
        &[
            ("leaf.lv", "base = 1000\nfunction leaf_base() { return base }\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.isolate import spawn\n\
from std.channel import channel\n\
from myapp.iso import make_shared_counter\n\
base = 7\n\
ch = channel(1)\n\
gate = make_shared_counter(0)\n\
async function sender() {\n\
    await ch.send(function(x) { return x + base + leaf.base })\n\
    gate.wait_until(1)\n\
    return none\n\
}\n\
async function main() {\n\
    t = spawn(sender)\n\
    r = await ch.receive()\n\
    got = (r.value)(5)\n\
    gate.set(1)\n\
    await t\n\
    return [got, base, leaf.base]\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[1012, 7, 1000]");
}


#[test]
fn function_sent_over_channel_to_child_rebinds_parent_modules() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "chanfn-parent",
        &[
            ("leaf.lv", "base = 1000\nfunction leaf_base() { return base }\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.channel import channel\n\
from std.isolate import spawn\n\
base = 7\n\
async function child(ch) {\n\
    r = await ch.receive()\n\
    return (r.value)(5)\n\
}\n\
async function main() {\n\
    ch = channel(1)\n\
    await ch.send(function(x) { return x + base + leaf.base })\n\
    return await spawn(child, ch)\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "1012");
}


#[test]
fn module_global_snapshot_is_taken_at_spawn_time() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "snapshot-timing",
        &[
            ("leaf.lv", "g = 10\nfunction read_g() { return g }\nfunction set_g(v) { g = v }\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.isolate import spawn\n\
from myapp.iso import make_shared_counter\n\
gate = make_shared_counter(0)\n\
async function gated() {\n\
    gate.wait_until(1)\n\
    return leaf.read_g()\n\
}\n\
function set_leaf(v) { leaf.set_g(v) }\n\
async function main() {\n\
    t = spawn(gated)\n\
    set_leaf(999)\n\
    gate.set(1)\n\
    return await t\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    // The child copied leaf.g at spawn time; the parent's later
    // top-level write (999) is not visible to it, and the parent
    // keeps its own updated value.
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "10");
}


#[test]
fn namespace_as_data_in_module_global_and_capture_rejected() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "ns-global-capture",
        &[
            ("leaf.lv", "value = 1\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.isolate import spawn\n\
holder = leaf\n\
function get_holder() { return holder }\n\
function make_capture() { return function() { return holder } }\n\
async function main() {\n\
    out = []\n\
    try { await spawn(get_holder) } catch e { out.append([e.kind, e.message]) }\n\
    try { await spawn(make_capture()) } catch e { out.append([e.kind, e.message]) }\n\
    return out\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    let items = result.as_list().expect("result list");
    assert_eq!(items.len(), 2);
    for item in &items {
        let pair = item.as_list().expect("error pair");
        assert_eq!(pair[0], Value::str("value"));
        assert_eq!(
            pair[1],
            Value::str("cannot transfer module namespace across isolate boundary")
        );
    }
}


#[test]
fn namespace_in_channel_message_rejected() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "ns-channel",
        &[
            ("leaf.lv", "value = 1\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.channel import channel\n\
async function main() {\n\
    ch = channel(1)\n\
    out = []\n\
    try { await ch.send(leaf) } catch e { out.append([e.kind, e.message]) }\n\
    try { await ch.send([leaf]) } catch e { out.append([e.kind, e.message]) }\n\
    return out\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(
        result.repr(),
        "[[\"value\", \"cannot transfer module namespace across isolate boundary\"], [\"value\", \"cannot transfer module namespace across isolate boundary\"]]"
    );
}


#[test]
fn shared_host_callback_stays_origin_bound_across_isolates() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_callback_holder
function child(h) { return h.invoke() }
async function main() {
    h = make_callback_holder()
    h.store(() => 5)
    parent = h.invoke()
    child_out = ""
    try {
        r = await spawn(child, h)
        child_out = "ok:" + string(r)
    } catch e {
        child_out = e.kind + ":" + e.message
    }
    return [parent, child_out]
}
await main()
"#,
    );
    assert_eq!(v, "[5, \"host:callback belongs to a different interpreter\"]");
}


#[test]
fn shared_host_identity_equality_and_map_key_across_isolates() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_shared_counter
function work(a, b) {
    m = {a: "A"}
    return [a == b, m.get(b), a]
}
async function main() {
    s = make_shared_counter(3)
    r = await spawn(work, s, s)
    return [r[0], r[1], r[2] == s, type(r[2])]
}
await main()
"#,
    );
    assert_eq!(v, "[true, \"A\", true, \"host\"]");
}


#[test]
fn shared_host_async_method_runs_in_child_isolate() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_shared_counter
async function work(s) {
    s.inc()
    return await s.fetch_now()
}
async function main() {
    s = make_shared_counter(10)
    got = await spawn(work, s)
    return [got, s.get()]
}
await main()
"#,
    );
    assert_eq!(v, "[11, 11]");
}


#[test]
fn spawn_async_native_callable() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import async_inc
async function main() { return await spawn(async_inc, 41) }
await main()
"#,
    );
    assert_eq!(v, "42");
}


#[test]
fn native_cell_constant_is_fresh_per_child() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    interp.register_native_module(cell_consts_module()).expect("cell consts");
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.cellconsts import box
function read_box() { return box.get() }
function bump_box() { box.set(99); return box.get() }
async function main() {
    out = []
    out.append(await spawn(bump_box))
    out.append(box.get())
    out.append(await spawn(read_box))
    return out
}
await main()
"#,
    );
    // Each child materializes its own copy of the declared cell
    // constant: the child's write is visible inside that child
    // only, and the next child (and the parent) still see 5.
    assert_eq!(v, "[99, 5, 5]");
}


static CHANNEL_CONST_CREATED: Mutex<Vec<Arc<ChannelShared>>> = Mutex::new(Vec::new());

fn channel_consts_module() -> NativeModule {
    let bare = Arc::new(ChannelShared::new_with_capacity(24_001, 1));
    let nested = Arc::new(ChannelShared::new_with_capacity(24_002, 1));
    {
        let mut created = CHANNEL_CONST_CREATED
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        created.clear();
        created.push(bare.clone());
        created.push(nested.clone());
    }
    NativeModule::new("myapp.chanconsts")
        .constant("bare", Value::channel_with_shared(bare))
        .constant(
            "nested",
            Value::list(vec![Value::channel_with_shared(nested)]),
        )
}

/// Regression (#240): a native constant holding a channel is
/// re-materialized in the child as a fresh wrapper sharing the parent
/// core. That fresh wrapper was never charged by a producer, so the
/// child must adopt it (deeply, covering channels nested in constant
/// containers) instead of merely noting it uncharged: otherwise child
/// teardown releases the parent's creation reference and the shared
/// graph sweeps a channel the live parent still holds.
#[test]
fn native_channel_constants_are_charged_in_child_and_keep_parent_charge() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    interp
        .register_native_module(channel_consts_module())
        .expect("channel consts");
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.chanconsts import bare, nested
async function child_work() {
    r = await bare.receive()
    return [r.value, type(nested[0])]
}
async function main() {
    await bare.send(7)
    child = await spawn(child_work)
    await bare.send(8)
    r = await bare.receive()
    return [child, r.value]
}
await main()
"#,
    );
    assert_eq!(v, "[[7, \"channel\"], 8]");
    let (bare, nested) = {
        let created = CHANNEL_CONST_CREATED
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (created[0].clone(), created[1].clone())
    };
    assert_eq!(
        bare.external_ref_count(),
        1,
        "child teardown must not release the parent's bare constant charge"
    );
    assert_eq!(
        nested.external_ref_count(),
        1,
        "child teardown must not release the parent's nested constant charge"
    );
    assert!(!bare.is_swept(), "live parent bare constant channel was swept");
    assert!(!nested.is_swept(), "live parent nested constant channel was swept");

    drop(interp);
    assert_eq!(
        bare.external_ref_count(),
        0,
        "parent teardown released its bare constant charge exactly once"
    );
    assert_eq!(
        nested.external_ref_count(),
        0,
        "parent teardown released its nested constant charge exactly once"
    );
    assert!(bare.is_swept());
    assert!(nested.is_swept());
}

#[test]
fn native_local_constant_fails_spawn_atomically_before_thread_creation() {
    let _serial = serial_lock();
    // `good` lives in its own module that does not import the bad
    // constants module, so its spawn is reachable-only and succeeds.
    let project = TempProject::new("badconsts-atomic");
    project.write("good.lv", "function seven() { return 7 }\n");
    project.write(
        "main.lv",
        "\
import good\n\
from std.isolate import spawn\n\
from myapp.badconsts import thing, box\n\
function read_thing() { return thing.get() }\n\
function read_box() { return box.get() }\n\
async function main() {\n\
    out = []\n\
    try { await spawn(read_thing) } catch e { out.append([e.kind, e.message]) }\n\
    try { await spawn(read_box) } catch e { out.append([e.kind, e.message]) }\n\
    out.append(await spawn(good.seven))\n\
    return out\n\
}\n\
result = await main()\n",
    );
    let mut interp = repl_interp();
    interp.register_native_module(bad_consts_module()).expect("bad consts");
    let calls = Arc::new(AtomicUsize::new(0));
    interp.set_isolate_spawner(Some(Arc::new(CountingSpawner { calls: calls.clone() })));
    interp.set_project_root(project.dir.clone());
    interp.run_entry_file(&project.entry()).expect("entry should run");
    let v = interp.get_global("result").expect("result global").repr();
    // A declared Local constant of a referenced native module
    // cannot be snapshot for the child descriptor: the spawn fails
    // atomically at prepare time with the exact transfer error and
    // the spawner is never consulted for those attempts.
    assert_eq!(
        v,
        "[[\"value\", \"cannot transfer host value across isolate boundary\"], [\"value\", \"cannot transfer host value across isolate boundary\"], 7]"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "only the good spawn created a thread");
}


#[test]
fn grandchild_native_instance_freshly_initialized() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.isostate import instance
async function inner() { return instance }
async function outer() {
    child_inst = instance
    grand = await spawn(inner)
    return [child_inst, grand]
}
async function main() {
    parent_inst = instance
    r = await spawn(outer)
    return [parent_inst, r[0], r[1]]
}
await main()
"#,
    );
    let items: Vec<i64> = v
        .trim_matches(|c| c == '[' || c == ']')
        .split(", ")
        .map(|p| p.parse().expect("instance numbers"))
        .collect();
    assert_eq!(items.len(), 3);
    assert_eq!(items[1], items[0] + 1, "child native instance freshly initialized");
    assert_eq!(items[2], items[0] + 2, "grandchild native instance freshly initialized");
}


#[test]
fn cross_module_cell_aliasing_inside_child() {
    let _serial = serial_lock();
    // Note: bare assignment inside a function writes a local
    // (SPEC 6.4), so cross-module mutation is observed through the
    // copied cell: set via leaf functions through mid's namespace
    // import, read back through the same copied leaf environment.
    let (_project, interp) = run_project(
        "cross-cell",
        &[
            (
                "leaf.lv",
                "from std.cell import cell\nbox = cell(0)\nfunction set_box(v) { box.set(v) }\nfunction get_box() { return box.get() }\n",
            ),
            (
                "mid.lv",
                "import leaf\nfunction work(v) { leaf.set_box(v); return leaf.get_box() }\nfunction read() { return leaf.get_box() }\n",
            ),
            (
                "main.lv",
                "\
import leaf\n\
import mid\n\
from std.isolate import spawn\n\
async function main() {\n\
    r = await spawn(mid.work, 77)\n\
    parent_after = leaf.get_box()\n\
    leaf.set_box(5)\n\
    r2 = await spawn(mid.read)\n\
    return [r, parent_after, r2, leaf.get_box()]\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[77, 0, 5, 5]");
}


#[test]
fn prelude_record_type_tests_and_equality_survive_channels_and_child_isolates() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.channel import channel
from std.isolate import spawn
function check_pair(x) -> bool { return x is Pair }
function own_pair() -> bool {
    p = Pair { first: 1, second: 2 }
    return p is Pair
}
async function main() {
    p = Pair { first: 1, second: 2 }
    ch = channel(1)
    await ch.send(p)
    r = await ch.receive()
    q = r.value
    a = q is Pair
    b = p == q
    c = await spawn(check_pair, p)
    d = await spawn(own_pair)
    return [a, b, c, d]
}
await main()
"#,
    );
    assert_eq!(v, "[true, true, true, true]");
}


#[test]
fn channel_transfer_repeated_receives_of_unseen_declaration_share_identity() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "later-decl",
        &[
            (
                "child.lv",
                "async function recv_eq(ch) {\n p1 = await ch.receive(); a = p1.value\n p2 = await ch.receive(); b = p2.value\n p3 = await ch.receive(); c = p3.value\n return [a == b, b == c, a.x, b.x, c.x]\n}\n",
            ),
            (
                "main.lv",
                "from std.channel import channel\nfrom std.isolate import spawn\nimport child\nrecord Later { x }\nasync function main() {\n ch = channel(4)\n t = spawn(child.recv_eq, ch)\n await ch.send(Later { x: 1 })\n await ch.send(Later { x: 1 })\n await ch.send(Later { x: 1 })\n return await t\n}\nresult = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[true, true, 1, 1, 1]");
}
