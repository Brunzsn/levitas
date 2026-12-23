#![forbid(unsafe_code)]

//! Regression tests for lowering `for ... in enumerate(source)` to
//! counted enumerate iteration:
//! - fused direct binding for `[idx, value]` and nested value subpatterns,
//! - fresh pair-list fallback for non-destructured/complex patterns,
//! - exact values/order/errors for every supported source kind,
//! - snapshot/COW mutation isolation, shadowing/arity/keyword fallback,
//! - pattern failure order, break/continue/finally, cancellation
//!   safepoints, and async suspension/resume state.

use levitas_executor::vm::disasm::{compile_for_disassembly, disassemble_protos};
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let toks = lexer::lex(src).expect("lex");
    parser::parse(toks).expect("parse")
}


fn fmt_global(vm: &Interpreter) -> String {
    match vm.get_global("result") {
        Some(v) => format!("ok:{}", v.repr()),
        None => "ok:none".to_string(),
    }
}

/// Run as an entry module (non-dynamic compilation, so unshadowed
/// `enumerate` loops use the counted opcodes).
fn run_entry(src: &str) -> (Interpreter, String) {
    let stmts = parse(src);
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    let out = match vm.run_parsed_source(&stmts, "enumerate-loop-test") {
        Ok(()) => fmt_global(&vm),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    };
    (vm, out)
}

/// Run through the REPL entry (dynamic compilation), where the loop
/// falls back to the ordinary `enumerate` builtin call. Used as a
/// behavioral oracle for the fused lowering.
fn run_dynamic(src: &str) -> String {
    let stmts = parse(src);
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    match vm.run_repl(&stmts) {
        Ok(_) => fmt_global(&vm),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn check_entry(name: &str, src: &str, expected: &str) {
    let (_vm, actual) = run_entry(src);
    assert_eq!(actual, expected, "case {name}:\nsource:\n{src}");
    let dynamic = run_dynamic(src);
    assert_eq!(dynamic, expected, "dynamic/oracle case {name}:\nsource:\n{src}");
}

#[test]
fn fused_enumerate_values_order_and_patterns_all_kinds() {
    let src = r#"
function p(label, v) { out.append([label, v]) }
out = []
r = []
for [i, x] in enumerate([10, 20, 30]) { r.append([i, x]) }
p("list", r)
r = []
m = {"b": 1, "a": 2, "c": 3}
for [i, k] in enumerate(m) { r.append([i, k]) }
p("map", r)
r = []
for [i, b] in enumerate(b"\x00ab\xff") { r.append([i, b]) }
p("bytes", r)
r = []
for [i, ch] in enumerate("aé€😀b") { r.append([i, ch]) }
p("str", r)
i = 9
x = 9
for [i, x] in enumerate([]) { }
p("empty", [i, x])
r = []
for [idx, [a, b]] in enumerate([[1, 2], [3, 4]]) { r.append([idx, a + b]) }
p("nested", r)
r = []
for [i, x] in (enumerate)([7, 8]) { r.append(i * 10 + x) }
p("parens", r)
r = []
for [i, x] in enumerate([5, 6, 7]) { r.append(x)
i = 99
x = 88 }
p("body_assign", [r, i, x])
r = []
for a in range(2) {
  for [i, x] in enumerate([10, 20]) {
    for [j, y] in enumerate("ab") {
      r.append(a * 1000 + i * 100 + j * 10 + x + length(y))
    }
  }
}
p("nested_loops", r)
result = out
"#;
    let expected = "ok:[[\"list\", [[0, 10], [1, 20], [2, 30]]], [\"map\", [[0, \"b\"], [1, \"a\"], [2, \"c\"]]], [\"bytes\", [[0, 0], [1, 97], [2, 98], [3, 255]]], [\"str\", [[0, \"a\"], [1, \"é\"], [2, \"€\"], [3, \"😀\"], [4, \"b\"]]], [\"empty\", [9, 9]], [\"nested\", [[0, 3], [1, 7]]], [\"parens\", [7, 18]], [\"body_assign\", [[5, 6, 7], 99, 88]], [\"nested_loops\", [11, 21, 121, 131, 1011, 1021, 1121, 1131]]]";
    check_entry("values_order_patterns", src, expected);
}

#[test]
fn snapshot_cow_isolation_all_kinds_and_nested_mutation() {
    let src = r#"
function p(label, v) { out.append([label, v]) }
out = []
xs = [1, 2, 3]
r = []
for [i, x] in enumerate(xs) {
  r.append(x)
  xs.append(9)
  xs[0] = 0
}
p("list", [r, xs])
m = {"a": 1, "b": 2}
seen = []
for [i, k] in enumerate(m) {
  seen.append(k)
  m["z"] = 26
  m = {"q": 0}
}
p("map", [seen, m])
bt = b"ab"
seen = []
for [i, v] in enumerate(bt) {
  seen.append(v)
  bt.append(65)
  bt = b"zz"
}
p("bytes", [seen, bt])
s = "aéb"
seen = []
for [i, ch] in enumerate(s) {
  seen.append(ch)
  s = "z"
}
p("str", [seen, s])
xs = [[1], [2]]
r = []
for [i, v] in enumerate(xs) {
  if i == 0 { xs[1].append(9) }
  r.append(v)
}
p("nested_future", [r, xs])
xs = [[1], [2]]
r = []
for [i, v] in enumerate(xs) {
  xs[0][0] = 7
  r.append(v)
}
p("nested_element", [r, xs])
bt = b"\x01\x02"
r = []
for [i, v] in enumerate(bt) {
  bt[0] = 9
  r.append(v)
}
p("bytes_element", [r, bt])
m = {"a": 1, "b": 2}
r = []
for [i, k] in enumerate(m) {
  m["a"] = 9
  m.clear()
  r.append(k)
}
p("map_clear", [r, m])
result = out
"#;
    let expected = "ok:[[\"list\", [[1, 2, 3], [0, 2, 3, 9, 9, 9]]], [\"map\", [[\"a\", \"b\"], {\"q\": 0}]], [\"bytes\", [[97, 98], b\"zz\"]], [\"str\", [[\"a\", \"é\", \"b\"], \"z\"]], [\"nested_future\", [[[1], [2]], [[1], [2, 9]]]], [\"nested_element\", [[[1], [2]], [[7], [2]]]], [\"bytes_element\", [[1, 2], b\"\\t\\x02\"]], [\"map_clear\", [[\"a\", \"b\"], {}]]]";
    check_entry("snapshot_cow", src, expected);
}

#[test]
fn pair_fallback_preserves_fresh_pair_freshness() {
    let src = r#"
r = []
for pr in enumerate([1, 2]) {
  r.append(pr)
  if pr[0] == 1 { pr.append(99) }
}
result = [r[0], r[1], pr]
"#;
    check_entry("pair_fresh", src, "ok:[[0, 1], [1, 2], [1, 2, 99]]");

    // A second pair variable path: each iteration receives a fresh pair
    // independent of the source list and the other iterations.
    let src2 = r#"
pairs = []
for pr in enumerate([[10], [20]]) {
  pairs.append(pr)
  pr[1].append(7)
}
result = [pairs, pr]
"#;
    check_entry(
        "pair_fresh_nested_value",
        src2,
        "ok:[[[0, [10]], [1, [20]]], [1, [20, 7]]]",
    );
}

#[test]
fn pattern_failure_order_and_state_are_preserved() {
    // Top-level list length mismatch: pair-list fallback reports the
    // exact destructure error at the loop line.
    let src_len = r#"
function f() {
  i = -1
  try { for [i] in enumerate([1, 2]) { } } catch e { return [e.kind, e.message, i] }
}
result = f()
"#;
    check_entry(
        "len_mismatch",
        src_len,
        "ok:[\"value\", \"cannot destructure list of length 2 into 1 names\", -1]",
    );

    // Nested value subpattern failure happens after the index is bound,
    // in the same order as destructuring the full pair list.
    let src_nested = r#"
function f() {
  i = -1
  a = -1
  try { for [i, [a]] in enumerate([[1, 2]]) { } } catch e { return [e.kind, e.message, i, a] }
}
result = f()
"#;
    check_entry(
        "nested_failure_order",
        src_nested,
        "ok:[\"value\", \"cannot destructure list of length 2 into 1 names\", 0, -1]",
    );

    // Index-pattern destructure failure occurs before the value binding
    // (the full pattern fallback path).
    let src_index = r#"
function f() {
  x = -1
  try { for [[a], x] in enumerate([[1, 2]]) { } } catch e { return [e.kind, e.message, x] }
}
result = f()
"#;
    check_entry(
        "index_failure_order",
        src_index,
        "ok:[\"type\", \"cannot destructure 0 (type number) as a list\", -1]",
    );

    // Empty source performs no binding and no pattern failure.
    let src_empty = r#"
i = -1
x = -1
try { for [i] in enumerate([]) { } } catch e { i = 99 }
result = [i, x]
"#;
    check_entry("empty_skips_pattern_errors", src_empty, "ok:[-1, -1]");
}

#[test]
fn shadowing_arity_keyword_and_type_errors_match_exactly() {
    // Local shadowing falls back to an ordinary call.
    let local_shadow = r#"
function custom(xs) { return [[9, 8]] }
function f() {
  enumerate = custom
  r = []
  for [i, x] in enumerate([1, 2]) { r.append([i, x]) }
  return r
}
result = f()
"#;
    check_entry("local_shadow", local_shadow, "ok:[[9, 8]]");

    // Capture shadowing falls back to an ordinary call.
    let capture_shadow = r#"
function outer() {
  enumerate = (xs) => [[5, 4]]
  function inner() {
    r = []
    for [i, x] in enumerate([1, 2]) { r.append([i, x]) }
    return r
  }
  return inner()
}
result = outer()
"#;
    check_entry("capture_shadow", capture_shadow, "ok:[[5, 4]]");

    // Global shadowing falls back to an ordinary call (and the disasm
    // must not contain the fused enumerate opcodes).
    let global_shadow = r#"
function custom(xs) { return [[7, 6]] }
enumerate = custom
r = []
for [i, x] in enumerate([1, 2]) { r.append([i, x]) }
result = r
"#;
    check_entry("global_shadow", global_shadow, "ok:[[7, 6]]");

    // Arity/keyword diagnostics and lines keep the ordinary call path.
    let arity = r#"
function f() { for [i, x] in enumerate([1], 2) { } }
f()
"#;
    let (_vm, out) = run_entry(arity);
    assert_eq!(out, "err:arity:enumerate() expects 1 argument(s), got 2:2");
    assert_eq!(
        run_dynamic(arity),
        "err:arity:enumerate() expects 1 argument(s), got 2:2"
    );

    let keyword = r#"
function f() { for [i, x] in enumerate([1], start=0) { } }
f()
"#;
    let (_vm, out) = run_entry(keyword);
    assert_eq!(
        out,
        "err:arity:enumerate() does not accept keyword arguments:2"
    );
    assert_eq!(
        run_dynamic(keyword),
        "err:arity:enumerate() does not accept keyword arguments:2"
    );

    // Wrong source type: exact message and the enumerate call line (2),
    // not the loop statement line or the argument line.
    let ty = "function f() {\n  for [i, x] in enumerate(\n    5\n  ) { }\n}\nf()\n";
    let (_vm, out) = run_entry(ty);
    assert_eq!(
        out,
        "err:type:enumerate() expects a list, string, map or bytes, got number:2"
    );
    assert_eq!(
        run_dynamic(ty),
        "err:type:enumerate() expects a list, string, map or bytes, got number:2"
    );

    // Unsupported host-ish / scalar kinds keep the builtin type names.
    for (arg, name) in [("true", "bool"), ("none", "none"), ("1.5", "number")] {
        let src = format!("function f() {{ for [i, x] in enumerate({arg}) {{ }} }}\nf()\n");
        let (_vm, out) = run_entry(&src);
        assert_eq!(
            out,
            format!("err:type:enumerate() expects a list, string, map or bytes, got {name}:1")
        );
    }
}

#[test]
fn wildcard_binder_and_function_local_slots() {
    let src = r#"
function f(xs) {
  r = []
  for [_, x] in enumerate(xs) {
    r.append([_, x])
  }
  return [r, _, x]
}
result = f([10, 20])
"#;
    check_entry("wildcard_local", src, "ok:[[[0, 10], [1, 20]], 1, 20]");
}

#[test]
fn break_continue_finally_through_fused_loops() {
    let src = r#"
log = []
for [i, x] in enumerate([1, 2, 3, 4]) {
  try {
    if x == 2 { continue }
    if x == 4 { break }
    log.append([i, x])
  } finally { log.append(100 + i) }
}
result = log
"#;
    check_entry(
        "control_flow",
        src,
        "ok:[[0, 1], 100, 101, [2, 3], 102, 103]",
    );

    // continue inside finally overrides cancellation, then the bottom
    // FOR_ENUMERATE_NEXT safepoint still delivers on the next normal
    // iteration.
    let src_finally_continue = r#"
from std.task import cancel
from std.cell import cell
holder = cell(none)
function loophelper() {
  cancel(holder.get())
  seen = []
  try {
    for [i, x] in enumerate([10, 20, 30]) {
      seen.append(x)
      try { throw "x" } catch e { } finally { if x == 10 { continue } }
    }
  } catch e { return [e.kind, seen, i, x] }
  return "no-cancel"
}
async function victim() { return loophelper() }
async function main() {
  v = victim()
  holder.set(v)
  return await v
}
result = await main()
"#;
    check_entry(
        "finally_continue_override",
        src_finally_continue,
        "ok:[\"cancelled\", [10, 20], 1, 20]",
    );
}

#[test]
fn cancellation_delivers_at_fused_enumerate_backedge() {
    let src = r#"
from std.task import cancel
from std.cell import cell
holder = cell(none)
function loophelper() {
  cancel(holder.get())
  seen = []
  try {
    for [i, x] in enumerate([10, 20, 30]) { seen.append(x) }
  } catch e { return [e.kind, seen, i, x] }
  return "no-cancel"
}
async function victim() { return loophelper() }
async function main() {
  v = victim()
  holder.set(v)
  return await v
}
result = await main()
"#;
    check_entry(
        "backedge_cancel",
        src,
        "ok:[\"cancelled\", [10], 0, 10]",
    );
}

#[test]
fn async_suspension_resumes_fused_enumerate_state() {
    let src = r#"
from std.task import yield_now
async function main() {
  r = []
  for [i, x] in enumerate([1, 2, 3]) {
    await yield_now()
    r.append([i, x])
  }
  xs = [10, 20, 30]
  r2 = []
  for [i, x] in enumerate(xs) {
    await yield_now()
    r2.append(x)
    xs.append(9)
  }
  m = {"a": 1, "b": 2}
  r3 = []
  for [i, k] in enumerate(m) {
    await yield_now()
    r3.append(k)
    m["z"] = 26
  }
  r4 = []
  for [i, ch] in enumerate("aéb") {
    await yield_now()
    r4.append(ch)
  }
  r5 = []
  for [idx, [a, b]] in enumerate([[1, 2], [3, 4]]) {
    await yield_now()
    r5.append([idx, a + b])
  }
  return [r, r2, r3, r4, r5, xs, m]
}
result = await main()
"#;
    check_entry(
        "async_resume",
        src,
        "ok:[[[0, 1], [1, 2], [2, 3]], [10, 20, 30], [\"a\", \"b\"], [\"a\", \"é\", \"b\"], [[0, 3], [1, 7]], [10, 20, 30, 9, 9, 9], {\"a\": 1, \"b\": 2, \"z\": 26}]",
    );
}

#[test]
fn disasm_emits_fused_opcodes_for_direct_and_pair_modes() {
    let section = |src: &str| -> String {
        let stmts = parse(src);
        let (protos, globals) = compile_for_disassembly(&stmts).expect("compile");
        disassemble_protos(&protos, &globals)
    };

    let direct = section(
        "function f(xs) {\n  s = 0\n  for [i, x] in enumerate(xs) { s += x }\n  return s\n}\n",
    );
    assert!(direct.contains("FOR_ENUMERATE_PREPARE"), "{direct}");
    assert!(direct.contains("FOR_ENUMERATE_NEXT"), "{direct}");
    assert!(direct.contains("enumerate=index:"), "{direct}");
    assert!(!direct.contains("FOR_PREPARE"), "{direct}");
    assert!(!direct.contains("FOR_NEXT"), "{direct}");
    assert!(!direct.contains("CALL_STATIC"), "{direct}");

    let nested = section(
        "function f(xs) {\n  s = 0\n  for [i, [a, b]] in enumerate(xs) { s += a + b }\n  return s\n}\n",
    );
    assert!(nested.contains("FOR_ENUMERATE_NEXT"), "{nested}");
    assert!(nested.contains("value:r(base+3)"), "{nested}");
    assert!(nested.contains("BIND_PATTERN"), "{nested}");
    assert!(!nested.contains("CALL_STATIC"), "{nested}");

    let pair = section(
        "function f(xs) {\n  for pr in enumerate(xs) { }\n}\n",
    );
    assert!(pair.contains("FOR_ENUMERATE_PREPARE"), "{pair}");
    assert!(pair.contains("enumerate=pair"), "{pair}");
    assert!(!pair.contains("CALL_STATIC"), "{pair}");

    let pair_complex = section(
        "function f(xs) {\n  for [i] in enumerate(xs) { }\n}\n",
    );
    assert!(pair_complex.contains("enumerate=pair"), "{pair_complex}");
    assert!(pair_complex.contains("BIND_PATTERN"), "{pair_complex}");

    let shadowed = section(
        "enumerate = (xs) => xs\nfunction f(xs) {\n  for [i, x] in enumerate(xs) { }\n}\n",
    );
    assert!(!shadowed.contains("FOR_ENUMERATE_PREPARE"), "{shadowed}");
    assert!(shadowed.contains("CALL"), "{shadowed}");
}
