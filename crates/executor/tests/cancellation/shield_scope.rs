use super::*;


#[test]
fn spawn_inherited_cancel_at_start_skips_defaults_and_body() {
    let v = run_task(&main_scaffold(
        r#"log = []
function mark(v) { log.append(v); return v }
async function child(a, d = mark("child-default")) { log.append("child-body"); return a }
async function parent() {
    h = holder.get()
    out = []
    cancel(h)
    t = child(1)
    spawn(t)
    try {
        r = await t
        out.append("got:" + string(r))
    } catch e {
        out.append(e.kind + ":" + e.message)
    }
    return out
}"#,
        r#"    p = parent()
    holder.set(p)
    r = await p
    return [r, log]"#,
    ));
    assert_eq!(v, "[[\"cancelled:task cancelled\"], []]");
}


#[test]
fn pending_before_close_loses_race_and_cancelled_descendants_do_not_fail_owners() {
    let v = run_task(&main_scaffold(
        r#"log = []
function mark(v) { log.append(v); return v }
async function grandchild(d = mark("g-default")) { log.append("g-body"); return 1 }
async function child() {
    log.append("c-start")
    g = grandchild()
    spawn(g)
    try { await yield_now(); log.append("c-after") } catch e { log.append("c-caught:" + e.kind) }
    return "c-val"
}
async function owner() {
    c = child()
    spawn(c)
    h = holder.get()
    cancel(h)
    try { await yield_now(); log.append("o-after") } catch e { log.append("o-caught:" + e.kind) }
    return "o-val"
}"#,
        r#"    o = owner()
    holder.set(o)
    r = await o
    return [r, log]"#,
    ));
    assert_eq!(
        v,
        "[\"o-val\", [\"o-caught:cancelled\", \"c-start\", \"c-caught:cancelled\"]]"
    );
}


#[test]
fn shield_masks_cancellation_and_discards_pending_at_completion() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function inner() {
    log.append("inner-start")
    y = await yield_now()
    log.append(string(y == none))
    log.append("inner-end")
    return 3
}
async function shielded_body() { return await inner() }"#,
        r#"    sh = shield(shielded_body)
    spawn(sh)
    await yield_now()
    cancel(sh)
    r = await sh
    return [r, log]"#,
    ));
    assert_eq!(v, "[3, [\"inner-start\", \"true\", \"inner-end\"]]");
}


#[test]
fn shield_spawned_by_pending_owner_runs() {
    let v = run_task(&main_scaffold(
        r#"log = []
function mark(v) { log.append(v); return v }
async function cleanup(d = mark("default")) { log.append("cleanup-body"); return 4 }
async function parent() {
    h = holder.get()
    out = []
    cancel(h)
    sh = shield(cleanup)
    spawn(sh)
    try {
        r = await sh
        out.append("got:" + string(r))
    } catch e {
        out.append("err:" + e.kind)
    }
    return out
}"#,
        r#"    p = parent()
    holder.set(p)
    r = await p
    return [r, log]"#,
    ));
    assert_eq!(v, "[[\"got:4\"], [\"default\", \"cleanup-body\"]]");
}


#[test]
fn shield_descendants_inherit_through_spawn() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function child() {
    log.append("child-start")
    await yield_now()
    log.append("child-end")
    return 2
}
async function body() {
    c = child()
    spawn(c)
    await yield_now()
    log.append("body-after-yield")
    return await c
}"#,
        r#"    sh = shield(body)
    spawn(sh)
    await yield_now()
    cancel(sh)
    r = await sh
    return [r, log]"#,
    ));
    assert_eq!(v, "[2, [\"child-start\", \"body-after-yield\", \"child-end\"]]");
}


#[test]
fn shielded_ordinary_error_propagates_despite_pending() {
    let v = run_task(&main_scaffold(
        r#"async function bad() {
    await yield_now()
    throw "shield-boom"
}"#,
        r#"    sh = shield(bad)
    spawn(sh)
    await yield_now()
    cancel(sh)
    outcome = ""
    try { await sh } catch e { outcome = e.kind + ":" + e.message }
    return outcome"#,
    ));
    assert_eq!(v, "\"user:shield-boom\"");
}


#[test]
fn scope_adoption_errors_propagate() {
    let v = run_task(&main_scaffold(
        r#"async function badasync() { throw "async-boom" }
function badsync() { throw "sync-boom" }
function wrapper() { return badasync() }"#,
        r#"    out = []
    try { await scope(badasync) } catch e { out.append(e.kind + ":" + e.message) }
    try { await scope(badsync) } catch e { out.append(e.kind + ":" + e.message) }
    try { await scope(wrapper) } catch e { out.append(e.kind + ":" + e.message) }
    return out"#,
    ));
    assert_eq!(v, "[\"user:async-boom\", \"user:sync-boom\", \"user:async-boom\"]");
}


#[test]
fn scope_and_shield_first_argument_errors_and_arity_at_start() {
    let v = run_task(r#"
log = []
msgs = []
function mark(v) { log.append(v); return v }
async function needs(a) { return a }
async function af(a, d = mark("dflt")) { log.append("body"); return a }
try { scope(needs, a = 1) } catch e { msgs.append(e.kind + "|" + e.message) }
try { scope(5) } catch e { msgs.append(e.kind + "|" + e.message) }
try { scope("x") } catch e { msgs.append(e.kind + "|" + e.message) }
try { shield(none) } catch e { msgs.append(e.kind + "|" + e.message) }
try { shield([]) } catch e { msgs.append(e.kind + "|" + e.message) }
try { await scope(needs) } catch e { msgs.append(e.kind + "|" + e.message) }
try { await shield(needs, 1, 2) } catch e { msgs.append(e.kind + "|" + e.message) }
t = scope(af, 3)
cancel(t)
try { await t } catch e { msgs.append(e.kind + "|" + e.message) }
kw = await scope(() => needs(a = 3))
[msgs, log, kw]
"#);
    assert_eq!(
        v,
        "[[\"arity|native function std.task.scope() does not accept keyword arguments\", \"type|std.task.scope() first argument must be callable, got int\", \"type|std.task.scope() first argument must be callable, got string\", \"type|std.task.shield() first argument must be callable, got none\", \"type|std.task.shield() first argument must be callable, got list\", \"arity|function 'needs' missing required argument(s): 'a'\", \"arity|function 'needs' expects at most 1 argument(s), got 2\", \"cancelled|task cancelled\"], [], 3]"
    );
}


#[test]
fn direct_cancel_of_unstarted_shield_records_request_masked_and_runs() {
    let v = run_task(r#"
log = []
async function body() {
    log.append("ran")
    await yield_now()
    log.append("after-yield")
    return 1
}
t = shield(body)
r = cancel(t)
outcome = ""
try { outcome = await t } catch e { outcome = e.kind + "|" + e.message }
t2 = shield(body)
cancel(t2)
spawn(t2)
outcome2 = ""
try { outcome2 = await t2 } catch e { outcome2 = e.kind + "|" + e.message }
[r == none, outcome, outcome2, log]
"#);
    assert_eq!(
        v,
        "[true, 1, 1, [\"ran\", \"after-yield\", \"ran\", \"after-yield\"]]"
    );
}


#[test]
fn scope_task_drains_children_spawned_by_callable() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function child() { log.append("child-ran"); return 1 }
function syncbody() {
    t = child()
    spawn(t)
    log.append("syncbody-ran")
    return 9
}
async function asyncbody() {
    c = child()
    spawn(c)
    log.append("asyncbody-ran")
    return 11
}
function wrapper2() {
    t = child()
    spawn(t)
    return t
}"#,
        r#"    out = []
    out.append(await scope(syncbody))
    out.append(await scope(asyncbody))
    out.append(await scope(wrapper2))
    return [out, log]"#,
    ));
    assert_eq!(
        v,
        "[[9, 11, 1], [\"syncbody-ran\", \"child-ran\", \"asyncbody-ran\", \"child-ran\", \"child-ran\"]]"
    );
}


#[test]
fn scope_close_unobserved_arriving_while_closing_cancels_remaining_at_points() {
    let v = run_task(&main_with_tail_scaffold(
        r#"log = []
async function fail() { throw "first-error" }
async function looper() {
    log.append("looper-start")
    try { await yield_now(); log.append("looper-after") } catch e { log.append("looper-caught:" + e.kind) }
    return 1
}
async function ok() { log.append("ok-ran"); return 2 }"#,
        r#"    spawn(fail())
    spawn(looper())
    spawn(ok())
    log.append("main-body")
    return "main-value""#,
        r#"outcome = ""
try { await main() } catch e { outcome = e.kind + ":" + e.message }
[outcome, log]"#,
    ));
    assert_eq!(
        v,
        "[\"user:first-error\", [\"main-body\", \"looper-start\", \"looper-caught:cancelled\", \"ok-ran\"]]"
    );
}


#[test]
fn scope_close_unobserved_existing_at_close_cancels_remaining() {
    let v = run_task(&main_with_tail_scaffold(
        r#"log = []
async function fail() { throw "early-error" }
async function looper() {
    log.append("l-start")
    try { await yield_now(); await yield_now(); log.append("l-after") } catch e { log.append("l-caught:" + e.kind) }
    return 1
}"#,
        r#"    spawn(fail())
    spawn(looper())
    await yield_now()
    await yield_now()
    log.append("main-body")
    return "v""#,
        r#"outcome = ""
try { await main() } catch e { outcome = e.kind + ":" + e.message }
[outcome, log]"#,
    ));
    assert_eq!(
        v,
        "[\"user:early-error\", [\"l-start\", \"main-body\", \"l-caught:cancelled\"]]"
    );
}


#[test]
fn scope_close_earliest_unobserved_is_ownership_order() {
    let v = run_task(&main_with_tail_scaffold(
        r#"async function failafter(msg) {
    await yield_now()
    throw msg
}"#,
        r#"    spawn(failafter("first-attached"))
    spawn(failafter("second-attached"))
    await yield_now()
    await yield_now()
    await yield_now()
    return "v""#,
        r#"outcome = ""
try { await main() } catch e { outcome = e.kind + ":" + e.message }
outcome"#,
    ));
    assert_eq!(v, "\"user:first-attached\"");
}


#[test]
fn abnormal_completion_original_error_wins_over_teardown_errors() {
    let v = run_task(&main_with_tail_scaffold(
        r#"log = []
async function looper() {
    log.append("looper-start")
    try { await yield_now(); log.append("looper-after") } catch e { log.append("looper-caught:" + e.kind) }
    return 1
}
async function failchild() { log.append("failchild-ran"); throw "teardown-error" }"#,
        r#"    spawn(looper())
    spawn(failchild())
    log.append("main-body")
    throw "original-error""#,
        r#"outcome = ""
try { await main() } catch e { outcome = e.kind + ":" + e.message }
[outcome, log]"#,
    ));
    assert_eq!(
        v,
        "[\"user:original-error\", [\"main-body\", \"looper-start\", \"looper-caught:cancelled\", \"failchild-ran\"]]"
    );
}


#[test]
fn cancellation_during_scope_waiting_switches_to_cancelled() {
    let v = run_task(&main_scaffold(
        r#"owner_holder = cell(none)
log = []
async function child() {
    log.append("child-start")
    try { await yield_now(); log.append("child-after") } catch e { log.append("child-caught:" + e.kind) }
    return 1
}
async function owner() {
    c = child()
    spawn(c)
    log.append("owner-body")
    return "owner-value"
}
async function canceller() {
    await yield_now()
    cancel(owner_holder.get())
    log.append("canceller-did-cancel")
    return none
}"#,
        r#"    o = owner()
    owner_holder.set(o)
    x = canceller()
    spawn(o)
    spawn(x)
    outcome = ""
    try { r = await o; outcome = "ok:" + r } catch e { outcome = e.kind + ":" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(
        v,
        "[\"cancelled:task cancelled\", [\"owner-body\", \"child-start\", \"canceller-did-cancel\", \"child-caught:cancelled\"]]"
    );
}


#[test]
fn check_cancelled_host_context_pending_and_shielded() {
    let v = run_task(&victim_main_scaffold(
        r#"from myapp.rt import check, loop_check"#,
        r#"    h = holder.get()
    out = []
    try { r = check(); out.append("before:" + string(r)) } catch e { out.append("before-err:" + e.kind) }
    cancel(h)
    try { r = check(); out.append("after-ok:" + string(r)) } catch e { out.append("after:" + e.kind + ":" + e.message) }
    try { n = loop_check(100); out.append("loop:" + string(n)) } catch e { out.append("loop:" + e.kind) }
    return out
}
async function checker() {
    out = []
    try { r = check(); out.append("shield-check:" + string(r)) } catch e { out.append("shield-check-err:" + e.kind) }
    try { n = loop_check(5); out.append("shield-loop:" + string(n)) } catch e { out.append("shield-loop-err:" + e.kind) }
    return out"#,
        r#"    v = victim()
    holder.set(v)
    vr = await v
    sh = shield(checker)
    spawn(sh)
    await yield_now()
    cancel(sh)
    cr = await sh
    return [vr, cr]"#,
    ));
    assert_eq!(
        v,
        "[[\"before:true\", \"after:cancelled:task cancelled\", \"loop:cancelled\"], [\"shield-check:true\", \"shield-loop:5\"]]"
    );
}


#[test]
fn root_uncaught_cancellation_is_an_ordinary_runtime_error() {
    let err = run_task_err(&victim_scaffold(
        "",
        "",
        "cancel(h); await yield_now()",
        "return await v",
        "await main()",
    ));
    assert_eq!(err.kind(), "cancelled");
    assert_eq!(err.msg(), "task cancelled");
}


#[test]
fn shielded_owner_cancelling_during_scope_wait_still_completes_normally() {
    let v = run_task(&main_scaffold(
        r#"shield_holder = cell(none)
async function child() {
    await yield_now()
    return 1
}
async function ownerbody() {
    c = child()
    spawn(c)
    return "owner-val"
}
async function canceller() {
    await yield_now()
    cancel(shield_holder.get())
    return none
}"#,
        r#"    sh = shield(ownerbody)
    shield_holder.set(sh)
    x = canceller()
    spawn(sh)
    spawn(x)
    r = await sh
    return r"#,
    ));
    assert_eq!(v, "\"owner-val\"");
}


#[test]
fn abnormal_close_cancel_during_wait_keeps_original_error() {
    let v = run_task(&main_scaffold(
        r#"owner_holder = cell(none)
log = []
async function child() {
    log.append("child-start")
    try { await yield_now(); await yield_now(); log.append("child-after") } catch e { log.append("child-caught:" + e.kind) }
    return 1
}
async function owner() {
    c = child()
    spawn(c)
    throw "original-error"
}
async function canceller() {
    await yield_now()
    cancel(owner_holder.get())
    return none
}"#,
        r#"    o = owner()
    owner_holder.set(o)
    x = canceller()
    spawn(o)
    spawn(x)
    outcome = ""
    try { await o } catch e { outcome = e.kind + ":" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(
        v,
        "[\"user:original-error\", [\"child-start\", \"child-caught:cancelled\"]]"
    );
}


#[test]
fn scope_adoption_cancelled_before_start_leaves_returned_task_unstarted() {
    let v = run_task(&main_scaffold(
        r#"bag = []
log = []
async function adopted() { log.append("adopted-body"); return 9 }
function wrapper() {
    t = adopted()
    bag.append(t)
    cancel(holder.get())
    return t
}"#,
        r#"    st = scope(wrapper)
    holder.set(st)
    outcome = ""
    try { await st } catch e { outcome = e.kind + "|" + e.message }
    adopted_result = await bag[0]
    return [outcome, adopted_result, log]"#,
    ));
    assert_eq!(v, r##"["cancelled|task cancelled", 9, ["adopted-body"]]"##);
}


#[test]
fn shield_adoption_of_returned_task_after_self_cancel_runs_it() {
    let v = run_task(&main_scaffold(
        r#"bag = []
log = []
async function adopted() {
    log.append("adopted-start")
    await yield_now()
    log.append("adopted-end")
    return 7
}
function wrapper() {
    t = adopted()
    bag.append(t)
    cancel(holder.get())
    return t
}"#,
        r#"    st = shield(wrapper)
    holder.set(st)
    r = await st
    return [r, log, await bag[0]]"#,
    ));
    assert_eq!(v, r##"[7, ["adopted-start", "adopted-end"], 7]"##);
}


#[test]
fn pending_owner_spawned_scope_child_skips_callable_at_start() {
    let v = run_task(&main_scaffold(
        r#"log = []
function body() { log.append("body-ran"); return 1 }
async function parent() {
    h = holder.get()
    out = []
    cancel(h)
    st = scope(body)
    spawn(st)
    try { await st } catch e { out.append("await:" + e.kind) }
    return [out, st]
}"#,
        r#"    p = parent()
    holder.set(p)
    r = await p
    msg = ""
    try { await r[1] } catch e { msg = e.kind + "|" + e.message }
    return [r[0], msg, log]"#,
    ));
    assert_eq!(v, r##"[["await:cancelled"], "cancelled|task cancelled", []]"##);
}


#[test]
fn shield_grandchildren_attached_after_pending_inherit_shield() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function gc() {
    log.append("gc-start")
    await yield_now()
    log.append("gc-end")
    return 3
}
async function child() {
    log.append("child-start")
    await yield_now()
    await yield_now()
    log.append("child-after")
    r = await gc()
    log.append("child-got:" + string(r))
    return r + 1
}
async function body() {
    c = child()
    spawn(c)
    await yield_now()
    return await c
}"#,
        r#"    sh = shield(body)
    spawn(sh)
    await yield_now()
    await yield_now()
    cancel(sh)
    r = await sh
    return [r, log]"#,
    ));
    assert_eq!(v, r##"[4, ["child-start", "child-after", "gc-start", "gc-end", "child-got:3"]]"##);
}


#[test]
fn external_cancel_during_teardown_keeps_frozen_unobserved_error() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function fail() { throw "first-error" }
async function looper() {
    log.append("looper-start")
    try { await yield_now(); await yield_now(); log.append("looper-end") } catch e { log.append("looper-caught:" + e.kind) }
    return 1
}
async function owner() {
    spawn(fail())
    spawn(shield(looper))
    return "owner-value"
}
async function canceller(h) {
    await yield_now()
    cancel(h)
    return none
}"#,
        r#"    o = owner()
    holder.set(o)
    x = canceller(holder.get())
    spawn(o)
    spawn(x)
    outcome = ""
    try { await o } catch e { outcome = e.kind + "|" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(v, r##"["user|first-error", ["looper-start", "looper-end"]]"##);
}


#[test]
fn std_task_arity_keyword_and_callable_errors_are_exact() {
    let v = run_task(r#"
msgs = []
async function f() { return 1 }
try { scope() } catch e { msgs.append(e.kind + "|" + e.message) }
try { shield() } catch e { msgs.append(e.kind + "|" + e.message) }
try { spawn() } catch e { msgs.append(e.kind + "|" + e.message) }
try { cancel() } catch e { msgs.append(e.kind + "|" + e.message) }
try { yield_now(1) } catch e { msgs.append(e.kind + "|" + e.message) }
try { spawn(none, none) } catch e { msgs.append(e.kind + "|" + e.message) }
try { cancel(none, none) } catch e { msgs.append(e.kind + "|" + e.message) }
t = f()
t2 = f()
cancel(task = t2)
try { cancel(t, extra = 1) } catch e { msgs.append(e.kind + "|" + e.message) }
try { yield_now(extra = 1) } catch e { msgs.append(e.kind + "|" + e.message) }
try { scope(f()) } catch e { msgs.append(e.kind + "|" + e.message) }
try { shield(yield_now()) } catch e { msgs.append(e.kind + "|" + e.message) }
msgs
"#);
    assert_eq!(
        v,
        r##"["arity|scope() expects at least 1 argument(s), got 0", "arity|shield() expects at least 1 argument(s), got 0", "arity|spawn() expects 1 argument(s), got 0", "arity|cancel() expects 1 argument(s), got 0", "arity|yield_now() expects 0 argument(s), got 1", "arity|spawn() expects 1 argument(s), got 2", "arity|cancel() expects 1 argument(s), got 2", "arity|native function std.task.cancel() got an unexpected keyword argument 'extra'", "arity|native function std.task.yield_now() does not accept keyword arguments", "type|std.task.scope() first argument must be callable, got task", "type|std.task.shield() first argument must be callable, got task"]"##
    );
}


#[test]
fn scope_and_shield_accept_builtin_and_native_callables() {
    let v = run_task(&main_scaffold(
        r#"from std.math import idiv
from myapp.rt import check, loop_check
out = []
msgs = []"#,
        r#"    out.append(await scope(idiv, 7, 2))
    out.append(await shield(string, 42))
    out.append(await scope(type, 1))
    out.append(await shield(abs, -5))
    out.append(await scope(loop_check, 3))
    out.append(await scope(check))
    try { await scope(string) } catch e { msgs.append(e.kind + "|" + e.message) }
    try { await scope(idiv, 1, 0) } catch e { msgs.append(e.kind + "|" + e.message) }
    try { await shield(idiv, 1) } catch e { msgs.append(e.kind + "|" + e.message) }
    return [out, msgs]"#,
    ));
    assert_eq!(
        v,
        r##"[[3, "42", "int", 5, 3, true], ["arity|string() expects 1 argument(s), got 0", "zero_division|division by zero", "arity|idiv() expects 2 argument(s), got 1"]]"##
    );
}


#[test]
fn repeated_cancelled_task_cycles_are_reclaimed_and_root_drains() {
    let (v, mut interp) = run_task_with_interp(&main_with_tail_scaffold(
        r#"holder = none
log = []
async function child(c) {
    c.set([c])
    try { await yield_now() } catch e { return e.kind }
    return "ran"
}"#,
        r#"    seen = []
    for i in range(40) {
        c = cell(none)
        t = child(c)
        spawn(t)
        cancel(t)
        r = await t
        seen.append(r)
        t = none
        c = none
        r = none
    }
    for i in range(40) {
        c = cell(none)
        t = child(c)
        spawn(t)
        await yield_now()
        cancel(t)
        r = await t
        seen.append(r)
        t = none
        c = none
        r = none
    }
    return seen"#,
        r#"done = await main()
log = []
[done.length(), done[0], done[79], log]"#,
    ));
    assert_eq!(v, r##"[80, "cancelled", "cancelled", []]"##);
    let _ = interp.collect_scoped_cycles();
    assert_eq!(interp.live_task_count(), 0, "root scope drained: no live task leaks");
    assert_eq!(interp.live_cell_count(), 0, "cancelled-task cell cycles reclaimed");
}


#[test]
fn shield_scope_close_propagates_unobserved_descendant_error() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function bad() {
    log.append("bad-start")
    await yield_now()
    await yield_now()
    throw "descendant-error"
}
async function body() {
    spawn(bad())
    await yield_now()
    return "body-value"
}"#,
        r#"    sh = shield(body)
    spawn(sh)
    await yield_now()
    await yield_now()
    cancel(sh)
    outcome = ""
    try { await sh } catch e { outcome = e.kind + "|" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(v, r##"["user|descendant-error", ["bad-start"]]"##);
}


#[test]
fn cancellation_during_close_with_shielded_child_still_cancels_owner() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function child() {
    log.append("child-start")
    await yield_now()
    await yield_now()
    log.append("child-end")
    return 1
}
async function owner() {
    spawn(shield(child))
    log.append("owner-body")
    return "owner-value"
}
async function canceller(h) {
    await yield_now()
    cancel(h)
    return none
}"#,
        r#"    o = owner()
    holder.set(o)
    x = canceller(holder.get())
    spawn(o)
    spawn(x)
    outcome = ""
    try { await o } catch e { outcome = e.kind + "|" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(v, r##"["cancelled|task cancelled", ["owner-body", "child-start", "child-end"]]"##);
}


#[test]
fn inherited_pending_skips_channel_send_and_async_native_producer() {
    let v = run_task(&main_scaffold(
        r#"from std.channel import channel
from myapp.rt import async_calls, async_ready
ch = channel(1)
async function parent_channel() {
    h = holder.get()
    out = []
    cancel(h)
    st = ch.send(42)
    spawn(st)
    try { await st } catch e { out.append("send-await:" + e.kind) }
    return [out, st]
}
async function parent_hostop() {
    h = holder.get()
    out = []
    cancel(h)
    ht = async_ready(5)
    spawn(ht)
    try { await ht } catch e { out.append("hostop-await:" + e.kind) }
    return [out, ht]
}"#,
        r#"    before = async_calls()
    p = parent_channel()
    holder.set(p)
    pr = await p
    send_msg = ""
    try { await pr[1] } catch e { send_msg = e.kind + "|" + e.message }
    sent = await ch.send(7)
    pair = await ch.receive()
    mid = async_calls()
    p2 = parent_hostop()
    holder.set(p2)
    pr2 = await p2
    hostop_msg = ""
    try { await pr2[1] } catch e { hostop_msg = e.kind + "|" + e.message }
    after_spawn = async_calls()
    scoped = await scope(async_ready, 11)
    after_scope = async_calls()
    return [pr[0], send_msg, sent == none, pair, mid - before, pr2[0], hostop_msg, after_spawn - before, scoped, after_scope - before]"#,
    ));
    assert_eq!(v, r##"[["send-await:cancelled"], "cancelled|task cancelled", true, RecvResult { done: false, value: 7 }, 0, ["hostop-await:cancelled"], "cancelled|task cancelled", 0, 11, 1]"##);
}


#[test]
fn scope_and_shield_cannot_adopt_themselves() {
    let v = run_task(&main_scaffold(
        r#"function wrapper() { return holder.get() }"#,
        r#"    out = []
    st = scope(wrapper)
    holder.set(st)
    try { await st } catch e { out.append("scope:" + e.kind + "|" + e.message) }
    st2 = shield(wrapper)
    holder.set(st2)
    try { await st2 } catch e { out.append("shield:" + e.kind + "|" + e.message) }
    return out"#,
    ));
    assert_eq!(v, r##"["scope:task|task cannot await itself", "shield:task|task cannot await itself"]"##);
}


#[test]
fn scope_adoption_of_shielded_returned_task_while_pending_runs_it() {
    let v = run_task(&main_scaffold(
        r#"sh_holder = cell(none)
log = []
async function cleanup() {
    log.append("cleanup-start")
    await yield_now()
    log.append("cleanup-end")
    return 8
}
function wrapper_running() {
    cancel(holder.get())
    return sh_holder.get()
}
function wrapper_unstarted() {
    cancel(holder.get())
    return shield(cleanup)
}"#,
        r#"    out = []
    sh = shield(cleanup)
    sh_holder.set(sh)
    spawn(sh)
    st = scope(wrapper_running)
    holder.set(st)
    out.append(await st)
    st2 = scope(wrapper_unstarted)
    holder.set(st2)
    out.append(await st2)
    return [out, log]"#,
    ));
    assert_eq!(v, r##"[[8, 8], ["cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end"]]"##);
}


#[test]
fn scope_adoption_channel_send_commits_or_not_before_adoption() {
    let v = run_task(&main_scaffold(
        r#"from std.channel import channel
ch = channel(1)
function wrapper_send() { return ch.send(42) }
function wrapper_send_cancelled() {
    cancel(holder.get())
    return ch.send(43)
}"#,
        r#"    out = []
    out.append(await scope(wrapper_send))
    out.append(await ch.receive())
    st = scope(wrapper_send_cancelled)
    holder.set(st)
    msg = ""
    try { await st } catch e { msg = e.kind + "|" + e.message }
    out.append(msg)
    sent = await ch.send(7)
    out.append(await ch.receive())
    return out"#,
    ));
    assert_eq!(v, r##"[none, RecvResult { done: false, value: 42 }, "cancelled|task cancelled", RecvResult { done: false, value: 7 }]"##);
}


#[test]
fn spawned_then_cancelled_before_first_slice_without_a_point_completes() {
    // ┬º6.7 state distinction: cancel of an *unstarted* task completes
    // it cancelled without running defaults/body, and a child
    // *attached while* the owner is pending completes cancelled at
    // start (cancel_at_start, covered above). A task that was
    // already spawned (running) when the request lands is delivered
    // cancellation only at a cancellation point; with no point
    // before normal completion it loses the race and keeps its
    // value, exactly like a body that caught cancellation and then
    // reached completion without another point.
    let v = run_task(&main_scaffold(
        r#"async function literal(d = 1) { return d }"#,
        r#"    out = []
    y0 = yield_now()
    cancel(y0)
    try { await y0 } catch e { out.append("unstarted-yield:" + e.kind) }
    t = literal()
    spawn(t)
    cancel(t)
    out.append(await t)
    y = yield_now()
    spawn(y)
    cancel(y)
    out.append(await y == none)
    return out"#,
    ));
    assert_eq!(v, r##"["unstarted-yield:cancelled", 1, true]"##);
}
