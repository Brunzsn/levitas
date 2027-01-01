#![forbid(unsafe_code)]

//! Focused split-runtime regression coverage for Wave 3: distinct int/float
//! type names and conversions, no implicit numeric mixing, int-only sites,
//! canonical Pair/RecvResult/IteratorStep records, and VM/dynamic parity.

use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}

fn result_string(vm: &Interpreter) -> String {
    match vm.get_global("result") {
        Some(value) => format!("ok:{}", value.repr()),
        None => "ok:none".to_string(),
    }
}

fn run_entry(src: &str) -> String {
    let stmts = parse(src);
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    match vm.run_parsed_source(&stmts, "split-runtime-test") {
        Ok(()) => result_string(&vm),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn run_dynamic(src: &str) -> String {
    let stmts = parse(src);
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    match vm.run_repl(&stmts) {
        Ok(_) => result_string(&vm),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn expect_entry(name: &str, src: &str, expected: &str) {
    assert_eq!(run_entry(src), expected, "entry case {name}:\nsource:\n{src}");
}

fn expect_both(name: &str, src: &str, expected: &str) {
    assert_eq!(run_entry(src), expected, "entry case {name}:\nsource:\n{src}");
    assert_eq!(run_dynamic(src), expected, "dynamic case {name}:\nsource:\n{src}");
}

#[test]
fn split_type_names_and_explicit_conversions() {
    expect_both(
        "type_names",
        r#"
result = [
  type(1),
  type(1.0),
  type(1 + 1),
  type(1.0 + 1.0),
  type(4 / 2),
  type(4.0 / 2.0),
  type(2 ** 3),
  type(2.0 ** 3.0),
  integer(1.9),
  integer(-1.9),
  integer("12.9"),
  float(2),
  float("2.5"),
  string(4 / 2),
  string(1.0),
]
"#,
        r#"ok:["int", "float", "int", "float", "float", "float", "float", "float", 1, -1, 12, 2, 2.5, "2", "1"]"#,
    );

    expect_both(
        "runtime_div_pow_types",
        r#"
function f(a, b) { return [a / b, a ** b] }
i = f(4, 2)
f = f(4.0, 2.0)
result = [
  type(i[0]), i[0] == 2.0, i[0] == 2,
  type(i[1]), i[1] == 16.0, i[1] == 16,
  type(f[0]), f[0] == 2.0,
  type(f[1]), f[1] == 16.0,
]
"#,
        r#"ok:["float", true, false, "float", true, false, "float", true, "float", true]"#,
    );
}

#[test]
fn equality_cross_type_false_and_mixed_arithmetic_errors() {
    expect_both(
        "equality",
        r#"
result = [
  1 == 1.0, 1 != 1.0, 1.0 == 1, 1.0 != 1,
  0 == -0.0, 0.0 == -0.0,
  float("NaN") == float("NaN"), float("NaN") != float("NaN"),
]
"#,
        "ok:[false, true, false, true, false, true, false, true]",
    );

    expect_both(
        "mixed_arithmetic_errors",
        r#"
function add(a, b) { return a + b }
cases = []
try { add(1, 2.0) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 1.0 - 2]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 1 * 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 1 % 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 1 / 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 1 ** 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, add(1.0, 2)]) } catch e { cases.append([e.kind, e.message]) }
result = cases
"#,
        r#"ok:[["type", "cannot add int and float"], ["type", "cannot subtract float and int"], ["type", "cannot multiply int and float"], ["type", "cannot take remainder of int and float"], ["type", "cannot divide int and float"], ["type", "cannot exponentiate int and float"], ["type", "cannot add float and int"]]"#,
    );

    expect_both(
        "mixed_ordering_errors",
        r#"
function lt(a, b) { return a < b }
cases = []
try { lt(1, 2.0) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 2.0 > 1]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, min(1, 1.0)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, max(1.0, 1)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, float("NaN") < 1.0]) } catch e { cases.append([e.kind, e.message]) }
try { xs = [1, 2.0]; xs.sort(); cases.append([0, xs]) } catch e { cases.append([e.kind, e.message]) }
result = cases
"#,
        r#"ok:[["type", "cannot compare int and float"], ["type", "cannot compare float and int"], ["type", "cannot compare float and int"], ["type", "cannot compare int and float"], ["value", "cannot compare NaN"], ["type", "sort() keys must be all numbers, all strings, or all bytes"]]"#,
    );
}

#[test]
fn int_only_sites_reject_integral_and_fractional_floats() {
    expect_both(
        "int_only_sites",
        r#"
from std.channel import channel
from std.math import idiv, divmod
cases = []
try { cases.append([0, [1, 2][1.0]]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, "ab"[1.0]]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, b"ab"[1.0]]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, [1, 2, 3][1.0:2]]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, [1, 2, 3][::1.0]]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, "a" * 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, [1] * 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, b"a" * 2.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, range(2.0)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, range(0, 2, 1.0)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, bytes([1.0])]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, [1].insert(1.0, 2)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, [1, 2].pop(1.0)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, channel(1.0)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, idiv(1.0, 2)]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, divmod(1, 2.0)]) } catch e { cases.append([e.kind, e.message]) }
result = cases
"#,
        r#"ok:[["type", "index must be an integer, got float"], ["type", "index must be an integer, got float"], ["type", "index must be an integer, got float"], ["type", "slice index must be an integer, got float"], ["type", "slice step must be an integer, got float"], ["type", "repeat count must be an integer, got float"], ["type", "repeat count must be an integer, got float"], ["type", "repeat count must be an integer, got float"], ["type", "range() argument must be an integer, got float"], ["type", "range() argument must be an integer, got float"], ["type", "byte must be an integer, got float"], ["type", "insert index must be an integer, got float"], ["type", "index must be an integer, got float"], ["type", "channel() capacity must be an integer, got float"], ["type", "idiv() argument must be an integer, got float"], ["type", "divmod() argument must be an integer, got float"]]"#,
    );

    expect_both(
        "bitwise_rejects_float",
        r#"
cases = []
try { cases.append([0, 1.0 & 1]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, ~1.0]) } catch e { cases.append([e.kind, e.message]) }
try { cases.append([0, 1 << 1.0]) } catch e { cases.append([e.kind, e.message]) }
result = cases
"#,
        r#"ok:[["type", "bitwise operand must be an integer, got float"], ["type", "bitwise operand must be an integer, got float"], ["type", "bitwise operand must be an integer, got float"]]"#,
    );
}

#[test]
fn map_keys_distinguish_int_and_float() {
    expect_both(
        "map_keys",
        r#"
m = {1: "int"}
m[1.0] = "float"
m[0.0] = "zero-float"
m[0] = "zero-int"
lookup = m[1]
f = 1.0
zero = 0.0
result = [
  length(m), lookup, m[f], m[0.0], m[0],
  1 in m, 1.0 in m, 0 == 0.0,
  m.get(1.0, "missing"), m.get(-0.0, "missing"),
]
"#,
        r#"ok:[4, "int", "float", "zero-float", "zero-int", true, true, false, "float", "zero-float"]"#,
    );
}

#[test]
fn canonical_pair_records_for_enumerate_items_and_divmod() {
    expect_entry(
        "pair_shapes",
        r#"
from std.math import divmod
p = enumerate([10])[0]
item = {"a": 1}.items()[0]
d = divmod(-7, 2)
ps = enumerate("xy")
bs = enumerate(b"ab")
ms = enumerate({"k": 5})
result = [
  type(p), p.first, p.second, p == Pair { first: 0, second: 10 }, p is Pair,
  type(item), item.first, item.second, item == Pair { first: "a", second: 1 },
  type(d), d.first, d.second, d == Pair { first: -4, second: 1 },
  ps[1].first, ps[1].second,
  bs[1].first, bs[1].second,
  ms[0].first, ms[0].second,
]
"#,
        r#"ok:["Pair", 0, 10, true, true, "Pair", "a", 1, true, "Pair", -4, 1, true, 1, "y", 1, 98, 0, "k"]"#,
    );

    expect_both(
        "enumerate_list_pattern_fails_on_pair_record",
        r#"
try {
  for [i, x] in enumerate([10]) { i = x }
  result = "no error"
} catch e {
  result = e.kind
}
"#,
        r#"ok:"type""#,
    );
}

#[test]
fn canonical_recv_result_and_iterator_step_records() {
    expect_entry(
        "recv_result",
        r#"
from std.channel import channel
async function main() {
  ch = channel(1)
  await ch.send(7)
  r1 = await ch.receive()
  ch.close()
  r2 = await ch.receive()
  r3 = await ch.receive()
  return [
    type(r1), r1.done, r1.value, r1 is RecvResult,
    type(r2), r2.done, r2.value, r2 is RecvResult,
    r3.done, r3.value,
  ]
}
result = await main()
"#,
        r#"ok:["RecvResult", false, 7, true, "RecvResult", true, none, true, true, none]"#,
    );

    let path = std::env::temp_dir().join(format!("levitas_split_iter_{}.txt", std::process::id()));
    std::fs::write(&path, "a\nb\n").expect("write temp file");
    let path_str = path.to_string_lossy().replace('\\', "/");
    let src = format!(
        r#"
import std.fs
it = fs.lines("{}")
s1 = it.next()
s2 = it.next()
s3 = it.next()
result = [
  type(s1), s1.done, s1.value, s1 is IteratorStep,
  s2.done, s2.value,
  s3.done, s3.value,
]
"#,
        path_str
    );
    expect_entry(
        "iterator_step",
        &src,
        r#"ok:["IteratorStep", false, "a", true, false, "b", true, none]"#,
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn time_json_and_env_split_types() {
    expect_entry(
        "time_json_env",
        r#"
import std.time
import std.json
import std.env
parsed_int = json.parse("1")
parsed_float = json.parse("1.0")
env_error = ""
try { env.get("LEVITAS_SPLIT_MISSING", 1) } catch e { env_error = e.kind + ":" + e.message }
result = [
  type(time.unix()), type(time.unix_ms()), time.unix() > 0.0, time.unix_ms() > 0,
  type(parsed_int), type(parsed_float), parsed_int == 1, parsed_float == 1.0,
  parsed_int == parsed_float,
  env_error,
]
"#,
        r#"ok:["float", "int", true, true, "int", "float", true, true, false, "type:get() default must be a string, got int"]"#,
    );
}

#[test]
fn power_uses_spec_powf_semantics() {
    fn int_literal(n: i64) -> String {
        if n == i64::MIN {
            "(-9223372036854775807 - 1)".to_string()
        } else {
            format!("({n})")
        }
    }
    fn float_literal(x: f64) -> String {
        if x.is_nan() {
            "float(\"NaN\")".to_string()
        } else if x == f64::INFINITY {
            "float(\"inf\")".to_string()
        } else if x == f64::NEG_INFINITY {
            "float(\"-inf\")".to_string()
        } else if x == 0.0 && x.is_sign_negative() {
            "-0.0".to_string()
        } else {
            format!("{x:?}")
        }
    }

    // int/int non-negative exponents (including 0..=i32::MAX) and float/float
    // y == 2.0 used to take non-powf shortcuts. Runtime operands via function
    // parameters keep these on the VM paths instead of compile-time folding.
    let int_cases: &[(i64, i64)] = &[
        (0, 0), (0, 3), (0, -1), (1, 100), (-1, 101), (2, 2), (2, 10),
        (-2, 3), (-2, 2), (3, 2), (10, 400), (7, 31),
        (9007199254740993, 2), (i64::MAX, 2), (i64::MIN, 1), (i64::MIN, 2),
        (2, i32::MAX as i64), (2, i32::MAX as i64 + 1), (2, i64::MAX),
        (-1, i64::MIN), (10, -3),
    ];
    let float_cases: &[(f64, f64)] = &[
        (2.0, 2.0), (-2.0, 2.0), (-0.0, 2.0), (0.0, 2.0), (1.5, 2.0),
        (-1.5, 2.0), (1e200, 2.0), (f64::MIN_POSITIVE, 2.0),
        (f64::NAN, 2.0), (f64::INFINITY, 2.0), (f64::NEG_INFINITY, 2.0),
        (2.0, 0.5), (4.0, 0.5), (2.0, 10.0), (-2.0, 3.5), (10.0, -3.0),
        (2.0, -1024.0),
    ];

    let mut calls = Vec::new();
    let mut expected_values = Vec::new();
    for &(a, b) in int_cases {
        calls.push(format!("ipow({}, {})", int_literal(a), int_literal(b)));
        expected_values.push(Value::float((a as f64).powf(b as f64)).repr());
    }
    for &(a, b) in float_cases {
        calls.push(format!(
            "fpow({}, {})",
            float_literal(a),
            float_literal(b)
        ));
        expected_values.push(Value::float(a.powf(b)).repr());
    }
    let src = format!(
        "function ipow(a, b) {{ return a ** b }}\nfunction fpow(a, b) {{ return a ** b }}\nresult = [{}]\n",
        calls.join(", ")
    );
    let expected = format!("ok:[{}]", expected_values.join(", "));
    expect_both("power_powf_semantics", &src, &expected);
}
