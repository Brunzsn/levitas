use super::*;


#[test]
fn cancel_is_idempotent_for_completed_and_running_tasks() {
    let v = run_task(&victim_main_scaffold(
        r#"async function quick() { return 5 }"#,
        r#"    try { await yield_now() } catch e { return e.kind }
    return "not-cancelled""#,
        r#"    out = []
    q = quick()
    out.append(await q)
    out.append(cancel(q) == none)
    out.append(cancel(q) == none)
    sh = shield(quick)
    out.append(await sh)
    out.append(cancel(sh) == none)
    v = victim()
    spawn(v)
    await yield_now()
    out.append(cancel(v) == none)
    out.append(cancel(v) == none)
    out.append(await v)
    return out"#,
    ));
    assert_eq!(v, "[5, true, true, 5, true, true, true, \"cancelled\"]");
}


#[test]
fn suspended_at_yield_is_sticky_fresh_and_completes_normally_after_catching() {
    let v = run_task(&victim_scaffold(
            "",
            "",
            r#"out = []
    try { await yield_now() } catch e { out.append("caught1:" + e.kind + ":" + e.message) }
    try { await yield_now() } catch e { out.append("caught2:" + e.kind + ":" + e.message) }
    return out"#,
            "spawn(v)\n    await yield_now()\n    cancel(v)\n    return await v",
            "await main()",
        ));
    assert_eq!(
        v,
        "[\"caught1:cancelled:task cancelled\", \"caught2:cancelled:task cancelled\"]"
    );
}


#[test]
fn suspended_await_wakes_cancelled_without_consuming_target() {
    let v = run_task(&victim_scaffold(
            "",
            r#"log = []
slow_holder = cell(none)
async function slow() {
    log.append("slow-start")
    await yield_now()
    log.append("slow-end")
    return 7
}"#,
            r#"log.append("victim-start")
    try {
        r = await slow_holder.get()
        log.append("victim-got:" + string(r))
    } catch e {
        log.append("victim-caught:" + e.kind)
    }
    return "v-normal""#,
            r#"s = slow()
    slow_holder.set(s)
    spawn(s)
    spawn(v)
    await yield_now()
    cancel(v)
    r = await v
    return r"#,
            "[await main(), await slow_holder.get(), log]",
        ));
    assert_eq!(
        v,
        "[\"v-normal\", 7, [\"slow-start\", \"victim-start\", \"slow-end\", \"victim-caught:cancelled\"]]"
    );
}


#[test]
fn loop_back_edge_safepoint_while() {
    let v = run_task(&victim_scaffold(
            "",
            "",
            r#"out = []
    i = 0
    try {
        cancel(h)
        while i < 100 { i = i + 1 }
    } catch e {
        out.append(e.kind + ":" + e.message + ":" + string(i))
    }
    return out"#,
            "return await v",
            "await main()",
        ));
    assert_eq!(v, "[\"cancelled:task cancelled:1\"]");
}


#[test]
fn loop_back_edge_safepoint_for() {
    let v = run_task(&victim_scaffold(
            "",
            "",
            r#"out = []
    total = 0
    try {
        cancel(h)
        for x in [1, 2, 3] { total = total + x }
    } catch e {
        out.append(e.kind + ":" + string(total))
    }
    return out"#,
            "return await v",
            "await main()",
        ));
    assert_eq!(v, "[\"cancelled:1\"]");
}


#[test]
fn await_completed_is_not_a_cancellation_point() {
    let v = run_task(&victim_main_scaffold(
        r#"done_holder = cell(none)
async function quick() { return 5 }"#,
        r#"    h = holder.get()
    out = []
    cancel(h)
    r = await done_holder.get()
    out.append("got:" + string(r))
    return out"#,
        r#"    q = quick()
    qr = await q
    done_holder.set(q)
    v = victim()
    holder.set(v)
    vr = await v
    return [qr, vr]"#,
    ));
    assert_eq!(v, "[5, [\"got:5\"]]");
}


#[test]
fn await_incomplete_while_pending_raises_before_starting_target() {
    let v = run_task(&victim_scaffold(
        r#"log = []
async function target() { log.append("target-ran"); return 9 }"#,
        "",
        r#"    out = []
    cancel(h)
    t = target()
    try {
        r = await t
        out.append("awaited:" + string(r))
    } catch e {
        out.append(e.kind + ":" + e.message)
    }
    out.append(type(t))
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(v, "[[\"cancelled:task cancelled\", \"task\"], []]");
}


#[test]
fn recursive_propagation_wakes_suspended_descendants() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function grandchild() {
    log.append("g-start")
    try { await yield_now(); log.append("g-after") } catch e { log.append("g-caught:" + e.kind) }
    return "g-val"
}
async function child() {
    log.append("c-start")
    try { r = await grandchild(); log.append("c-got:" + r) } catch e { log.append("c-caught:" + e.kind) }
    return "c-val"
}
async function owner() {
    log.append("o-start")
    try { r = await child(); log.append("o-got:" + r) } catch e { log.append("o-caught:" + e.kind) }
    return "o-val"
}"#,
        r#"    o = owner()
    holder.set(o)
    spawn(o)
    await yield_now()
    await yield_now()
    await yield_now()
    cancel(o)
    r = await o
    return [r, log]"#,
    ));
    assert_eq!(
        v,
        "[\"o-val\", [\"o-start\", \"c-start\", \"g-start\", \"g-caught:cancelled\", \"o-caught:cancelled\", \"c-caught:cancelled\"]]"
    );
}


#[test]
fn finally_runs_on_cancellation_and_propagates() {
    let v = run_task(&victim_scaffold(
            "",
            "log = []",
            r#"try { cancel(h); await yield_now() } finally { log.append("fin") }
    return "unreached""#,
            r#"outcome = ""
    try { await v } catch e { outcome = e.kind + ":" + e.message }
    return [outcome, log]"#,
            "await main()",
        ));
    assert_eq!(v, "[\"cancelled:task cancelled\", [\"fin\"]]");
}


#[test]
fn finally_error_overrides_pending_cancellation() {
    let v = run_task(&victim_scaffold(
            "",
            "",
            r#"try { cancel(h); await yield_now() } finally { throw "finally-boom" }
    return "unreached""#,
            r#"outcome = ""
    try { await v } catch e { outcome = e.kind + ":" + e.message }
    return outcome"#,
            "await main()",
        ));
    assert_eq!(v, "\"user:finally-boom\"");
}


#[test]
fn finally_return_and_break_override_pending_cancellation() {
    let v = run_task(&main_scaffold(
        r#"async function victim_return() {
    h = holder.get()
    try { cancel(h); await yield_now(); return 1 } finally { return 2 }
}
async function victim_break() {
    h = holder.get()
    i = 0
    while i < 3 {
        i = i + 1
        try { cancel(h); await yield_now() } finally { break }
    }
    return i
}
async function victim_continue() {
    h = holder.get()
    out = []
    for x in [1, 2, 3] {
        try { cancel(h); await yield_now() } finally { continue }
        out.append("after-try:" + string(x))
    }
    return out
}"#,
        r#"    out = []
    v = victim_return()
    holder.set(v)
    out.append(await v)
    v2 = victim_break()
    holder.set(v2)
    out.append(await v2)
    v3 = victim_continue()
    holder.set(v3)
    out.append(await v3)
    return out"#,
    ));
    assert_eq!(v, "[2, 1, []]");
}


#[test]
fn awaiting_shielded_is_not_interrupting_then_next_point_raises() {
    let v = run_task(&victim_scaffold(
        r#"log = []
async function cleanup() {
    log.append("cleanup-start")
    await yield_now()
    log.append("cleanup-end")
    return 8
}"#,
        "",
        r#"    out = []
    sh = shield(cleanup)
    cancel(h)
    try {
        r = await sh
        out.append("shield-result:" + string(r))
    } catch e {
        out.append("unexpected:" + e.kind)
    }
    try { await yield_now(); out.append("yielded-again") } catch e { out.append("next:" + e.kind) }
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(
        v,
        "[[\"shield-result:8\", \"next:cancelled\"], [\"cleanup-start\", \"cleanup-end\"]]"
    );
}


#[test]
fn awaiting_shielded_error_delivers_normally_then_next_point_raises() {
    let v = run_task(&victim_scaffold(
        r#"async function bad() {
    await yield_now()
    throw "shield-boom"
}"#,
        "",
        r#"    out = []
    sh = shield(bad)
    cancel(h)
    try { await sh } catch e { out.append("shield-err:" + e.kind + ":" + e.message) }
    try { await yield_now() } catch e { out.append("next:" + e.kind) }
    return out"#,
        r#"    return await v"#,
        "await main()",
    ));
    assert_eq!(v, "[\"shield-err:user:shield-boom\", \"next:cancelled\"]");
}


#[test]
fn scope_adoption_sync_async_wrapper_builtin_native_and_completed() {
    let v = run_task(&main_scaffold(
        r#"from myapp.rt import check
log = []
function mark(v) { log.append(v); return v }
async function asyncfn(a, b = mark(2)) { log.append("async-body"); return a + b }
function syncfn(a) { log.append("sync-body"); return a * 3 }
function wrapper() { return asyncfn(1, 5) }
function passthrough(x) { return x }
async function quick() { return 5 }"#,
        r#"    out = []
    out.append(await scope(asyncfn, 10))
    out.append(await scope(syncfn, 7))
    out.append(await scope(wrapper))
    out.append(await scope(string, 42))
    out.append(await scope(check))
    out.append(await scope(yield_now) == none)
    q = quick()
    await q
    out.append(await scope(passthrough, q))
    out.append(await scope(x => x * 2, 21))
    return [out, log]"#,
    ));
    assert_eq!(
        v,
        "[[12, 21, 6, \"42\", true, true, 5, 42], [2, \"async-body\", \"sync-body\", \"async-body\"]]"
    );
}


#[test]
fn sort_keyback_call_boundary_delivers_cancellation() {
    let v = run_task(&victim_main_scaffold(
        r#"log = []
function keyback(x) {
    log.append("key:" + string(x))
    cancel(holder.get())
    return x
}"#,
        r#"    xs = [3, 1, 2]
    try {
        xs.sort(keyback)
        log.append("sorted-done")
    } catch e {
        log.append("caught:" + e.kind)
    }
    return [xs, log]"#,
        r#"    v = victim()
    holder.set(v)
    return await v"#,
    ));
    assert_eq!(v, "[[3, 1, 2], [\"key:3\", \"caught:cancelled\"]]");
}


#[test]
fn cancel_while_suspended_awaiting_shielded_does_not_interrupt() {
    let v = run_task(&victim_main_scaffold(
        r#"log = []
async function cleanup() {
    log.append("cleanup-start")
    await yield_now()
    log.append("cleanup-end")
    return 8
}"#,
        r#"    out = []
    sh = shield(cleanup)
    try {
        r = await sh
        out.append("shield:" + string(r))
    } catch e {
        out.append("unexpected:" + e.kind)
    }
    try { await yield_now() } catch e { out.append("next:" + e.kind) }
    return out"#,
        r#"    v = victim()
    holder.set(v)
    spawn(v)
    await yield_now()
    cancel(v)
    r = await v
    return [r, log]"#,
    ));
    assert_eq!(
        v,
        "[[\"shield:8\", \"next:cancelled\"], [\"cleanup-start\", \"cleanup-end\"]]"
    );
}


#[test]
fn continue_in_try_crossing_finally_safepoints_at_dispatch_while() {
    // A `continue` in a try body crossing its finally
    // resumes at the loop header through OP_DISPATCH_FINALLY, bypassing
    // the loop-body OP_LOOP_JUMP. The dispatch resume is a loop
    // back-edge and must safepoint (bounded loop: without the check
    // this ran all 100 iterations and completed normally).
    let v = run_task(&victim_scaffold(
        r#"log = []"#,
        "",
        r#"    out = []
    i = 0
    try {
        cancel(h)
        while i < 100 {
            i = i + 1
            try { continue } finally { log.append("fin:" + string(i)) }
        }
    } catch e {
        out.append(e.kind + ":" + string(i))
    }
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(v, "[[\"cancelled:1\"], [\"fin:1\"]]");
}


#[test]
fn continue_in_try_crossing_finally_safepoints_at_dispatch_for() {
    let v = run_task(&victim_scaffold(
        r#"log = []"#,
        "",
        r#"    out = []
    total = 0
    try {
        cancel(h)
        for x in [1, 2, 3, 4, 5] {
            total = total + x
            try { continue } finally { log.append("fin:" + string(x)) }
        }
    } catch e {
        out.append(e.kind + ":" + string(total))
    }
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(v, "[[\"cancelled:1\"], [\"fin:1\"]]");
}


#[test]
fn continue_in_catch_crossing_finally_safepoints_at_dispatch() {
    let v = run_task(&victim_scaffold(
        r#"log = []"#,
        "",
        r#"    out = []
    i = 0
    try {
        cancel(h)
        while i < 100 {
            i = i + 1
            try { throw "skip-me" } catch e { continue } finally { log.append("fin:" + string(i)) }
        }
    } catch e {
        out.append(e.kind + ":" + string(i))
    }
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(v, "[[\"cancelled:1\"], [\"fin:1\"]]");
}


#[test]
fn continue_crossing_nested_finallys_safepoints_only_at_final_dispatch() {
    let v = run_task(&victim_scaffold(
        r#"log = []"#,
        "",
        r#"    out = []
    i = 0
    try {
        cancel(h)
        while i < 100 {
            i = i + 1
            try {
                try { continue } finally { log.append("inner-fin:" + string(i)) }
            } finally { log.append("outer-fin:" + string(i)) }
        }
    } catch e {
        out.append(e.kind + ":" + string(i))
    }
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(
        v,
        "[[\"cancelled:1\"], [\"inner-fin:1\", \"outer-fin:1\"]]"
    );
}


#[test]
fn continue_inside_finally_crossing_outer_finally_still_overrides() {
    // The continue is lexically inside the inner finally body, so it
    // overrides pending cancellation (SPEC 6.7) even though it crosses
    // the outer finally: the outer dispatch must not safepoint it.
    let v = run_task(&victim_scaffold(
        r#"log = []"#,
        "",
        r#"    i = 0
    while i < 3 {
        i = i + 1
        try {
            try { cancel(h); await yield_now() } finally { continue }
        } finally { log.append("outer-fin:" + string(i)) }
    }
    return i"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(v, "[3, [\"outer-fin:1\", \"outer-fin:2\", \"outer-fin:3\"]]");
}


#[test]
fn continue_crossing_finally_in_shielded_task_is_masked() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function body() {
    // Suspend twice *inside* the shield so the cancellation below
    // is recorded while the shielded task is alive and masked, then
    // verify the dispatch safepoint after resumption.
    await yield_now()
    await yield_now()
    i = 0
    while i < 3 {
        i = i + 1
        try { continue } finally { log.append("fin:" + string(i)) }
    }
    return i
}"#,
        r#"    sh = shield(body)
    spawn(sh)
    await yield_now()
    await yield_now()
    cancel(sh)
    r = await sh
    return [r, log]"#,
    ));
    assert_eq!(v, "[3, [\"fin:1\", \"fin:2\", \"fin:3\"]]");
}


#[test]
fn cancel_from_another_task_then_continue_through_finally_safepoints() {
    let v = run_task(&victim_main_scaffold(
        r#"log = []
async function cleanup() {
    await yield_now()
    return 8
}"#,
        r#"    out = []
    sh = shield(cleanup)
    r = await sh
    out.append("resumed:" + string(r))
    i = 0
    try {
        while i < 100 {
            i = i + 1
            try { continue } finally { log.append("fin:" + string(i)) }
        }
    } catch e {
        out.append(e.kind + ":" + string(i))
    }
    return out"#,
        r#"    v = victim()
    holder.set(v)
    spawn(v)
    await yield_now()
    cancel(v)
    r = await v
    return [r, log]"#,
    ));
    assert_eq!(v, "[[\"resumed:8\", \"cancelled:1\"], [\"fin:1\"]]");
}


#[test]
fn awaiting_an_already_spawned_yield_now_task() {
    // A yield_now task that was explicitly spawned (so it is a
    // running owned child, not the inline YieldDirect fast path)
    // still completes with none; awaiting it twice re-reads the
    // cached outcome, and adopting it through scope works too.
    let v = run_task(&main_scaffold(
        r#"function wrapper_spawn_yield() {
    y = yield_now()
    spawn(y)
    return y
}
async function victim_spawned_yield() {
    h = holder.get()
    out = []
    cancel(h)
    y = yield_now()
    spawn(y)
    try { await y } catch e { out.append("spawned:" + e.kind + ":" + e.message) }
    return [out, y]
}"#,
        r#"    out = []
    y = yield_now()
    out.append(spawn(y) == y)
    out.append(await y == none)
    out.append(await y == none)
    out.append(await scope(wrapper_spawn_yield) == none)
    out.append(await yield_now() == none)
    v = victim_spawned_yield()
    holder.set(v)
    vr = await v
    ymsg = ""
    try { await vr[1] } catch e { ymsg = e.kind + "|" + e.message }
    return [out, vr[0], ymsg]"#,
    ));
    assert_eq!(
        v,
        r##"[[true, true, true, true, true], ["spawned:cancelled:task cancelled"], "cancelled|task cancelled"]"##
    );
}


#[test]
fn multiple_awaiters_on_error_and_cancelled_tasks() {
    // Every awaiter receives the same cached error. Waiters that are
    // not the owner catching it does not clear the owner's scope
    // obligation for the error; a cancelled cached outcome never
    // fails its owner at scope close.
    let v = run_task(r#"
log = []
async function bad() {
    await yield_now()
    throw "shared-boom"
}
async function waiter(name, t) {
    try { await t; return name + ":no-error" } catch e {
        log.append(name + ":" + e.kind + ":" + e.message)
        return name
    }
}
async function main_error() {
    t = bad()
    spawn(t)
    w1 = waiter("w1", t)
    spawn(w1)
    w2 = waiter("w2", t)
    spawn(w2)
    a = await w1
    b = await w2
    return [a, b, "main-done"]
}
outcome = ""
try { await main_error() } catch e { outcome = e.kind + "|" + e.message }
async function never_runs() { return 1 }
async function main_cancelled() {
    t = never_runs()
    cancel(t)
    w1 = waiter("c1", t)
    spawn(w1)
    w2 = waiter("c2", t)
    spawn(w2)
    a = await w1
    b = await w2
    return [a, b, "main-ok"]
}
r = await main_cancelled()
[outcome, r, log]
"#);
    assert_eq!(
        v,
        r##"["user|shared-boom", ["c1", "c2", "main-ok"], ["w1:user:shared-boom", "w2:user:shared-boom", "c1:cancelled:task cancelled", "c2:cancelled:task cancelled"]]"##
    );
}


#[test]
fn cancelled_middle_waiter_removed_and_survivors_wake_fifo_53() {
    // Cancelling a waiter suspended on an incomplete blocker
    // unlinks exactly that waiter (middle of the registration order);
    // the survivors keep their relative order and wake FIFO when the
    // blocker later completes, while the cancelled waiter raises at
    // its await and never receives the blocker's outcome.
    let v = run_task(&main_scaffold(
        r#"from std.channel import channel
log = []
gate = channel()
ready = channel(3)
bholder = none
async function blocker() {
    got = await gate.receive()
    return 9
}
async function waiter(name, t) {
    await ready.send(name)
    try {
        v = await t
        log.append(name + ":" + string(v))
        return name + "-done"
    } catch e {
        log.append(name + ":" + e.kind)
        return name + "-cancelled"
    }
}"#,
        r#"    bholder = blocker()
    spawn(bholder)
    w1 = waiter("w1", bholder)
    spawn(w1)
    w2 = waiter("w2", bholder)
    spawn(w2)
    w3 = waiter("w3", bholder)
    spawn(w3)
    s1 = await ready.receive()
    s2 = await ready.receive()
    s3 = await ready.receive()
    cancel(w2)
    await yield_now()
    await gate.send(9)
    r1 = await w1
    r2 = await w2
    r3 = await w3
    return [[s1.value, s2.value, s3.value], [r1, r2, r3], log]"#,
    ));
    assert_eq!(
        v,
        r##"[["w1", "w2", "w3"], ["w1-done", "w2-cancelled", "w3-done"], ["w2:cancelled", "w1:9", "w3:9"]]"##
    );
}


#[test]
fn non_owner_completed_await_does_not_clear_then_owner_observes() {
    // Explicit ┬º6.7 observation across both delivery paths: a
    // non-owner awaiting the *completed* cached error receives it
    // but the owner's obligation remains (first main fails); when
    // the owner later awaits the same completed handle itself, the
    // obligation clears (second main passes). The suspended-await
    // path is covered in async_runtime.rs.
    let v = run_task(r#"
async function bad() { throw "still-mine" }
async function observer(t) {
    try { await t } catch e { return "other-saw:" + e.message }
    return "?"
}
async function main_unobserved() {
    t = bad()
    spawn(t)
    await yield_now()
    await yield_now()
    o = observer(t)
    spawn(o)
    r = await o
    return r
}
outcome1 = ""
try { await main_unobserved() } catch e { outcome1 = e.kind + "|" + e.message }
async function main_observed() {
    t = bad()
    spawn(t)
    await yield_now()
    await yield_now()
    o = observer(t)
    spawn(o)
    r = await o
    seen = ""
    try { await t } catch e { seen = e.kind + "|" + e.message }
    return [r, seen, "owner-ok"]
}
r2 = await main_observed()
[outcome1, r2]
"#);
    assert_eq!(
        v,
        r##"["user|still-mine", ["other-saw:still-mine", "user|still-mine", "owner-ok"]]"##
    );
}


#[test]
fn fresh_cancellation_at_each_point_and_completed_await_is_not_a_point() {
    // After one caught cancellation the sticky request raises a
    // fresh "cancelled" error at every later unmasked point (yield,
    // async-call boundary target, loop back-edge, sync call
    // boundary, check_cancelled), while a completed error await, a
    // no-check native return, a builtin call, a method call, and a
    // completed value await are not points. The body then completes
    // normally (cooperative cancellation loses the race).
    let v = run_task(&victim_main_scaffold(
        r#"from myapp.rt import check, loop_check
done_bad = cell(none)
done_ok = cell(none)
log = []
async function bad() { throw "done-boom" }
async function ok() { return 5 }
function helper() { log.append("helper-ran"); return 1 }
async function target() { log.append("target-ran"); return 9 }"#,
        r#"    h = holder.get()
    out = []
    cancel(h)
    try { await done_bad.get() } catch e { out.append("bad:" + e.kind + ":" + e.message) }
    try { await yield_now() } catch e { out.append("yield:" + e.kind) }
    try { x = helper(); out.append("helper-ran") } catch e { out.append("call:" + e.kind) }
    t = target()
    try { await t; out.append("target-ran") } catch e { out.append("await:" + e.kind) }
    i = 0
    try { while i < 100 { i = i + 1 } } catch e { out.append("loop:" + e.kind + ":" + string(i)) }
    try { r = check(); out.append("check-ok") } catch e { out.append("check:" + e.kind + ":" + e.message) }
    try { n = loop_check(0); out.append("native:" + string(n)) } catch e { out.append("native-err:" + e.kind) }
    out.append("builtin:" + string(42))
    out.append("method-ran")
    try { r2 = await done_ok.get(); out.append("ok:" + string(r2)) } catch e { out.append("ok-err:" + e.kind) }
    return out"#,
        r#"    b = bad()
    seen = ""
    try { await b } catch e { seen = e.message }
    done_bad.set(b)
    o = ok()
    ov = await o
    done_ok.set(o)
    v = victim()
    holder.set(v)
    vr = await v
    return [seen, ov, vr, log]"#,
    ));
    assert_eq!(
        v,
        r##"["done-boom", 5, ["bad:user:done-boom", "yield:cancelled", "call:cancelled", "await:cancelled", "loop:cancelled:1", "check:cancelled:task cancelled", "native:0", "builtin:42", "method-ran", "ok:5"], []]"##
    );
}


#[test]
fn loop_condition_for_iterable_and_method_awaits_are_points() {
    let v = run_task(&victim_main_scaffold(
        r#"done_false = cell(none)
log = []
async function cond_true() { log.append("cond-ran"); return true }
async function cond_false() { return false }
async function list_task() { log.append("list-ran"); return [1, 2] }"#,
        r#"    h = holder.get()
    out = []
    cancel(h)
    try { while await cond_true() { out.append("in-loop") } } catch e { out.append("while:" + e.kind) }
    try { for x in await list_task() { out.append("in-for") } } catch e { out.append("for:" + e.kind) }
    try { out.append(await cond_true()) } catch e { out.append("arg:" + e.kind) }
    lt = list_task()
    try { (await lt).append(9); out.append("recv-ran") } catch e { out.append("recv:" + e.kind) }
    try {
        while await done_false.get() { out.append("never") }
        out.append("cond-false-passed")
    } catch e { out.append("cond-false-err:" + e.kind) }
    return out"#,
        r#"    df = cond_false()
    dv = await df
    done_false.set(df)
    v = victim()
    holder.set(v)
    vr = await v
    return [dv, vr, log]"#,
    ));
    assert_eq!(
        v,
        r##"[false, ["while:cancelled", "for:cancelled", "arg:cancelled", "recv:cancelled", "cond-false-passed"], []]"##
    );
}


#[test]
fn finally_await_shield_overrides_and_unshielded_await_replaces() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function cleanup() {
    log.append("cleanup-start")
    await yield_now()
    log.append("cleanup-end")
    return none
}
async function victim_return() {
    h = holder.get()
    try { cancel(h); await yield_now(); return 1 } finally { await shield(cleanup); return 2 }
    return 3
}
async function victim_break() {
    h = holder.get()
    i = 0
    while i < 3 {
        i = i + 1
        try { cancel(h); await yield_now() } finally { await shield(cleanup); break }
    }
    return i
}
async function victim_continue() {
    h = holder.get()
    n = 0
    for x in [1, 2, 3] {
        n = n + 1
        try { cancel(h); await yield_now() } finally { await shield(cleanup); continue }
        n = 100
    }
    return n
}
async function victim_unshielded_finally() {
    h = holder.get()
    try { cancel(h); return 1 } finally { await yield_now(); return 2 }
    return 3
}
async function victim_continue_through() {
    h = holder.get()
    out = []
    i = 0
    try {
        cancel(h)
        while i < 100 {
            i = i + 1
            try { continue } finally { await shield(cleanup) }
        }
    } catch e { out.append(e.kind + ":" + string(i)) }
    return out
}
async function victim_break_through() {
    h = holder.get()
    i = 0
    cancel(h)
    while i < 100 {
        i = i + 1
        try { break } finally { await shield(cleanup) }
    }
    return i
}"#,
        r#"    out = []
    v = victim_return()
    holder.set(v)
    out.append(await v)
    v = victim_break()
    holder.set(v)
    out.append(await v)
    v = victim_continue()
    holder.set(v)
    out.append(await v)
    v = victim_unshielded_finally()
    holder.set(v)
    msg = ""
    try { await v } catch e { msg = e.kind + "|" + e.message }
    out.append(msg)
    v = victim_continue_through()
    holder.set(v)
    out.append(await v)
    v = victim_break_through()
    holder.set(v)
    out.append(await v)
    return [out, log]"#,
    ));
    assert_eq!(
        v,
        r##"[[2, 1, 3, "cancelled|task cancelled", ["cancelled:1"], 1], ["cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end", "cleanup-start", "cleanup-end"]]"##
    );
}


#[test]
fn adoption_cancelled_while_suspended_adopting_running_task() {
    let v = run_task(&main_scaffold(
        r#"bag = []
log = []
async function adopted() {
    log.append("adopted-start")
    try { await yield_now(); log.append("adopted-after") } catch e { log.append("adopted-caught:" + e.kind) }
    return 5
}
function wrapper() {
    t = adopted()
    bag.append(t)
    return t
}
async function canceller(h) {
    await yield_now()
    cancel(h)
    return none
}"#,
        r#"    st = scope(wrapper)
    holder.set(st)
    x = canceller(holder.get())
    spawn(x)
    outcome = ""
    try { await st } catch e { outcome = e.kind + "|" + e.message }
    adopted_outcome = await bag[0]
    return [outcome, adopted_outcome, log]"#,
    ));
    assert_eq!(v, r##"["cancelled|task cancelled", 5, ["adopted-start", "adopted-caught:cancelled"]]"##);
}


#[test]
fn cancelled_await_does_not_observe_target_error_at_owner_close() {
    // The victim is cancelled while suspended awaiting its owned
    // child; the await delivers cancellation (caught), not the
    // child's later error. The child itself catches its yield
    // cancellation and then throws: that error is still unobserved
    // for the victim, so scope close replaces the victim's normal
    // return with the child error (┬º6.7 observation rule).
    let v = run_task(&victim_main_scaffold(
        r#"log = []
async function bad() {
    log.append("bad-start")
    try { await yield_now(); await yield_now(); log.append("bad-after") } catch e {
        log.append("bad-caught:" + e.kind)
        throw "child-error"
    }
    return "bad-normal"
}"#,
        r#"    out = []
    try { r = await bad(); out.append("got:" + string(r)) } catch e { out.append("caught:" + e.kind + ":" + e.message) }
    return out"#,
        r#"    v = victim()
    holder.set(v)
    spawn(v)
    await yield_now()
    await yield_now()
    cancel(v)
    outcome = ""
    try { r = await v; outcome = "ok:" + string(r) } catch e { outcome = e.kind + "|" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(v, r##"["user|child-error", ["bad-start", "bad-caught:cancelled"]]"##);
}


#[test]
fn nested_loop_safepoints_inner_and_outer_continue_through_finally() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function victim_nested() {
    h = holder.get()
    out = []
    i = 0
    j = 0
    try {
        while i < 100 {
            i = i + 1
            while j < 100 {
                j = j + 1
                if j == 2 { cancel(h) }
                try { continue } finally { log.append("inner-fin:" + string(i) + ":" + string(j)) }
            }
            out.append("after-inner")
        }
    } catch e { out.append(e.kind + ":" + string(i) + ":" + string(j)) }
    return out
}
async function victim_outer() {
    h = holder.get()
    out = []
    i = 0
    try {
        while i < 100 {
            i = i + 1
            for x in [1, 2] { y = x }
            if i == 2 { cancel(h) }
            try { continue } finally { log.append("outer-fin:" + string(i)) }
        }
    } catch e { out.append(e.kind + ":" + string(i)) }
    return out
}"#,
        r#"    out = []
    v = victim_nested()
    holder.set(v)
    out.append(await v)
    v = victim_outer()
    holder.set(v)
    out.append(await v)
    return [out, log]"#,
    ));
    assert_eq!(v, r##"[[["cancelled:1:2"], ["cancelled:2"]], ["inner-fin:1:1", "inner-fin:1:2", "outer-fin:1", "outer-fin:2"]]"##);
}


#[test]
fn adoption_of_completed_task_delivers_inline_even_when_scope_pending() {
    // Adoption of an already-completed returned task is an inline
    // delivery, never a cancellation point: even though the wrapper
    // cancels the scope task before returning the completed handle,
    // the scope completes with the adopted value (or the adopted
    // error), not with the cancellation error.
    let v = run_task(&main_scaffold(
        r#"done_ok = cell(none)
done_bad = cell(none)
async function ok() { return 5 }
async function bad() { throw "adopted-boom" }
function wrapper_ok() {
    cancel(holder.get())
    return done_ok.get()
}
function wrapper_bad() {
    cancel(holder.get())
    return done_bad.get()
}"#,
        r#"    q = ok()
    qv = await q
    done_ok.set(q)
    b = bad()
    seen = ""
    try { await b } catch e { seen = e.message }
    done_bad.set(b)
    st = scope(wrapper_ok)
    holder.set(st)
    ok_result = await st
    st2 = scope(wrapper_bad)
    holder.set(st2)
    bad_msg = ""
    try { await st2 } catch e { bad_msg = e.kind + "|" + e.message }
    return [qv, seen, ok_result, bad_msg]"#,
    ));
    assert_eq!(v, r##"[5, "adopted-boom", 5, "user|adopted-boom"]"##);
}


#[test]
fn waiter_cancelled_after_target_completes_before_resuming_raises_at_await() {
    // The waiter suspended at its await before the target completed;
    // cancelling it while its wakeup is queued but before it resumes
    // still delivers cancellation at that await (the target outcome
    // stays cached and the owner can still read it afterwards).
    let v = run_task(&main_scaffold(
        r#"async function slow() {
    await yield_now()
    return 7
}
async function waiter(t) {
    try { r = await t; return "waiter-got:" + string(r) } catch e { return "waiter-caught:" + e.kind + ":" + e.message }
}
async function canceller(h) {
    await yield_now()
    cancel(h)
    return none
}"#,
        r#"    t = slow()
    w = waiter(t)
    holder.set(w)
    x = canceller(holder.get())
    spawn(t)
    spawn(w)
    spawn(x)
    wr = await w
    cached = await t
    return [wr, cached]"#,
    ));
    assert_eq!(v, r##"["waiter-caught:cancelled:task cancelled", 7]"##);
}


#[test]
fn shielded_waiter_catches_target_error_despite_pending() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function bad() {
    await yield_now()
    await yield_now()
    throw "target-boom"
}
async function body() {
    try { await bad() } catch e { return "caught:" + e.kind + ":" + e.message }
    return "no-error"
}"#,
        r#"    sh = shield(body)
    holder.set(sh)
    spawn(sh)
    await yield_now()
    await yield_now()
    cancel(sh)
    r = await sh
    return [r, log]"#,
    ));
    assert_eq!(v, r##"["caught:user:target-boom", []]"##);
}


#[test]
fn return_through_shield_finally_and_shield_cleanup_error_in_finally() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function cleanup() {
    log.append("cleanup")
    await yield_now()
    return none
}
async function bad_cleanup() {
    await yield_now()
    throw "cleanup-boom"
}
async function victim_return_through() {
    h = holder.get()
    cancel(h)
    try { return 1 } finally { await shield(cleanup) }
    return 3
}
async function victim_finally_cleanup_throws() {
    h = holder.get()
    try { cancel(h); await yield_now() } finally { await shield(bad_cleanup) }
    return "unreached"
}
async function victim_catch_shield_then_fresh_point() {
    h = holder.get()
    out = []
    try { cancel(h); await yield_now() } catch e {
        out.append("caught:" + e.kind)
        await shield(cleanup)
        out.append("after-cleanup")
    }
    try { await yield_now() } catch e { out.append("fresh:" + e.kind) }
    return out
}"#,
        r#"    out = []
    v = victim_return_through()
    holder.set(v)
    out.append(await v)
    v = victim_finally_cleanup_throws()
    holder.set(v)
    msg = ""
    try { await v } catch e { msg = e.kind + "|" + e.message }
    out.append(msg)
    v = victim_catch_shield_then_fresh_point()
    holder.set(v)
    out.append(await v)
    return [out, log]"#,
    ));
    assert_eq!(v, r##"[[1, "user|cleanup-boom", ["caught:cancelled", "after-cleanup", "fresh:cancelled"]], ["cleanup", "cleanup"]]"##);
}


#[test]
fn catch_continue_through_shield_finally_safepoints_at_dispatch() {
    let v = run_task(&victim_scaffold(
        r#"log = []
async function cleanup() {
    log.append("cleanup")
    await yield_now()
    return none
}"#,
        "",
        r#"    out = []
    i = 0
    try {
        cancel(h)
        while i < 100 {
            i = i + 1
            try { throw "skip-me" } catch e { continue } finally { await shield(cleanup) }
        }
    } catch e { out.append(e.kind + ":" + string(i)) }
    return out"#,
        r#"    r = await v
    return [r, log]"#,
        "await main()",
    ));
    assert_eq!(v, r##"[["cancelled:1"], ["cleanup"]]"##);
}


#[test]
fn shielded_body_awaiting_spawned_yield_now_after_pending() {
    let v = run_task(&main_scaffold(
        r#"log = []
async function body() {
    await yield_now()
    log.append("body-resumed")
    y = yield_now()
    spawn(y)
    r = await y
    log.append("yield-done")
    return r == none
}"#,
        r#"    sh = shield(body)
    spawn(sh)
    await yield_now()
    await yield_now()
    cancel(sh)
    r = await sh
    return [r, log]"#,
    ));
    assert_eq!(v, r##"[true, ["body-resumed", "yield-done"]]"##);
}


#[test]
fn uncaught_cancellation_at_await_wins_over_child_error_at_close() {
    // The victim is cancelled while suspended awaiting its owned
    // child and does not catch: its abnormal cancelled outcome is
    // frozen at scope close even though the child then throws its
    // own (unobserved) error during teardown.
    let v = run_task(&victim_main_scaffold(
        r#"log = []
async function bad() {
    log.append("bad-start")
    try { await yield_now(); await yield_now() } catch e {
        log.append("bad-caught:" + e.kind)
        throw "child-error"
    }
    return "bad-normal"
}"#,
        r#"    r = await bad()
    return "victim-got:" + string(r)"#,
        r#"    v = victim()
    holder.set(v)
    spawn(v)
    await yield_now()
    await yield_now()
    cancel(v)
    outcome = ""
    try { await v } catch e { outcome = e.kind + "|" + e.message }
    return [outcome, log]"#,
    ));
    assert_eq!(v, r##"["cancelled|task cancelled", ["bad-start", "bad-caught:cancelled"]]"##);
}


/// Cancelling a task suspended at an await wakes
/// it at that await (cached runtime handles in the wake path),
/// the cancellation error is delivered there, and the target's
/// own cached outcome is neither consumed nor corrupted by the
/// cancelled waiter's removal from its waiter list.
#[test]
fn scheduler_157_cancel_suspended_awaiter_preserves_target_outcome() {
    let v = run_task(&victim_main_with_params_scaffold(
        r#"async function gate() {
    await yield_now()
    await yield_now()
    return 7
}"#,
        "g",
        r#"    try { await g } catch e { return "caught:" + e.kind }
    return "not-caught""#,
        r#"    g = gate()
    spawn(g)
    v = victim(g)
    spawn(v)
    await yield_now()
    cancel(v)
    verdict = await v
    gate_result = await g
    return [verdict, gate_result]"#,
    ));
    assert_eq!(v, r##"["caught:cancelled", 7]"##);
}
