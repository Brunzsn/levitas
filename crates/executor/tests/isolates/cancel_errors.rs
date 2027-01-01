use super::*;


#[test]
fn spawn_noncallable_exact_type_error() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
async function main() {
    out = []
    for bad in [42, "x", none, [1]] {
        try { spawn(bad) } catch e { out.append([e.kind, e.message]) }
    }
    try { spawn(function(a) { return a }, a=1) } catch e { out.append([e.kind, e.message]) }
    return out
}
await main()
"#,
    );
    assert_eq!(
        v,
        "[[\"type\", \"std.isolate.spawn() first argument must be callable, got int\"], [\"type\", \"std.isolate.spawn() first argument must be callable, got string\"], [\"type\", \"std.isolate.spawn() first argument must be callable, got none\"], [\"type\", \"std.isolate.spawn() first argument must be callable, got list\"], [\"arity\", \"native function std.isolate.spawn() does not accept keyword arguments\"]]"
    );
}


#[test]
fn child_errors_propagate_kind_and_message() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function boom() { throw "bang" }
function divz() { return 1 / 0 }
async function main() {
    out = []
    try { await spawn(boom) } catch e { out.append([e.kind, e.message]) }
    try { await spawn(divz) } catch e { out.append([e.kind, e.message]) }
    return out
}
await main()
"#,
    );
    assert_eq!(v, "[[\"user\", \"bang\"], [\"zero_division\", \"division by zero\"]]");
}


#[test]
fn nontransferable_failures_are_atomic() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_local_counter, make_failing_transfer, make_transfer_counter
function ident(x) { return x }
async function atask() { return 1 }
async function main() {
    out = []
    local = make_local_counter(3)
    try { await spawn(ident, local) } catch e { out.append([e.kind, e.message]) }
    t = atask()
    try { await spawn(ident, t) } catch e { out.append([e.kind, e.message]) }
    failing = make_failing_transfer()
    try { await spawn(ident, failing) } catch e { out.append([e.kind, e.message]) }
    // No isolate/task leaked from the failures: a good spawn still works.
    good = make_transfer_counter(5)
    out.append(await spawn(ident, good.get()))
    return out
}
await main()
"#,
    );
    assert_eq!(
        v,
        "[[\"value\", \"cannot transfer host value across isolate boundary\"], [\"value\", \"cannot transfer task across isolate boundary\"], [\"value\", \"transfer boom\"], 5]"
    );
}


/// Deterministic simulation of the handoff ordering (child Drop
/// strictly before parent adoption): snapshot edges registered by
/// the child keep the channel unswept at external zero; parent
/// conversion charges exactly one external (no adopt double-charge).
#[test]
fn result_snapshot_edges_survive_child_drop_until_conversion() {
    let _serial = serial_lock();
    clear_created_channels();
    let graph = Arc::new(ChannelGraph::new());
    let mut parent = Interpreter::new();
    parent.set_channel_graph(graph.clone());
    let mut child = repl_interp();
    child.set_channel_graph(graph.clone());
    let stmts = parse("from myapp.iso import make_channel\nch = make_channel()\n");
    child.run_repl(&stmts).expect("child creates channel");
    let shared = created_channel_at(0);
    assert_eq!(shared.external_ref_count(), 1, "child creation charge");
    let child_value = child.get_global("ch").expect("child ch");
    let snapshot = TransferSnapshot::from_value(&child_value).expect("result snapshot");
    register_snapshot_internal_edges(&snapshot);
    assert_eq!(shared.internal_ref_count(), 1);
    drop(child_value);
    drop(child);
    assert_eq!(shared.external_ref_count(), 0, "child charge released at drop");
    assert_eq!(shared.internal_ref_count(), 1, "handoff edge still registered");
    assert!(!shared.is_swept(), "guarded sweep must refuse snapshot-held channel");

    let value = snapshot.materialize_default().expect("parent materializes");
    materialize_snapshot_internal_edges(&snapshot);
    parent.note_channel_value(&value);
    assert_eq!(shared.internal_ref_count(), 0);
    assert_eq!(shared.external_ref_count(), 1, "converted exactly once, no double charge");
    assert!(!shared.is_swept());

    drop(value);
    let report = parent.collect_channel_graph();
    assert_eq!(report.channels_swept, 1);
    assert!(shared.is_swept());
}


/// Stale/dropped result path: releasing the registered edges (as
/// `process_external_events` does for stale events and the queue
/// Drop does for unprocessed completions) makes the channel
/// ordinarily sweepable ΓÇö no leaked internal count.
#[test]
fn dropped_result_snapshot_releases_internal_edges() {
    let _serial = serial_lock();
    clear_created_channels();
    let graph = Arc::new(ChannelGraph::new());
    let mut parent = Interpreter::new();
    parent.set_channel_graph(graph.clone());
    let mut child = repl_interp();
    child.set_channel_graph(graph.clone());
    let stmts = parse("from myapp.iso import make_channel\nch = make_channel()\n");
    child.run_repl(&stmts).expect("child creates channel");
    let shared = created_channel_at(0);
    let child_value = child.get_global("ch").expect("child ch");
    let snapshot = TransferSnapshot::from_value(&child_value).expect("result snapshot");
    register_snapshot_internal_edges(&snapshot);
    drop(child_value);
    drop(child);
    assert!(!shared.is_swept());
    assert_eq!(shared.internal_ref_count(), 1);

    release_snapshot_internal_edges(&snapshot);
    drop(snapshot);
    assert_eq!(shared.internal_ref_count(), 0, "stale release balances registration");
    let report = parent.collect_channel_graph();
    assert_eq!(report.channels_swept, 1);
    assert_eq!(shared.external_ref_count(), 0);
    assert!(shared.is_swept());
}


#[test]
fn result_local_host_value_fails_transfer_back() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_local_counter
function make_local() { return make_local_counter(1) }
async function main() {
    out = []
    try { await spawn(make_local) } catch e { out.append([e.kind, e.message]) }
    return out
}
await main()
"#,
    );
    assert_eq!(v, "[[\"value\", \"cannot transfer host value across isolate boundary\"]]");
}


#[test]
fn spawner_failure_is_atomic_and_hook_counts() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let calls = Arc::new(AtomicUsize::new(0));
    interp.set_isolate_spawner(Some(Arc::new(FailSpawner { calls: calls.clone() })));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function f() { return 7 }
async function main() {
    out = []
    try { await spawn(f) } catch e { out.append([e.kind, e.message]) }
    return out
}
await main()
"#,
    );
    assert_eq!(v, "[[\"host\", \"failed to create isolate thread\"]]");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "spawner consulted exactly once");
    // Clearing the intercept restores the default spawner.
    interp.set_isolate_spawner(None);
    let v = eval_repr(
        &mut interp,
        r#"
async function main2() { return await spawn(f) }
await main2()
"#,
    );
    assert_eq!(v, "7");
}


#[test]
fn cancel_child_cpu_loop_at_safepoint_and_thread_joined() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel
from myapp.iso import make_shared_counter
function looper(c) {
    c.inc()
    while true { c.inc() }
}
async function main() {
    c = make_shared_counter(0)
    t = spawn(looper, c)
    c.wait_until(1)
    cancel(t)
    out = []
    try { await t } catch e { out.append([e.kind, e.message]) }
    stopped = c.get()
    spin = 0
    while spin < 1000 { spin = spin + 1 }
    return [out, stopped, c.get() == stopped]
}
await main()
"#,
    );
    // The second element is only a progress count; equality with the
    // final read proves the child thread was joined before the parent
    // task completed (counter stays fixed).
    let parsed: Vec<levitas_core::Value> = Vec::new();
    let _ = parsed;
    assert!(v.starts_with("[[[\"cancelled\", \"task cancelled\"]], "), "got {}", v);
    assert!(v.ends_with(", true]"), "child counter must be stable after join: {}", v);
}


#[test]
fn external_cancel_applies_at_await_before_starting_target() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // The child is mid-slice (blocked in a sync native call) when the
    // parent requests cancellation. After the native call returns, the
    // child reaches an await in the same slice; the already-requested
    // external cancellation must be applied there and raise before
    // inner() is started (SPEC 6.7 cancellation point).
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel
from myapp.iso import make_shared_counter
async function inner(log) { log.inc(); return 1 }
async function child(stage, gate, log) {
    stage.inc()
    gate.wait_until(1)
    t = inner(log)
    try { await t } catch e { return [e.kind, e.message] }
    return "not-cancelled"
}
async function main() {
    stage = make_shared_counter(0)
    gate = make_shared_counter(0)
    log = make_shared_counter(0)
    t = spawn(child, stage, gate, log)
    stage.wait_until(1)
    cancel(t)
    gate.set(1)
    out = []
    try { out.append(await t) } catch e { out.append([e.kind, e.message]) }
    return [out, log.get()]
}
await main()
"#,
    );
    assert_eq!(v, "[[[\"cancelled\", \"task cancelled\"]], 0]");
}


#[test]
fn external_cancel_applies_at_channel_send_before_commit() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel
from std.channel import channel
from myapp.iso import make_shared_counter
async function child(stage, gate, ch) {
    stage.inc()
    gate.wait_until(1)
    t = ch.send(7)
    try { await t } catch e { return [e.kind, e.message] }
    return "sent"
}
async function main() {
    stage = make_shared_counter(0)
    gate = make_shared_counter(0)
    ch = channel(1)
    t = spawn(child, stage, gate, ch)
    stage.wait_until(1)
    cancel(t)
    gate.set(1)
    out = []
    try { out.append(await t) } catch e { out.append([e.kind, e.message]) }
    ch.close()
    pair = await ch.receive()
    return [out, pair]
}
await main()
"#,
    );
    assert_eq!(v, "[[[\"cancelled\", \"task cancelled\"]], RecvResult { done: true, value: none }]");
}


#[test]
fn shielded_child_cleanup_completes_despite_cancel() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel, shield
from myapp.iso import make_shared_counter
function cleanup(stage, release) {
    stage.inc()
    spin = 0
    while release.get() == 0 { spin = spin + 1 }
    stage.inc()
    return none
}
async function child_main(stage, release) {
    await shield(cleanup, stage, release)
    return stage.get()
}
async function main() {
    stage = make_shared_counter(0)
    release = make_shared_counter(0)
    t = spawn(child_main, stage, release)
    stage.wait_until(1)
    cancel(t)
    release.set(1)
    out = []
    try { await t } catch e { out.append([e.kind, e.message]) }
    return [out, stage.get()]
}
await main()
"#,
    );
    // Shielded cleanup ran to completion (stage == 2) even though the
    // unshielded child root was cancelled.
    assert_eq!(v, "[[[\"cancelled\", \"task cancelled\"]], 2]");
}


#[test]
fn cancelling_a_waiter_of_isolate_task() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel, spawn as task_spawn
from myapp.iso import make_shared_counter
function looper(c) {
    c.inc()
    while true { c.inc() }
}
async function waiter(t) { return await t }
async function main() {
    c = make_shared_counter(0)
    t = spawn(looper, c)
    w = task_spawn(waiter(t))
    c.wait_until(1)
    cancel(w)
    out = []
    try { await w } catch e { out.append([e.kind, e.message]) }
    cancel(t)
    try { await t } catch e { out.append([e.kind, e.message]) }
    stopped = c.get()
    spin = 0
    while spin < 1000 { spin = spin + 1 }
    return [out, c.get() == stopped]
}
await main()
"#,
    );
    assert_eq!(
        v,
        "[[[\"cancelled\", \"task cancelled\"], [\"cancelled\", \"task cancelled\"]], true]"
    );
}


#[test]
fn abnormal_scope_close_cancels_isolate_child() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_shared_counter
function looper(c) {
    c.inc()
    while true { c.inc() }
}
async function owner(c) {
    t = spawn(looper, c)
    c.wait_until(1)
    throw "boom"
}
async function main() {
    c = make_shared_counter(0)
    out = []
    try { await owner(c) } catch e { out.append([e.kind, e.message]) }
    stopped = c.get()
    spin = 0
    while spin < 1000 { spin = spin + 1 }
    return [out, c.get() == stopped]
}
await main()
"#,
    );
    assert_eq!(v, "[[[\"user\", \"boom\"]], true]");
}


#[test]
fn unobserved_isolate_error_fails_owner_at_scope_close() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function boom() { throw "bang" }
async function owner() {
    t = spawn(boom)
    return "ok"
}
async function main() {
    out = []
    try { await owner() } catch e { out.append([e.kind, e.message]) }
    return out
}
await main()
"#,
    );
    assert_eq!(v, "[[\"user\", \"bang\"]]");
}


#[test]
fn repeated_spawn_stress_no_leaked_tasks() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function sq(x) { return x * x }
async function main() {
    total = 0
    i = 0
    while i < 30 {
        total = total + await spawn(sq, i)
        i = i + 1
    }
    return total
}
await main()
"#,
    );
    assert_eq!(v, "8555");
    assert_eq!(interp.live_task_count(), 0, "completed isolate tasks must be evictable");
}


#[test]
fn unrelated_module_with_local_does_not_block_spawn() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "unrelated",
        &[
            ("good.lv", "export_val = 7\nfunction f(x) { return x + export_val }\n"),
            (
                "bad.lv",
                "from myapp.iso import make_local_counter\nbad = make_local_counter(1)\nfunction get_bad() { return bad }\n",
            ),
            (
                "main.lv",
                "\
import good\n\
import bad\n\
from std.isolate import spawn\n\
async function main() {\n\
    out = []\n\
    try { await spawn(bad.get_bad) } catch e { out.append([e.kind, e.message]) }\n\
    out.append(await spawn(good.f, 35))\n\
    return out\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    let items = result.as_list().expect("result list");
    assert_eq!(items[0].as_list().unwrap()[0], Value::str("value"));
    assert_eq!(
        items[0].as_list().unwrap()[1],
        Value::str("cannot transfer host value across isolate boundary")
    );
    assert_eq!(items[1], Value::int(42), "unrelated bad module must not block good spawn");
}

#[test]
fn cancel_child_awaiting_gated_nested_isolate_no_lost_wake() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // B (child) root is suspended awaiting
    // nested isolate C, so B's scheduler blocks on its insertion
    // queue with an empty ready queue. Cancelling B from the parent
    // must wake B (even though the request can land between B's
    // cancellation check and its wait), B must cancel C, C's finally
    // must run, and both threads must join before the parent task
    // completes. The bounded wait turns a lost wake into a failed
    // assertion (gate released as cleanup) instead of a hang.
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel
from myapp.iso import make_shared_counter
function looper(stage, gate, stopped) {
    stage.inc()
    spin = 0
    try {
        while gate.get() == 0 { spin = spin + 1 }
    } finally {
        stopped.inc()
    }
}
async function outer(stage, gate, stopped) {
    t = spawn(looper, stage, gate, stopped)
    return await t
}
async function main() {
    stage = make_shared_counter(0)
    gate = make_shared_counter(0)
    stopped = make_shared_counter(0)
    tb = spawn(outer, stage, gate, stopped)
    stage.wait_until(1)
    cancel(tb)
    released = stopped.wait_until_timeout(1, 5000)
    if released == false { gate.set(1) }
    out = []
    try { await tb } catch e { out.append([e.kind, e.message]) }
    stopped_now = stopped.get()
    spin = 0
    while spin < 1000 { spin = spin + 1 }
    return [released, out, stopped_now, stopped.get() == stopped_now]
}
await main()
"#,
    );
    assert_eq!(v, "[true, [[\"cancelled\", \"task cancelled\"]], 1, true]");
}


#[test]
fn inherited_pending_at_spawn_cancels_child_without_running_body() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // A task with a pending cancellation request spawns an isolate:
    // the child root inherits the request and completes cancelled
    // at its first slice without running the callable body.
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel, yield_now
from std.cell import cell
from myapp.iso import make_shared_counter
function side_effect(c) { c.inc(); return 1 }
holder = cell(none)
async function victim(c) {
    cancel(holder.get())
    try { await yield_now() } catch e { caught = e.kind }
    holder.set(none)
    t = spawn(side_effect, c)
    out = []
    try { await t } catch e2 { out.append([e2.kind, e2.message]) }
    out.append(c.get())
    return out
}
async function main() {
    c = make_shared_counter(0)
    v = victim(c)
    holder.set(v)
    return await v
}
await main()
"#,
    );
    assert_eq!(v, "[[\"cancelled\", \"task cancelled\"], 0]");
}


#[test]
fn child_teardown_panic_after_completion_keeps_other_isolate_pending() {
    let _serial = serial_lock();
    // A module global holding a transferred host value is restored into
    // the child isolate. The child root completes and pushes its real
    // outcome; dropping the child interpreter then panics during
    // teardown. The containment fallback must not enqueue a second stale
    // error event (and even a stale event must not release another
    // pending isolate's slot), otherwise awaiting the still-running
    // second isolate below falsely reports "deadlock: no ready tasks"
    // instead of waiting for it.
    let (_project, interp) = run_project(
        "teardown-dup",
        &[
            (
                "teardown.lv",
                r#"
from myapp.iso import make_teardown_panicker
keeper = make_teardown_panicker()
function value() { return 17 }
"#,
            ),
            (
                "other.lv",
                r#"
from myapp.iso import make_shared_counter
function waiting() {
    gate = make_shared_counter(0)
    gate.wait_until_timeout(1, 400)
    return "still-pending"
}
"#,
            ),
            (
                "main.lv",
                r#"
import other
import teardown
from std.isolate import spawn
async function main() {
    pending_task = spawn(other.waiting)
    real = await spawn(teardown.value)
    pending = await pending_task
    return [real, pending]
}
result = await main()
"#,
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[17, \"still-pending\"]");
}


#[test]
fn child_panic_is_contained_as_host_error() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    // A panicking native function in the child must not hang the
    // parent on its insertion queue: the child thread contains the
    // unwind and delivers a catchable host error outcome.
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import panicker
function ok(x) { return x + 1 }
async function main() {
    out = []
    try { await spawn(panicker) } catch e { out.append([e.kind, e.message]) }
    out.append(await spawn(ok, 41))
    return out
}
await main()
"#,
    );
    assert_eq!(v, "[[\"host\", \"isolate panicked\"], 42]");
    assert_eq!(interp.live_task_count(), 0, "panicked child must not leak its parent task");
}


#[test]
fn cancel_child_waiting_on_channel_receive() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from std.task import cancel
from std.channel import channel
from myapp.iso import make_shared_counter
async function child(stage, ch, stopped) {
    stage.inc()
    try { await ch.receive() } finally { stopped.inc() }
    return "got"
}
async function main() {
    ch = channel(1)
    stage = make_shared_counter(0)
    stopped = make_shared_counter(0)
    t = spawn(child, stage, ch, stopped)
    stage.wait_until(1)
    cancel(t)
    released = stopped.wait_until_timeout(1, 5000)
    if released == false { await ch.send("x") }
    out = []
    try { await t } catch e { out.append([e.kind, e.message]) }
    return [released, out, stopped.get()]
}
await main()
"#,
    );
    // The child's finally ran promptly on external cancellation,
    // without a message ever being sent.
    assert_eq!(v, "[true, [[\"cancelled\", \"task cancelled\"]], 1]");
}


#[test]
fn transfer_restore_failure_fails_spawn_and_leaves_source_intact() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let calls = Arc::new(AtomicUsize::new(0));
    interp.set_isolate_spawner(Some(Arc::new(CountingSpawner { calls: calls.clone() })));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
from myapp.iso import make_restorefail_counter
function ident(x) { return x.get() }
async function main() {
    h = make_restorefail_counter(9)
    out = []
    t = none
    try { t = spawn(ident, h) } catch e { out.append([e.kind, e.message]) }
    return [out, t == none, h.get()]
}
await main()
"#,
    );
    assert_eq!(v, "[[[\"value\", \"restore boom\"]], true, 9]");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "restore failure must not create a thread");
}


#[test]
fn result_namespace_rejected_and_returned_task_adopted() {
    let _serial = serial_lock();
    let (_project, interp) = run_project(
        "result-ns-task",
        &[
            ("leaf.lv", "value = 1\n"),
            (
                "main.lv",
                "\
import leaf\n\
from std.isolate import spawn\n\
function get_ns() { return leaf }\n\
async function atask() { return 1 }\n\
function get_task() { return atask() }\n\
async function main() {\n\
    out = []\n\
    try { await spawn(get_ns) } catch e { out.append([e.kind, e.message]) }\n\
    out.append(await spawn(get_task))\n\
    return out\n\
}\n\
result = await main()\n",
            ),
        ],
    );
    let result = interp.get_global("result").expect("result global");
    assert_eq!(
        result.repr(),
        "[[\"value\", \"cannot transfer module namespace across isolate boundary\"], 1]"
    );
}


#[test]
fn root_uncaught_unobserved_isolate_error_is_reported() {
    let _serial = serial_lock();
    let project = TempProject::new("root-uncaught");
    project.write(
        "main.lv",
        "from std.isolate import spawn\nfunction boom() { throw \"rootbang\" }\nt = spawn(boom)\n",
    );
    let mut interp = repl_interp();
    interp.set_project_root(project.dir.clone());
    let err = interp.run_entry_file(&project.entry()).expect_err("root must fail");
    assert!(err.to_string().contains("rootbang"), "{}", err);
}


#[test]
fn nested_spawn_inherits_custom_spawner() {
    let _serial = serial_lock();
    let mut interp = repl_interp();
    let calls = Arc::new(AtomicUsize::new(0));
    interp.set_isolate_spawner(Some(Arc::new(CountingSpawner { calls: calls.clone() })));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function inner(x) { return x * 2 }
async function outer(x) { return await spawn(inner, x) }
async function main() { return await spawn(outer, 21) }
await main()
"#,
    );
    assert_eq!(v, "42");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "child config inherits the spawner intercept");
}


#[test]
fn child_spawn_rejects_non_send_stdio_atomically() {
    let _serial = serial_lock();
    struct RcStdio {
        out: Rc<RefCell<Vec<u8>>>,
    }
    impl levitas_core::host::ScriptStdio for RcStdio {
        fn read_line(&mut self, _buf: &mut String) -> Result<usize, std::io::Error> {
            Ok(0)
        }
        fn write(&mut self, text: &str) -> Result<(), std::io::Error> {
            use std::io::Write as _;
            self.out.borrow_mut().write_all(text.as_bytes())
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
    // Rc-based stdio is !Send and cannot cross to the child thread;
    // spawn must fail atomically instead of silently substituting
    // different handles (SPEC 10.7 child configuration inheritance).
    let captured = Rc::new(RefCell::new(Vec::new()));
    let mut interp = repl_interp();
    let calls = Arc::new(AtomicUsize::new(0));
    interp.set_stdio(Box::new(RcStdio { out: captured.clone() }));
    interp.set_isolate_spawner(Some(Arc::new(CountingSpawner { calls: calls.clone() })));
    let v = eval_repr(
        &mut interp,
        r#"
from std.isolate import spawn
function say() { print("child-out"); return 7 }
async function main() {
    print("parent-out")
    out = []
    t = none
    try { t = spawn(say) } catch e { out.append([e.kind, e.message]) }
    return [out, t == none]
}
await main()
"#,
    );
    assert_eq!(
        v,
        "[[[\"host\", \"standard I/O is not thread-safe and cannot be inherited by a child isolate\"]], true]"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "stdio failure must be atomic before thread creation");
    let text = String::from_utf8(captured.borrow().clone()).expect("utf8");
    assert!(text.contains("parent-out"), "parent stdio captured: {:?}", text);
    assert!(!text.contains("child-out"), "fallback must not print to process stdio: {:?}", text);
}
