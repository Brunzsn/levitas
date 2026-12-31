#![forbid(unsafe_code)]

//! Constant-folding regressions for all-literal list/map containers:
//! structural core bytecode lowering, COW/alias isolation, map key semantics,
//! SharedConstant/SharedCoreProto round-trips, isolate program sharing, REPL
//! recompilation, cycle-collector non-interference, and wide constants.

use std::rc::Rc;

use levitas_core::Number;
use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_executor::vm::bytecode::core::{CoreProto, WIDE_OPCODE};
use levitas_executor::vm::bytecode::core_isa::CoreOp;
use levitas_executor::vm::bytecode::SharedConstant;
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
    let res = interp.run_repl(&parse(src));
    match res {
        Ok(_) => panic!("expected runtime error for source:\n{src}"),
        Err(e) => (e.kind().to_string(), e.msg().to_string(), e.line()),
    }
}

fn proto_named<'a>(protos: &'a [Rc<CoreProto>], name: &str) -> &'a CoreProto {
    protos
        .iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("missing proto {name}"))
}

fn has_op(proto: &CoreProto, op: CoreOp) -> bool {
    proto
        .decode()
        .filter_map(Result::ok)
        .any(|inst| inst.op == op)
}

fn assert_exact_value(a: &Value, b: &Value) {
    match (a, b) {
        (Value::Number(Number::Int(x)), Value::Number(Number::Int(y))) => assert_eq!(x, y),
        (Value::Number(Number::Float(x)), Value::Number(Number::Float(y))) => {
            assert_eq!(x.to_bits(), y.to_bits());
        }
        (Value::List(x), Value::List(y)) => {
            assert_eq!(x.len(), y.len());
            for (a, b) in x.iter().zip(y.iter()) {
                assert_exact_value(a, b);
            }
        }
        (Value::Map(x), Value::Map(y)) => {
            let xp = x.pairs();
            let yp = y.pairs();
            assert_eq!(xp.len(), yp.len());
            for ((ak, av), (bk, bv)) in xp.iter().zip(yp.iter()) {
                assert_exact_value(ak, bk);
                assert_exact_value(av, bv);
            }
        }
        _ => assert_eq!(a, b),
    }
}

#[test]
fn all_constant_containers_emit_single_load_const() {
    let src = r#"
function list_loop(n) {
  i = 0
  x = none
  while i < n {
    x = [1, 2, 3, 4, 5, 6, 7, 8]
    i += 1
  }
  return x
}
function map_loop(n) {
  i = 0
  m = none
  while i < n {
    m = {"a": 1, "b": 2, "c": 3, "d": 4}
    i += 1
  }
  return m
}
function containers() {
  a = []
  b = {}
  c = [1, [2, 3], {"k": b"xy", "s": "str"}, {}, []]
  return c
}
function dynamic(xs) {
  a = [xs, 1]
  m = {"k": xs, "n": 2}
  return [a, m]
}
function dynamic_key(xs) {
  m = {xs: 1}
  return m
}
"#;
    let stmts = parse(src);
    let (protos, _globals) = compile_for_disassembly(&stmts).expect("compile");

    // List loop: the folded list is a constant loaded by LOAD_CONST; no
    // per-element list construction or validation remains at runtime.
    let list_loop = proto_named(&protos, "list_loop");
    assert!(!has_op(list_loop, CoreOp::MakeList));
    assert!(!has_op(list_loop, CoreOp::MakeMap));
    assert!(!has_op(list_loop, CoreOp::ValidateMapKey));
    let list_idx = list_loop
        .constants
        .iter()
        .position(|v| matches!(v, Value::List(items) if items.len() == 8 && items[0] == Value::int(1) && items[7] == Value::int(8)))
        .expect("folded list constant");
    assert!(
        list_loop
            .decode()
            .filter_map(Result::ok)
            .any(|inst| inst.op == CoreOp::LoadConst && inst.b as usize == list_idx),
        "loop body must load the folded list constant"
    );

    // Map loop: the folded map is a constant loaded by LOAD_CONST; no
    // per-key map construction or validation remains at runtime.
    let map_loop = proto_named(&protos, "map_loop");
    assert!(!has_op(map_loop, CoreOp::MakeList));
    assert!(!has_op(map_loop, CoreOp::MakeMap));
    assert!(!has_op(map_loop, CoreOp::ValidateMapKey));
    let map_idx = map_loop
        .constants
        .iter()
        .position(|v| matches!(v, Value::Map(m) if m.len() == 4 && m.pairs()[0].0 == Value::str("a") && m.pairs()[3].0 == Value::str("d")))
        .expect("folded map constant");
    assert!(
        map_loop
            .decode()
            .filter_map(Result::ok)
            .any(|inst| inst.op == CoreOp::LoadConst && inst.b as usize == map_idx),
        "loop body must load the folded map constant"
    );

    // Empty and nested containers fold into constant-pool entries with no
    // runtime construction or map-key validation.
    let containers = proto_named(&protos, "containers");
    assert!(!has_op(containers, CoreOp::MakeList));
    assert!(!has_op(containers, CoreOp::MakeMap));
    assert!(!has_op(containers, CoreOp::ValidateMapKey));
    assert!(containers
        .constants
        .iter()
        .any(|v| matches!(v, Value::List(v) if v.is_empty())));
    assert!(containers
        .constants
        .iter()
        .any(|v| matches!(v, Value::Map(m) if m.is_empty())));
    assert!(containers.constants.iter().any(|v| matches!(
        v,
        Value::List(items)
            if items.len() >= 3
                && matches!(&items[1], Value::List(v) if v.as_slice() == [Value::int(2), Value::int(3)])
                && matches!(&items[2], Value::Map(_))
    )));

    // Non-constant elements keep runtime MAKE_LIST/MAKE_MAP lowering.
    let dynamic = proto_named(&protos, "dynamic");
    assert!(has_op(dynamic, CoreOp::MakeList));
    assert!(has_op(dynamic, CoreOp::MakeMap));
    assert!(dynamic.constants.iter().all(|v| !matches!(v, Value::List(_) | Value::Map(_))));

    // A non-constant map key still gets runtime validation.
    let dynamic_key = proto_named(&protos, "dynamic_key");
    assert!(has_op(dynamic_key, CoreOp::MakeMap));
    assert!(has_op(dynamic_key, CoreOp::ValidateMapKey));
}

#[test]
fn cow_and_alias_isolation_for_folded_literals() {
    let out = run_repr(r#"
function make_list() { return [3, 1, 2] }
function make_map() { return {"a": 1, "b": 2} }
function make_nested() { return [[1, 2], {"x": [3, 4]}, []] }

a = make_list()
a.append(9)
a[0] = 7
a.sort()
b = make_list()

m = make_map()
m.set("c", 3)
m["a"] = 10
m.remove("b")
m2 = make_map()

n = make_nested()
n[0].append(5)
n[1]["x"][0] = 9
n2 = make_nested()

alias = make_list()
alias2 = alias
alias2.append(100)

[a, b, m, m2, n, n2, alias, alias2]
"#);
    assert_eq!(
        out,
        "[[1, 2, 7, 9], [3, 1, 2], {\"a\": 10, \"c\": 3}, {\"a\": 1, \"b\": 2}, [[1, 2, 5], {\"x\": [9, 4]}, []], [[1, 2], {\"x\": [3, 4]}, []], [3, 1, 2], [3, 1, 2, 100]]"
    );
}

#[test]
fn constant_default_parameters_share_cow_templates() {
    let out = run_repr(r#"
function defaults(xs = [1, 2], m = {"a": 1}) {
  return [xs, m]
}
function mutate_defaults(xs = [1], m = {}) {
  xs.append(2)
  m.set("x", 1)
  return [xs, m]
}
a = defaults()
b = defaults()
a[0].append(3)
a[1].set("b", 2)
[a, b, defaults(), mutate_defaults(), mutate_defaults()]
"#);
    assert_eq!(
        out,
        "[[[1, 2, 3], {\"a\": 1, \"b\": 2}], [[1, 2], {\"a\": 1}], [[1, 2], {\"a\": 1}], [[1, 2], {\"x\": 1}], [[1, 2], {\"x\": 1}]]"
    );
}

#[test]
fn map_duplicate_first_key_retention_and_insertion_order() {
    let out = run_repr(r#"
function key_kind(k) {
  return type(k)
}
dup1 = {"k": "a", 1: "first", "mid": "m", "k": "b", 1: "last", "z": "c"}
dup2 = {1.0: "first", 1.0: "last"}
mixed = {1: "int", 1.0: "float", 2: "c"}
order_a = {"x": 1, "y": 2, "z": 3}
order_b = {"y": 2, "z": 3, "x": 1}
[
  length(dup1), dup1.keys(), dup1.get("k"), dup1.get(1),
  dup1.keys()[0] == "k", dup1.keys()[1] == 1,
  length(dup2), dup2.keys(), dup2.get(1.0), key_kind(dup2.keys()[0]),
  length(mixed), mixed.get(1), mixed.get(1.0), mixed.keys(),
  key_kind(mixed.keys()[0]), key_kind(mixed.keys()[1]),
  [order_a.keys(), order_b.keys()]
]
"#);
    assert_eq!(
        out,
        "[4, [\"k\", 1, \"mid\", \"z\"], \"b\", \"last\", true, true, 1, [1], \"last\", \"float\", 3, \"int\", \"float\", [1, 1, 2], \"int\", \"float\", [[\"x\", \"y\", \"z\"], [\"y\", \"z\", \"x\"]]]"
    );
}

#[test]
fn map_nan_key_fallback_keeps_exact_error_and_side_effect_order() {
    // All-constant map with a NaN key must fall back to the runtime
    // validation path, reporting the key expression's line (line 2),
    // not the map literal's opening line (line 1).
    let src_all_const = "m = {\n  (-1.0) ** 0.5: 1\n}\n";
    assert_eq!(
        run_err(src_all_const),
        ("value".to_string(), "cannot use NaN as a map key".to_string(), 2)
    );

    // Non-constant value with a NaN key: validation must run before the
    // value expression, so t(1) is never called; the error line is still
    // the key expression's line (line 4).
    let src_side_effect = "log = []\nfunction t(v) { log.append(v); return v }\nm = {\n  (-1.0) ** 0.5: t(1)\n}\n";
    assert_eq!(
        run_err(src_side_effect),
        ("value".to_string(), "cannot use NaN as a map key".to_string(), 4)
    );
    let caught = "log = []\nfunction t(v) { log.append(v); return v }\nr = none\ntry {\n  m = {\n    (-1.0) ** 0.5: t(1)\n  }\n} catch e {\n  r = [e.kind, e.message]\n}\n[r, log]\n";
    assert_eq!(run_repr(caught), "[[\"value\", \"cannot use NaN as a map key\"], []]");

    // Non-foldable map values still evaluate strictly left-to-right
    // (key, validation, value per pair) with duplicate folding afterward.
    let src_order = r#"
log = []
function t(v) { log.append(v); return v }
m = {t("k1"): t(1), t("k2"): t(2), t("k1"): t(3)}
[log, m]
"#;
    assert_eq!(run_repr(src_order), "[[\"k1\", 1, \"k2\", 2, \"k1\", 3], {\"k1\": 3, \"k2\": 2}]");
}

#[test]
fn container_constant_pool_preserves_number_subtype_and_map_order() {
    let out = run_repr(r#"
function kind_number(k) {
  return type(k)
}
a = [1]
b = [1.0]
c = {"x": 1, "y": 2}
d = {"y": 2, "x": 1}
e = {1: "v"}
f = {1.0: "v"}
[kind_number(a[0]), kind_number(b[0]), c.keys(), d.keys(), kind_number(e.keys()[0]), kind_number(f.keys()[0])]
"#);
    assert_eq!(
        out,
        "[\"int\", \"float\", [\"x\", \"y\"], [\"y\", \"x\"], \"int\", \"float\"]"
    );
}

#[test]
fn shared_constant_and_shared_proto_roundtrip_nested_containers() {
    let nan = f64::from_bits(0x7ff8_0000_0000_0042);
    let inner_map = Value::map(vec![
        (
            Value::bytes(vec![0, 1, 255]),
            Value::list(vec![Value::int(7), Value::float(-0.0), Value::str("inner")]),
        ),
        (
            Value::str("nested"),
            Value::map(vec![(Value::float(1.5), Value::bytes(vec![b'A', b'B']))]).unwrap(),
        ),
    ])
    .unwrap();
    let value = Value::list(vec![
        Value::None,
        Value::Bool(true),
        Value::int(-5),
        Value::float(2.5),
        Value::float(nan),
        Value::str("hello"),
        Value::bytes(vec![0, 0x7F, 0xFF]),
        inner_map,
        Value::list(vec![]),
        Value::map(vec![]).unwrap(),
    ]);
    let shared = SharedConstant::from_value(&value);
    match &shared {
        SharedConstant::List(items) => {
            assert!(matches!(items.get(7), Some(SharedConstant::Map(_))));
            assert!(matches!(items.get(8), Some(SharedConstant::List(v)) if v.is_empty()));
            assert!(matches!(items.get(9), Some(SharedConstant::Map(v)) if v.is_empty()));
        }
        other => panic!("expected List, got {other:?}"),
    }
    let rebuilt = shared.to_value();
    assert_exact_value(&value, &rebuilt);
    assert_eq!(value.repr(), rebuilt.repr());

    // Compiled core proto constants survive SharedCoreProto conversion and
    // rebuild.
    let src = r#"
function containers() {
  xs = [1, [2, 3], {"k": b"xy", "s": "str", "empty": []}, {}, [4.5]]
  m = {"first": [1, 2], "second": {"nested": b"AB", "text": "z"}}
  return [xs, m]
}
"#;
    let stmts = parse(src);
    let (protos, _globals) = compile_for_disassembly(&stmts).expect("compile");
    let proto = proto_named(&protos, "containers");
    assert!(proto.constants.iter().any(|v| matches!(v, Value::List(_))));
    assert!(proto.constants.iter().any(|v| matches!(v, Value::Map(_))));
    let shared_proto = proto.to_shared();
    assert!(shared_proto.constants.iter().any(|c| matches!(c, SharedConstant::List(_))));
    assert!(shared_proto.constants.iter().any(|c| matches!(c, SharedConstant::Map(_))));
    let rebuilt_proto = CoreProto::from_shared(shared_proto.clone());
    assert_eq!(rebuilt_proto.constants.len(), proto.constants.len());
    for (a, b) in proto.constants.iter().zip(rebuilt_proto.constants.iter()) {
        assert_exact_value(a, b);
        assert_eq!(a.repr(), b.repr());
    }
    assert_eq!(rebuilt_proto.code, proto.code);
}

#[test]
fn isolate_spawn_rebuilds_folded_literals_and_transfer_stays_isolated() {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let src = r#"
from std.isolate import spawn
function payload() {
  return [1, "s", b"AB", [2, {"k": b"CD"}], {"x": [3, 4]}, [], {}]
}
function child_work() {
  xs = [1, 2, 3]
  m = {"a": [4, 5], "b": b"xy"}
  xs.append(99)
  xs[0] = 7
  m["a"].append(6)
  m.set("c", "z")
  return [xs, m, payload()]
}
function mutate_args(xs, m) {
  xs.append(9)
  m.set("n", 1)
  return [xs, m]
}
async function main() {
  child = await spawn(child_work)
  parent = payload()
  parent[0] = 42
  arg_list = [1, 2]
  arg_map = {"a": [3, 4]}
  arg_child = await spawn(mutate_args, arg_list, arg_map)
  return [child, parent, payload(), arg_child, [arg_list, arg_map]]
}
await main()
"#;
    let out = interp
        .run_repl(&parse(src))
        .expect("isolate script should run")
        .expect("trailing value")
        .repr();
    let payload = "[1, \"s\", b\"AB\", [2, {\"k\": b\"CD\"}], {\"x\": [3, 4]}, [], {}]";
    let expected = format!(
        "[[[7, 2, 3, 99], {{\"a\": [4, 5, 6], \"b\": b\"xy\", \"c\": \"z\"}}, {payload}], [42, \"s\", b\"AB\", [2, {{\"k\": b\"CD\"}}], {{\"x\": [3, 4]}}, [], {{}}], {payload}, [[1, 2, 9], {{\"a\": [3, 4], \"n\": 1}}], [[1, 2], {{\"a\": [3, 4]}}]]"
    );
    assert_eq!(out, expected);
}

#[test]
fn repl_recompilation_keeps_folded_templates_isolated() {
    let mut interp = Interpreter::new();
    let run = |interp: &mut Interpreter, src: &str| -> String {
        interp
            .run_repl(&parse(src))
            .expect("repl chunk should run")
            .map(|v| v.repr())
            .unwrap_or_else(|| "none".to_string())
    };
    assert_eq!(
        run(&mut interp, "function make() { return [1, [2, 3], {\"k\": b\"v\"}] }\nmake()"),
        "[1, [2, 3], {\"k\": b\"v\"}]"
    );
    assert_eq!(
        run(
            &mut interp,
            "xs = make()\nxs[0] = 9\nxs[1].append(4)\nxs[2].set(\"n\", 5)\n[xs, make()]"
        ),
        "[[9, [2, 3, 4], {\"k\": b\"v\", \"n\": 5}], [1, [2, 3], {\"k\": b\"v\"}]]"
    );
    // A later chunk compiles its own map with a different insertion order;
    // REPL recompilation must not share/merge constants across chunks.
    assert_eq!(
        run(
            &mut interp,
            "function other() { m = {\"y\": 2, \"x\": 1}; return m }\n[other().keys(), make()[2].keys()]"
        ),
        "[[\"y\", \"x\"], [\"k\"]]"
    );
}

#[test]
fn folded_literals_do_not_interfere_with_cycle_collector() {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    let src = r#"
from std.cell import cell
function make_cycle() {
  c = cell(none)
  c.set([c, {"k": [1, 2, 3], "b": b"xy"}, [4, 5, 6], {}])
}
for i in range(40) { make_cycle() }
kept = []
for i in range(40) { kept.append([1, 2, {"k": [3, 4]}]) }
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
        "cell cycles must be collected"
    );
    assert_eq!(interp.live_cell_count(), 0, "no live cells must be pinned by folded constants");
}

#[test]
fn folded_containers_do_not_fold_cells_or_handles() {
    // Source expressions containing calls (cell creation, channels/tasks)
    // are not pure literals and must not enter proto constants.
    let src = r#"
from std.cell import cell
function make() {
  c = cell(1)
  a = [c, 2]
  m = {"c": c}
  return [a, m]
}
make()
"#;
    let out = run_repr(src);
    assert!(out.contains("<cell>"), "expected runtime value with cell, got {out}");
    let stmts = parse(src);
    let (protos, _globals) = compile_for_disassembly(&stmts).expect("compile");
    fn contains_handle(v: &Value) -> bool {
        match v {
            Value::Cell(_) | Value::Task(_) | Value::Channel(_) => true,
            Value::List(items) => items.iter().any(contains_handle),
            Value::Map(map) => map.pairs().iter().any(|(k, v)| contains_handle(k) || contains_handle(v)),
            _ => false,
        }
    }
    for proto in &protos {
        for c in &proto.constants {
            assert!(!contains_handle(c), "folded constant contains a handle: {}", c.repr());
        }
    }
}

#[test]
fn wide_constant_pool_folded_literals_keep_order_and_runtime_result() {
    let mut src = String::new();
    for i in 0..300 {
        src.push_str(&format!("sink = [{i}]\n"));
    }
    src.push_str("sink");
    let stmts = parse(&src);
    let (protos, _globals) = compile_for_disassembly(&stmts).expect("compile");
    let root = &protos[0];
    let list_consts: Vec<&Value> = root
        .constants
        .iter()
        .filter(|c| matches!(c, Value::List(_)))
        .collect();
    assert_eq!(list_consts.len(), 300, "first-encounter order preserved");
    for (i, c) in list_consts.iter().enumerate() {
        match c {
            Value::List(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!(items[0], Value::int(i as i64));
            }
            other => panic!("expected list constant {i}, got {}", other.repr()),
        }
    }
    assert!(
        root.code.iter().any(|&w| (w & 0xFF) as u8 == WIDE_OPCODE),
        "constant indices above 255 must exercise the WIDE escape"
    );
    assert_eq!(run_repr(&src), "[299]");
}
