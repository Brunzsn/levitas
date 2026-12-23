#![forbid(unsafe_code)]

//! Regression tests for operand-source lowering of dynamic collection
//! and construct literals (#183): structural bytecode shape, exact
//! left-to-right evaluation/first-error precedence, map key validation
//! and duplicate/first-key folding, construct head/field validation
//! precedence, COW/alias behavior, cycle-collector safety, and capture/
//! import source resolution.

use levitas_executor::Interpreter;
use levitas_executor::vm::Proto;
use levitas_executor::vm::bytecode::{
    ConstructHead, OP_CLEAR_TEMPS, OP_CONSTRUCT, OP_CONSTRUCT_CHECK, OP_CONSTRUCT_PREPARE,
    OP_LOAD_CAPTURE, OP_LOAD_CONST, OP_LOAD_GLOBAL, OP_LOAD_LOCAL, OP_MAKE_LIST,
    OP_MAKE_LIST_SRC, OP_MAKE_MAP_SRC, OP_VALIDATE_MAP_KEY, OP_WIDE, OperandSource,
};
use levitas_executor::vm::disasm::compile_for_disassembly;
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

fn proto_named<'a>(protos: &'a [std::rc::Rc<Proto>], name: &str) -> &'a Proto {
    protos
        .iter()
        .find(|p| p.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("missing proto {name}"))
}

fn compact_insns(proto: &Proto) -> Vec<(u8, u32, u32, u32)> {
    assert!(
        !proto
            .code
            .iter()
            .any(|&w| (w & 0xFF) as u8 == OP_WIDE),
        "structural fixture unexpectedly emitted WIDE"
    );
    proto
        .code
        .iter()
        .map(|&w| {
            (
                (w & 0xFF) as u8,
                (w >> 8) & 0xFF,
                (w >> 16) & 0xFF,
                (w >> 24) & 0xFF,
            )
        })
        .collect()
}

fn assert_no_temp_loads_or_clears(proto: &Proto, label: &str) {
    let ins = compact_insns(proto);
    for bad in [
        OP_LOAD_LOCAL,
        OP_LOAD_GLOBAL,
        OP_LOAD_CONST,
        OP_LOAD_CAPTURE,
        OP_CLEAR_TEMPS,
    ] {
        assert!(
            !ins.iter().any(|&(op, ..)| op == bad),
            "{label}: unexpected temp load/clear op {bad} in {ins:?}"
        );
    }
}

#[test]
fn pure_literals_lower_to_operand_sources_without_temps() {
    let src = r#"
record Point { x, y }
enum Expr { Num { value } }
function pure_list(a, b) { r = [a, b, 3]; return r }
function pure_map(a, b) { r = {a: b, "k": a}; return r }
function pure_record(x, y) { r = Point { x: x, y: y }; return r }
function pure_enum(value) { r = Expr.Num { value: value }; return r }
function capture_list(a) {
  function inner() { r = [a, 1]; return r }
  return inner
}
function mixed_list(a, f) { return [a, f()] }
function trailing_list(f, a) { return [f(), a, 2] }
function mixed_map(k, f) { return {k: f()} }
function mixed_record(a, f) { return Point { x: a, y: f() } }
function trailing_record(f, a) { return Point { y: f(), x: a } }
"#;
    let stmts = parse(src);
    let (protos, _globals) = compile_for_disassembly(&stmts).expect("compile");

    // List: all simple sources defer; no element LOAD_* or clear.
    let pure_list = proto_named(&protos, "pure_list");
    assert_no_temp_loads_or_clears(pure_list, "pure_list");
    assert_eq!(pure_list.max_registers, pure_list.local_count);
    let list_ins = compact_insns(pure_list);
    assert_eq!(
        list_ins
            .iter()
            .filter(|&&(op, ..)| op == OP_MAKE_LIST_SRC)
            .count(),
        1
    );
    assert_eq!(pure_list.list_srcs.len(), 1);
    let list_items = &pure_list.list_srcs[0].items;
    assert_eq!(list_items.len(), 3);
    assert!(matches!(list_items[0], OperandSource::Local { .. }));
    assert!(matches!(list_items[1], OperandSource::Local { .. }));
    assert!(matches!(list_items[2], OperandSource::Const(_)));

    // Map: simple local key/value and constant key stay in metadata;
    // dynamic keys carry runtime validation; no temp loads/clear.
    let pure_map = proto_named(&protos, "pure_map");
    assert_no_temp_loads_or_clears(pure_map, "pure_map");
    assert_eq!(pure_map.max_registers, pure_map.local_count);
    let map_ins = compact_insns(pure_map);
    assert_eq!(
        map_ins
            .iter()
            .filter(|&&(op, ..)| op == OP_MAKE_MAP_SRC)
            .count(),
        1
    );
    assert!(!map_ins.iter().any(|&(op, ..)| op == OP_VALIDATE_MAP_KEY));
    assert_eq!(pure_map.map_srcs.len(), 1);
    let entries = &pure_map.map_srcs[0].entries;
    assert_eq!(entries.len(), 2);
    assert!(matches!(entries[0].key, OperandSource::Local { .. }));
    assert!(entries[0].validate_key);
    assert!(matches!(entries[0].value, OperandSource::Local { .. }));
    assert!(matches!(entries[1].key, OperandSource::Const(_)));
    assert!(!entries[1].validate_key);
    assert!(matches!(entries[1].value, OperandSource::Local { .. }));

    // Record: simple head resolves from metadata and fields are direct
    // locals; no CONSTRUCT_CHECK/PREPARE or temp loads.
    let pure_record = proto_named(&protos, "pure_record");
    assert_no_temp_loads_or_clears(pure_record, "pure_record");
    assert_eq!(pure_record.max_registers, pure_record.local_count);
    let record_ins = compact_insns(pure_record);
    assert_eq!(
        record_ins
            .iter()
            .filter(|&&(op, ..)| op == OP_CONSTRUCT)
            .count(),
        1
    );
    assert!(!record_ins
        .iter()
        .any(|&(op, ..)| matches!(op, OP_CONSTRUCT_CHECK | OP_CONSTRUCT_PREPARE)));
    assert_eq!(pure_record.constructs.len(), 1);
    assert!(matches!(
        pure_record.constructs[0].head,
        ConstructHead::Source(OperandSource::Global { .. })
    ));
    let record_fields = &pure_record.constructs[0].fields;
    assert_eq!(record_fields.len(), 2);
    assert!(matches!(record_fields[0].source, OperandSource::Local { .. }));
    assert!(matches!(record_fields[1].source, OperandSource::Local { .. }));

    // Dotted enum head: root/variant resolve directly at OP_CONSTRUCT;
    // no CONSTRUCT_PREPARE or temp loads.
    let pure_enum = proto_named(&protos, "pure_enum");
    assert_no_temp_loads_or_clears(pure_enum, "pure_enum");
    assert_eq!(pure_enum.max_registers, pure_enum.local_count);
    let enum_ins = compact_insns(pure_enum);
    assert!(!enum_ins.iter().any(|&(op, ..)| op == OP_CONSTRUCT_PREPARE));
    assert_eq!(pure_enum.constructs.len(), 1);
    match &pure_enum.constructs[0].head {
        ConstructHead::Dotted {
            root,
            steps,
            last,
            ..
        } => {
            assert!(matches!(root, OperandSource::Global { .. }));
            assert!(steps.is_empty());
            assert_eq!(last, "Num");
        }
        other => panic!("expected dotted source head, got {other:?}"),
    }
    assert!(matches!(
        pure_enum.constructs[0].fields[0].source,
        OperandSource::Local { .. }
    ));

    // Capture elements defer without LOAD_CAPTURE.
    let capture_proto = protos
        .iter()
        .find(|p| !p.capture_names.is_empty() && !p.list_srcs.is_empty())
        .expect("closure proto with captured list source");
    assert_no_temp_loads_or_clears(capture_proto, "capture_list");
    assert_eq!(capture_proto.max_registers, capture_proto.local_count);
    let cap_items = &capture_proto.list_srcs[0].items;
    assert_eq!(cap_items.len(), 2);
    assert!(matches!(cap_items[0], OperandSource::Capture { .. }));
    assert!(matches!(cap_items[1], OperandSource::Const(_)));

    // Mixed list: a simple local before a call falls back to a temp in
    // order; all-fallback lists keep the legacy contiguous-register
    // MAKE_LIST fast form.
    let mixed_list = proto_named(&protos, "mixed_list");
    let mixed_ins = compact_insns(mixed_list);
    assert!(mixed_ins.iter().any(|&(op, ..)| op == OP_LOAD_LOCAL));
    assert!(mixed_ins.iter().any(|&(op, ..)| op == OP_MAKE_LIST));
    assert!(mixed_list.list_srcs.is_empty());

    let trailing_list = proto_named(&protos, "trailing_list");
    let tl_ins = compact_insns(trailing_list);
    assert!(!tl_ins.iter().any(|&(op, ..)| op == OP_LOAD_LOCAL));
    assert!(!tl_ins.iter().any(|&(op, ..)| op == OP_LOAD_CONST));
    let tl_items = &trailing_list.list_srcs[0].items;
    assert!(matches!(tl_items[0], OperandSource::Reg(_)));
    assert!(matches!(tl_items[1], OperandSource::Local { .. }));
    assert!(matches!(tl_items[2], OperandSource::Const(_)));

    // Mixed map: key before a complex value stays a temp + explicit
    // validation; trailing simple fields defer.
    let mixed_map = proto_named(&protos, "mixed_map");
    let mm_ins = compact_insns(mixed_map);
    assert!(mm_ins.iter().any(|&(op, ..)| op == OP_LOAD_LOCAL));
    assert!(mm_ins.iter().any(|&(op, ..)| op == OP_VALIDATE_MAP_KEY));
    let mm_entry = &mixed_map.map_srcs[0].entries[0];
    assert!(matches!(mm_entry.key, OperandSource::Reg(_)));
    assert!(!mm_entry.validate_key);
    assert!(matches!(mm_entry.value, OperandSource::Reg(_)));

    // Mixed constructs fall back to a head temp and fallback field
    // temps, while a trailing simple field lowers to metadata.
    let mixed_record = proto_named(&protos, "mixed_record");
    assert!(matches!(
        mixed_record.constructs[0].head,
        ConstructHead::Value(_)
    ));
    assert!(mixed_record
        .constructs[0]
        .fields
        .iter()
        .all(|f| matches!(f.source, OperandSource::Reg(_))));

    let trailing_record = proto_named(&protos, "trailing_record");
    assert!(matches!(
        trailing_record.constructs[0].head,
        ConstructHead::Value(_)
    ));
    assert!(matches!(
        trailing_record.constructs[0].fields[0].source,
        OperandSource::Reg(_)
    ));
    assert!(matches!(
        trailing_record.constructs[0].fields[1].source,
        OperandSource::Local { .. }
    ));
    let tr_ins = compact_insns(trailing_record);
    assert!(tr_ins
        .iter()
        .any(|&(op, ..)| matches!(op, OP_CONSTRUCT_CHECK | OP_CONSTRUCT)));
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

    // Dynamic duplicate keys fold with first-key retention and last
    // value, preserving insertion order and key subtype.
    let out = run_repr(
        r#"
function key_kind(k) {
  try { k + 9223372036854775807; return "float" } catch e { return "int" }
}
k1 = 1
k2 = 1.0
m = {k1: "a", k2: "b", 2: "c"}
[m.get(1), length(m), m.keys(), key_kind(m.keys()[0])]
"#,
    );
    assert_eq!(out, "[\"b\", 2, [1, 2], \"int\"]");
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
        "[\"type\", \"cannot construct record from 5 (type number)\"]"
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
[length(xs), xs[0] > 3, m[pi], m["k"] > 3]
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
