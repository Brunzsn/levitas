use super::*;


#[test]
fn cancel_argument_type_errors_and_unstarted_never_runs() {
    let v = run_task(r#"
log = []
msgs = []
function mark(v) { log.append(v); return v }
async function w(a, d = mark("default")) { log.append("body"); return a }
try { cancel(5) } catch e { msgs.append(e.kind + "|" + e.message) }
try { cancel("s") } catch e { msgs.append(e.kind + "|" + e.message) }
t = w(1)
r = cancel(t)
outcome = ""
try { await t } catch e { outcome = e.kind + "|" + e.message }
outcome2 = ""
try { await t } catch e { outcome2 = e.kind + "|" + e.message }
try { spawn(t) } catch e { msgs.append(e.kind + "|" + e.message) }
again = cancel(t)
[r == none, again == none, outcome, outcome2, msgs, log]
"#);
    assert_eq!(
        v,
        "[true, true, \"cancelled|task cancelled\", \"cancelled|task cancelled\", [\"type|std.task.cancel() argument must be a task, got int\", \"type|std.task.cancel() argument must be a task, got string\", \"task|task has already completed\"], []]"
    );
}


#[test]
fn function_call_boundary_safepoint_and_async_creation_allowed() {
    let v = run_task(&victim_scaffold(
            "",
            r#"log = []
function helper() { log.append("helper-ran"); return 1 }
async function asyncfn() { log.append("async-ran"); return 2 }"#,
            r#"out = []
    try {
        cancel(h)
        x = helper()
        out.append("after-call")
    } catch e {
        out.append(e.kind + ":" + e.message)
    }
    t2 = asyncfn()
    out.append(type(t2))
    return out"#,
            r#"r = await v
    return [r, log]"#,
            "await main()",
        ));
    assert_eq!(v, "[[\"cancelled:task cancelled\", \"task\"], []]");
}


#[test]
fn host_context_call_sync_boundary_and_async_lazy() {
    let v = run_task(&victim_scaffold(
            "from myapp.rt import call1",
            r#"log = []
function syncfn(x) { log.append("sync-ran"); return x + 1 }
async function asyncfn(x) { log.append("async-ran"); return x }"#,
            r#"out = []
    t = call1(asyncfn, 1)
    out.append(type(t))
    cancel(h)
    try {
        r = call1(syncfn, 41)
        out.append("call:" + string(r))
    } catch e {
        out.append(e.kind + ":" + e.message)
    }
    return out"#,
            r#"r = await v
    return [r, log]"#,
            "await main()",
        ));
    assert_eq!(v, "[[\"task\", \"cancelled:task cancelled\"], []]");
}


#[test]
fn nested_sync_helper_loop_safepoint() {
    let v = run_task(&victim_main_scaffold(
        r#"
function loophelper() {
    cancel(holder.get())
    i = 0
    try {
        while i < 100 { i = i + 1 }
    } catch e {
        return e.kind + ":" + string(i)
    }
    return "no-cancel"
}"#,
        "    return loophelper()",
        r#"    v = victim()
    holder.set(v)
    return await v"#,
    ));
    assert_eq!(v, "\"cancelled:1\"");
}


#[test]
fn sync_native_callback_cancels_observed_at_next_point_or_check() {
    let v = run_task(&main_scaffold(
        r#"from myapp.rt import call1, call1_check
log = []
function helper(x) {
    log.append("helper:" + string(x))
    cancel(holder.get())
    return x + 1
}
async function victim_plain() {
    out = []
    try {
        r = call1(helper, 41)
        out.append("native-returned:" + string(r))
        i = 0
        while i < 100 { i = i + 1 }
    } catch e { out.append(e.kind + ":" + string(i)) }
    return out
}
async function victim_check() {
    out = []
    try {
        r = call1_check(helper, 1)
        out.append("native-returned:" + string(r))
    } catch e { out.append("native-check:" + e.kind + ":" + e.message) }
    return out
}"#,
        r#"    out = []
    v = victim_plain()
    holder.set(v)
    out.append(await v)
    v = victim_check()
    holder.set(v)
    out.append(await v)
    return [out, log]"#,
    ));
    assert_eq!(v, r##"[[["native-returned:42", "cancelled:1"], ["native-check:cancelled:task cancelled"]], ["helper:41", "helper:1"]]"##);
}

#[test]
fn cached_fast_call_observes_cancellation_safepoint() {
    let v = run_task(
        r#"
function helper() { return 1 }
async function victim() {
    x = helper()
    cancel(holder.get())
    y = helper()
    return "survived"
}
v = victim()
holder.set(v)
out = ""
try { out = await v } catch e { out = e.kind + ":" + e.message }
out
"#,
    );
    assert_eq!(v, "\"cancelled:task cancelled\"");
}
