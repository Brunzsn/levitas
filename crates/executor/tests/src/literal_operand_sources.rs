#![forbid(unsafe_code)]

//! Regression tests for dynamic collection and construct literals:
//! exact left-to-right evaluation/first-error precedence, map key
//! validation and duplicate/first-key folding, construct head/field
//! validation precedence, COW/alias behavior, cycle-collector safety,
//! and capture/import source resolution.

use levitas_executor::Interpreter;
use levitas_syntax::ast::Stmt;

fn parse(src: &str) -> Vec<Stmt> {
    levitas_syntax::parse_source(src).expect("parse")
}

fn run_repr(src: &str) -> String {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    match interp.run_repl(&parse(src)).expect("script should run") {
        Some(v) => v.repr(),
        None => panic!("expected trailing value for source:\n{src}"),
    }
}

fn run_err(src: &str) -> (String, String, usize) {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    match interp.run_repl(&parse(src)) {
        Ok(_) => panic!("expected runtime error for source:\n{src}"),
        Err(e) => (e.kind().to_string(), e.msg().to_string(), e.line()),
    }
}

#[test]
fn mixed_collection_evaluation_order_and_map_key_semantics() {
    let out = run_repr(
        r#"
log = []
function t(v) { log.append(v); return v }
a = 10
xs = [a, t(1), 2, t(3)]
m = {t("k1"): t(4), "two": t(5), t("k1"): t(6)}
[xs, log, m]
"#,
    );
    assert_eq!(
        out,
        "[[10, 1, 2, 3], [1, 3, \"k1\", 4, 5, \"k1\", 6], {\"k1\": 6, \"two\": 5}]"
    );

    // A leading simple source before a side-effecting call must not
    // reorder the call before the source read; the unset read wins.
    let src = r#"
log = []
function t(v) { log.append(v); return v }
function f() {
  try { xs = [unset, t(1)] } catch e { return [e.kind, e.message, log] }
  return none
}
f()
"#;
    assert_eq!(
        run_repr(src),
        "[\"undefined\", \"undefined variable 'unset'\", []]"
    );

    // Pure source-lowered map with a NaN key validates the key before
    // reading the value source (value error must not win).
    let src = r#"
function f() {
  nan = (-1.0) ** 0.5
  m = {nan: unset}
}
f()
"#;
    let key_line = src
        .lines()
        .position(|line| line.contains("{nan: unset}"))
        .unwrap()
        + 1;
    assert_eq!(
        run_err(src),
        (
            "value".to_string(),
            "cannot use NaN as a map key".to_string(),
            key_line
        )
    );

    // Dynamic local key before a side-effecting complex value still
    // validates before the value expression is evaluated.
    let src = r#"
log = []
function t(v) { log.append(v); return v }
function f() {
  nan = (-1.0) ** 0.5
  try { m = {nan: t(1)} } catch e { return [e.kind, e.message, log] }
  return none
}
[f(), log]
"#;
    let uncaught = r#"
log = []
function t(v) { log.append(v); return v }
function f() {
  nan = (-1.0) ** 0.5
  m = {nan: t(1)}
}
f()
"#;
    let key_line = uncaught
        .lines()
        .position(|line| line.contains("{nan: t(1)}"))
        .unwrap()
        + 1;
    assert_eq!(
        run_repr(src),
        "[[\"value\", \"cannot use NaN as a map key\", []], []]"
    );
    assert_eq!(
        run_err(uncaught),
        (
            "value".to_string(),
            "cannot use NaN as a map key".to_string(),
            key_line
        )
    );

    // Dynamic same-type duplicate keys fold with first-occurrence
    // ordering, first-key retention, and last-value replacement; int
    // and float keys remain distinct runtime keys.
    let out = run_repr(
        r#"
function key_kind(k) {
  return type(k)
}
k1 = [1]
k2 = [1]
m = {k1: "a", "mid": "m", k2: "b", 2: "c"}
mixed = {1: "int", 1.0: "float"}
[
  m.get([1]), length(m), m.keys(), key_kind(m.keys()[0]), m.keys()[0] == k1,
  length(mixed), mixed.get(1), mixed.get(1.0),
  key_kind(mixed.keys()[0]), key_kind(mixed.keys()[1])
]
"#,
    );
    assert_eq!(
        out,
        "[\"b\", 3, [[1], \"mid\", 2], \"list\", true, 2, \"int\", \"float\", \"int\", \"float\"]"
    );
}

#[test]
fn construct_validation_precedence_and_error_lines() {
    // Bad non-dotted head error wins before field source read.
    let out = run_repr(
        r#"
function f() {
  h = 5
  try { r = h { x: unset } } catch e { return [e.kind, e.message] }
  return none
}
f()
"#,
    );
    assert_eq!(
        out,
        "[\"type\", \"cannot construct record from 5 (type int)\"]"
    );

    // Enum type as non-dotted head requires a variant before fields.
    let out = run_repr(
        r#"
enum E { V { x } }
function f() {
  e = E
  try { r = e { x: unset } } catch err { return [err.kind, err.message] }
  return none
}
f()
"#,
    );
    assert_eq!(
        out,
        "[\"type\", \"enum type E requires a variant name (write E.V { ... })\"]"
    );

    // Unknown enum variant and record prefix error before field reads.
    let out = run_repr(
        r#"
enum E { V { x } }
record P { x }
function f() {
  out = []
  try { r = E.Nope { x: unset } } catch e { out.append(e.kind + ":" + e.message) }
  try { r = P.Nope { x: unset } } catch e { out.append(e.kind + ":" + e.message) }
  return out
}
f()
"#,
    );
    assert_eq!(
        out,
        "[\"type:enum E has no variant 'Nope'\", \"type:record type P has no variants\"]"
    );

    // Field source/expression errors occur before field-name validation,
    // after earlier field expressions have run.
    let out = run_repr(
        r#"
record P { x, y }
log = []
function t(v) { log.append(v); return v }
function f() {
  if false { u = 1 }
  try { r = P { z: t(1), x: u } } catch e { return [e.kind, e.message] }
  return none
}
[f(), log]
"#,
    );
    assert_eq!(
        out,
        "[[\"undefined\", \"local variable 'u' is used before assignment\"], [1]]"
    );

    // Pure source record validation order: duplicate before unknown
    // per supplied order, then missing in declaration order; error line
    // is the construction line.
    let out = run_repr(
        r#"
record P { x, y }
function f(a, b) {
  out = []
  try { r = P { x: a, x: b } } catch e { out.append(e.kind + ":" + e.message) }
  try { r = P { x: a, z: b } } catch e { out.append(e.kind + ":" + e.message) }
  try { r = P { x: a } } catch e { out.append(e.kind + ":" + e.message) }
  return out
}
f(1, 2)
"#,
    );
    assert_eq!(
        out,
        "[\"value:duplicate field 'x' in record P\", \"key:record P has no field 'z'\", \"value:missing field 'y' for record P\"]"
    );
    let src = "record P { x, y }\nfunction f(a, b) {\n  return P { x: a, z: b }\n}\nf(1, 2)";
    assert_eq!(
        run_err(src),
        ("key".to_string(), "record P has no field 'z'".to_string(), 3)
    );
    let src = "record P { x, y }\nfunction f(a, b) {\n  return P { x: a, x: b }\n}\nf(1, 2)";
    assert_eq!(
        run_err(src),
        (
            "value".to_string(),
            "duplicate field 'x' in record P".to_string(),
            3
        )
    );
    let src = "record P { x, y }\nfunction f(a, b) {\n  return P { x: a }\n}\nf(1, 2)";
    assert_eq!(
        run_err(src),
        (
            "value".to_string(),
            "missing field 'y' for record P".to_string(),
            3
        )
    );

    // Pure dynamic dotted enum field validation order.
    let out = run_repr(
        r#"
enum E { V { x, y } }
function f(a, b) {
  e = E
  out = []
  try { v = e.V { x: a, x: b } } catch err { out.append(err.kind + ":" + err.message) }
  try { v = e.V { x: a, z: b } } catch err { out.append(err.kind + ":" + err.message) }
  try { v = e.V { x: a } } catch err { out.append(err.kind + ":" + err.message) }
  return out
}
f(1, 2)
"#,
    );
    assert_eq!(
        out,
        "[\"value:duplicate field 'x' in variant E.V\", \"type:variant E.V has no field 'z'\", \"value:missing field 'y' for variant E.V\"]"
    );
}

#[test]
fn source_lowered_literals_preserve_cow_alias_and_cycle_safety() {
    let out = run_repr(
        r#"
record P { x, y }
function f() {
  xs = [1]
  r = [xs, xs.append(2)]
  p = P { x: xs, y: xs.append(3) }
  q = [xs, 2]
  q[0].append(9)
  return [r, xs, p, q]
}
f()
"#,
    );
    assert_eq!(
        out,
        "[[[1], none], [1, 2, 3], P { x: [1, 2], y: none }, [[1, 2, 3, 9], 2]]"
    );

    // Cycles through a dynamic literal are collectable (not pinned by
    // compiler metadata/constants).
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let src = r#"
from std.cell import cell
function make_cycle() {
  c = cell(none)
  xs = [c, 1]
  c.set(xs)
}
for i in range(40) { make_cycle() }
"ok"
"#;
    let out = interp
        .run_repl(&parse(src))
        .expect("cycle script should run")
        .expect("trailing value");
    assert_eq!(out.repr(), "\"ok\"");
    let reclaimed = interp.collect_scoped_cycles();
    assert!(
        reclaimed > 0 || interp.scoped_sweep_count() > 0,
        "dynamic literal cycles must be collected"
    );
    assert_eq!(interp.live_cell_count(), 0);
}

#[test]
fn imported_and_captured_sources_resolve_at_runtime() {
    let out = run_repr(
        r#"
from std.math import pi
xs = [pi, 1, pi]
m = {pi: 2, "k": pi}
[length(xs), xs[0] > 3.0, m[pi], m["k"] > 3.0]
"#,
    );
    assert_eq!(out, "[3, true, 2, true]");

    let out = run_repr(
        r#"
function make(a) {
  return () => [a, 1]
}
f = make(7)
f()
"#,
    );
    assert_eq!(out, "[7, 1]");
}

#[test]
fn isolate_spawn_rebuilds_operand_source_literals() {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let src = r#"
from std.isolate import spawn
async function child(x) {
  return [x, 1, {"k": x}]
}
async function main() {
  a = await spawn(child, 5)
  a[0] = 9
  b = await spawn(child, 5)
  return [a, b]
}
await main()
"#;
    let out = interp
        .run_repl(&parse(src))
        .expect("isolate script should run")
        .expect("trailing value");
    assert_eq!(out.repr(), "[[9, 1, {\"k\": 5}], [5, 1, {\"k\": 5}]]");
}

#[test]
fn source_lowered_value_types_remain_exact() {
    // Ensure Value::map duplicate/first-key behavior and record/enum
    // construction still produce ordinary COW values.
    let out = run_repr(
        r#"
record P { x }
enum E { V { x } }
p = P { x: [1, 2] }
e = E.V { x: [3, 4] }
p.x.append(9)
[p, e, type(p), type(e)]
"#,
    );
    assert_eq!(
        out,
        "[P { x: [1, 2, 9] }, E.V { x: [3, 4] }, \"P\", \"E\"]"
    );
}