//! Regression tests for OP_GET_INDEX_COMPUTED: borrowing the base
//! register instead of cloning it, compile-time constant-integer offset
//! specialization for Add/Sub, the fast-path arm, and exact fallback to
//! the generic apply_binary/index_value semantics.
//!
//! Covered: list/string/bytes/map results, negative and out-of-range
//! indexes, overflow/division/type/NaN errors with exact kind/message/line,
//! unset-register line attribution and key-before-base precedence, COW and
//! destination aliasing, REPL persistence, bytecode metadata/disassembly
//! checks, and a differential sweep against the generic indexing path.

use levitas_core::{RuntimeError, Value};
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

fn run_source(source: &str) -> Result<Option<Value>, RuntimeError> {
    let tokens = lexer::lex(source).map_err(|e| RuntimeError::new(0, e.to_string()))?;
    let stmts = parser::parse(tokens).map_err(|e| RuntimeError::new(0, e.to_string()))?;
    let mut interp = Interpreter::new();
    interp.run_repl(&stmts)
}

fn value_of(source: &str) -> Value {
    match run_source(source) {
        Ok(Some(v)) => v,
        Ok(None) => panic!("no trailing value for source {source:?}"),
        Err(e) => panic!("run failed for source {source:?}: {} ({})", e.msg(), e.kind()),
    }
}

fn repr_of(source: &str) -> String {
    value_of(source).repr()
}

fn err_parts_of(source: &str) -> (String, String, usize) {
    match run_source(source) {
        Ok(v) => panic!("expected error for source {source:?}, got {v:?}"),
        Err(e) => e.into_parts(),
    }
}

fn assert_err(source: &str, kind: &str, msg: &str, line: usize) {
    assert_eq!(
        err_parts_of(source),
        (kind.to_string(), msg.to_string(), line),
        "source:\n{source}"
    );
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Ok(String),
    Err(String, String, usize),
}

fn outcome(source: &str) -> Outcome {
    match run_source(source) {
        Ok(Some(v)) => Outcome::Ok(v.repr()),
        Ok(None) => panic!("no trailing value for source {source:?}"),
        Err(e) => {
            let (kind, msg, line) = e.into_parts();
            Outcome::Err(kind, msg, line)
        }
    }
}

// ---- Results and COW/aliasing --------------------------------------------

#[test]
fn computed_offsets_lists_and_aliasing() {
    assert_eq!(
        repr_of(
            "a = [10, 20, 30, 40, 50]\ni = 2\ng = [a[i - 1], a[i + 1], a[i % 3], a[i * 2 - 1]]\nfunction f() {\n  a = [10, 20, 30, 40, 50]\n  i = 0\n  neg = a[i - 1]\n  i = -2\n  posneg = a[i + 1]\n  i = 2\n  rem = a[i % 3]\n  return [a[i - 1], a[i + 1], rem, neg, posneg]\n}\n[g, f()]"
        ),
        "[[20, 40, 30, 40], [20, 40, 30, 50, 50]]"
    );

    // Sub with a negative constant folds to a positive displacement, and
    // Sub with the minimum i64 cannot be negated so it keeps the generic
    // apply_binary path; both reach the exact same results.
    assert_eq!(
        repr_of(
            "a = [10, 20, 30]\ni = 1\nfirst = [a[i - (-1)], a[i + (-2)]]\nj = -9223372036854775807 - 1\nsecond = a[j - (-9223372036854775807 - 1)]\n[first, second]"
        ),
        "[[30, 30], 10]"
    );

    // Destination aliasing the base register, destination aliasing the
    // lhs register, and chained/grid indexing through computed indexes.
    assert_eq!(
        repr_of(
            "function alias_base(a, i) { a = a[i - 1]; return a }\nfunction alias_lhs(i) { xs = [7, 8, 9]; i = xs[i - 1]; return i }\ngrid = [[1, 2, 3], [4, 5, 6], [7, 8, 9]]\nr = 2\nc = 1\n[alias_base([10, 20, 30], 2), alias_lhs(2), grid[r - 1][c + 1], grid[r + 1 - 1][c - 1]]"
        ),
        "[20, 8, 6, 7]"
    );

    // COW isolation: reading an element through a borrowed base still
    // yields an owned Value snapshot; later mutations copy on write.
    assert_eq!(
        repr_of(
            "a = [[1], [2], [3]]\ni = 2\nb = a[i - 1]\nb.append(9)\nc = a[i - 1]\na[1].append(7)\n[a, b, c]"
        ),
        "[[[1], [2, 7], [3]], [2, 9], [2]]"
    );
    assert_eq!(
        repr_of(
            "xs = [1, 2, 3]\ni = 2\nx = xs[i - 1]\nxs[i - 1] = 99\n[x, xs]"
        ),
        "[2, [1, 99, 3]]"
    );
}

#[test]
fn computed_offsets_strings_bytes_maps() {
    // ASCII string, Unicode string (slow index_value path), bytes, map.
    assert_eq!(
        repr_of(
            "s = \"abcdef\"\ni = 2\nrs = [s[i - 1], s[i + 1], s[i % 4], s[i * 2 - 1], s[i - 3]]\nu = \"a\u{e9}\u{20ac}\u{1f600}b\"\nru = [u[i - 1], u[i + 1], u[i % 5], u[i - 3]]\nb = b\"abcdef\"\nrb = [b[i - 1], b[i % 4], b[i - 4]]\nm = {0: \"zero\", 1: \"one\", 2: \"two\", 3: \"three\"}\nrm = [m[i - 1], m[i + 1], m[i % 2], m[i * 2 - 1]]\n[rs, ru, rb, rm]"
        ),
        "[[\"b\", \"d\", \"c\", \"d\", \"f\"], [\"\u{e9}\", \"\u{1f600}\", \"\u{20ac}\", \"b\"], [98, 99, 101], [\"one\", \"three\", \"zero\", \"three\"]]"
    );
    assert_eq!(
        repr_of("s = \"abcdef\"\ni = 0\n[s[i - 1], b\"xyz\"[i - 1]]"),
        "[\"f\", 122]"
    );

    // Non-offset computed ops and generic fallback for non-int/mixed keys.
    assert_eq!(
        repr_of(
            "a = [10, 20, 30, 40]\nf = 1.0\ni = 4\nr1 = [a[f + 1], a[i / 2], a[i % 3]]\nm = {\"a\": 1, \"b\": 2}\nempty = \"\"\nr2 = m[empty + \"a\"]\n[r1, r2]"
        ),
        "[[30, 30, 20], 1]"
    );
    assert_eq!(
        repr_of(
            "a = [10, 20, 30, 40]\ni = 1\n[a[i + 1.0], a[i + 0.5 - 0.5]]"
        ),
        "[30, 20]"
    );
}

// ---- Exact errors, overflow, mixed/NaN keys --------------------------------

#[test]
fn computed_index_errors_and_overflow() {
    // List bounds, both computed offset and remainder forms.
    assert_err(
        "a = [1, 2, 3]\ni = 4\na[i - 1]",
        "index",
        "index out of bounds: 3 (length 3)",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = 3\na[i + 1]",
        "index",
        "index out of bounds: 4 (length 3)",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = -3\na[i - 1]",
        "index",
        "index out of bounds: -4 (length 3)",
        3,
    );
    assert_err(
        "a = [1, 2]\ni = 5\na[i % 3]",
        "index",
        "index out of bounds: 2 (length 2)",
        3,
    );

    // Non-integer / non-number keys and arithmetic errors.
    assert_err(
        "a = [1, 2, 3]\ni = 1.5\na[i + 1]",
        "value",
        "index must be an integer",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = 5\na[i / 2]",
        "value",
        "index must be an integer",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = \"x\"\na[i + 1]",
        "type",
        "cannot add string and number",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = true\na[i + 1]",
        "type",
        "cannot add bool and number",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = \"x\"\na[i - 1]",
        "type",
        "left operand must be a number, got string",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = 1\na[i % 0]",
        "zero_division",
        "division by zero (in '%')",
        3,
    );

    // Checked add/sub overflow and the un-negatable i64::MIN constant.
    assert_err(
        "a = [1, 2, 3]\ni = 9223372036854775807\na[i + 1]",
        "value",
        "integer overflow",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = -9223372036854775807 - 1\na[i - 1]",
        "value",
        "integer overflow",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = 0\na[i - (-9223372036854775807 - 1)]",
        "value",
        "integer overflow",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = 4611686018427387904\na[i * 2]",
        "value",
        "integer overflow",
        3,
    );

    // NaN / infinity keys.
    assert_err(
        "a = [1, 2, 3]\ni = (1e308 * 10) - (1e308 * 10)\na[i + 1]",
        "value",
        "index must be an integer",
        3,
    );
    assert_err(
        "a = [1, 2, 3]\ni = 1e308 * 10\na[i + 1]",
        "value",
        "index must be an integer",
        3,
    );

    // String / bytes / map versions.
    assert_err(
        "s = \"abc\"\ni = 4\ns[i - 1]",
        "index",
        "index out of bounds: 3 (length 3)",
        3,
    );
    assert_err(
        "s = \"abc\"\ni = -3\ns[i - 1]",
        "index",
        "index out of bounds: -4 (length 3)",
        3,
    );
    assert_err(
        "s = \"a\u{e9}\u{20ac}\u{1f600}b\"\ni = 6\ns[i - 1]",
        "index",
        "index out of bounds: 5 (length 5)",
        3,
    );
    assert_err(
        "b = b\"abc\"\ni = 4\nb[i - 1]",
        "index",
        "index out of bounds: 3 (length 3)",
        3,
    );
    assert_err(
        "m = {1: \"a\"}\ni = 1\nm[i + 1]",
        "key",
        "key not found: 2",
        3,
    );
    assert_err(
        "m = {1: \"a\"}\ni = (1e308 * 10) - (1e308 * 10)\nm[i + 1]",
        "value",
        "cannot use NaN as a map key",
        3,
    );
    assert_err(
        "x = 5\ni = 1\nx[i - 1]",
        "type",
        "cannot index 5 (type number)",
        3,
    );

    // Outer instruction line vs inner key line: base/index errors use the
    // index expression line (line 2), while key arithmetic errors use the
    // inner binary line (line 3), on both the fast arm and overflow path.
    assert_err(
        "function f(xs, i) {\n  return xs[\n    i + 1\n  ]\n}\nf(5, 0)",
        "type",
        "cannot index 5 (type number)",
        2,
    );
    assert_err(
        "function f(xs, i) {\n  return xs[\n    i + 1\n  ]\n}\nf([1, 2], 9223372036854775807)",
        "value",
        "integer overflow",
        3,
    );
    assert_err(
        "function f(xs, i) {\n  return xs[\n    i % 0\n  ]\n}\nf([1, 2], 0)",
        "zero_division",
        "division by zero (in '%')",
        3,
    );
}

// ---- Unset registers: lines and key-before-base precedence ----------------

#[test]
fn computed_index_unset_register_lines_and_precedence() {
    // Unset lhs local reports at the inner expression line (line 4).
    assert_err(
        "function f() {\n  a = [1, 2]\n  return a[\n    i + 1\n  ]\n  i = 0\n}\nf()",
        "undefined",
        "local variable 'i' is used before assignment",
        4,
    );
    // Unset base local reports at the index expression line (line 3),
    // after the key has been computed successfully.
    assert_err(
        "function f() {\n  i = 0\n  return xs[\n    i + 1\n  ]\n  xs = [1, 2]\n}\nf()",
        "undefined",
        "local variable 'xs' is used before assignment",
        3,
    );
    // Key errors win over an unset base: the lhs is read first.
    assert_err(
        "function f() {\n  return xs[\n    i + 1\n  ]\n  i = 0\n  xs = [1, 2]\n}\nf()",
        "undefined",
        "local variable 'i' is used before assignment",
        3,
    );
    // Arithmetic overflow also wins over the unset base.
    assert_err(
        "function f() {\n  i = 9223372036854775807\n  return xs[\n    i + 1\n  ]\n  xs = [1, 2]\n}\nf()",
        "value",
        "integer overflow",
        4,
    );
    // Non-offset (remainder) op: unset lhs still reports at the inner line.
    assert_err(
        "function f() {\n  return [1, 2][\n    i % 2\n  ]\n  i = 0\n}\nf()",
        "undefined",
        "local variable 'i' is used before assignment",
        3,
    );
}

// ---- Differential sweep against the generic indexing path ----------------

#[test]
fn computed_index_differential_against_generic_path() {
    let containers: &[&str] = &[
        "[10, 20, 30, 40]",
        "\"abcdef\"",
        "\"a\u{e9}\u{20ac}\u{1f600}b\"",
        "b\"abcdef\"",
        "{0: \"zero\", 1: \"one\", 2: \"two\", 3: \"three\"}",
    ];
    let values: &[&str] = &[
        "0",
        "1",
        "3",
        "-1",
        "-4",
        "4",
        "9223372036854775807",
        "-9223372036854775807 - 1",
        "1.0",
        "1.5",
        "\"x\"",
        "1e308 * 10",
        "(1e308 * 10) - (1e308 * 10)",
    ];
    let ops: &[(&str, &str)] = &[
        ("+", "1"),
        ("-", "1"),
        ("+", "0"),
        ("-", "-1"),
        ("*", "2"),
        ("%", "3"),
        ("%", "0"),
        ("/", "2"),
        ("**", "2"),
        ("+", "1.0"),
        ("-", "2.5"),
    ];

    for container in containers {
        for val in values {
            for (op, konst) in ops {
                // Local-register operands: direct computed index vs the
                // same key computed into a parameter and indexed generically.
                let direct = format!(
                    "function f(a, i, k) {{\n  return a[i {op} ({konst})]\n}}\nf({container}, {val}, 0)"
                );
                let generic = format!(
                    "function f(a, i, k) {{\n  return a[i {op} k]\n}}\nf({container}, {val}, {konst})"
                );
                assert_eq!(
                    outcome(&direct),
                    outcome(&generic),
                    "direct vs generic mismatch\ndirect:\n{direct}\ngeneric:\n{generic}"
                );
            }
        }
    }

    // Top-level global operands across the same base/key shapes.
    for container in containers {
        for val in ["0", "3", "-1", "1.5", "\"x\"", "9223372036854775807", "(1e308 * 10) - (1e308 * 10)"] {
            for (op, konst) in [("+", "1"), ("-", "1"), ("%", "3"), ("/", "2"), ("+", "1.0")] {
                let direct = format!(
                    "a = {container}\ni = {val}\nk = 0\nout = a[i {op} ({konst})]\nout"
                );
                let generic = format!(
                    "a = {container}\ni = {val}\nk = {konst}\nout = a[i {op} k]\nout"
                );
                assert_eq!(
                    outcome(&direct),
                    outcome(&generic),
                    "global direct vs generic mismatch\ndirect:\n{direct}\ngeneric:\n{generic}"
                );
            }
        }
    }
}

// ---- Bytecode / metadata / REPL checks ------------------------------------

#[test]
fn computed_index_metadata_offsets_disasm_and_shared_roundtrip() {
    use levitas_core::ops::BinaryOp;
    use levitas_executor::vm::disasm::{compile_for_disassembly, disassemble_protos};

    let src = "function f(a, i) {\n  x = a[i - 1]\n  y = a[i + 1]\n  z = a[i % 3]\n  p = a[i - (-1)]\n  q = a[i + 1.0]\n  r = a[i - (-9223372036854775807 - 1)]\n  return [x, y, z, p, q, r]\n}";
    let stmts = levitas_syntax::parse_source(src).expect("parse");
    let (protos, globals) = compile_for_disassembly(&stmts).expect("compile");
    let proto = protos
        .iter()
        .find(|p| !p.index_computed.is_empty())
        .expect("function proto with computed indexes");
    assert_eq!(proto.index_computed.len(), 6, "metas: {:?}", proto.index_computed);
    let ops: Vec<BinaryOp> = proto.index_computed.iter().map(|m| m.op).collect();
    assert_eq!(
        ops,
        vec![
            BinaryOp::Sub,
            BinaryOp::Add,
            BinaryOp::Rem,
            BinaryOp::Sub,
            BinaryOp::Add,
            BinaryOp::Sub
        ]
    );
    let offsets: Vec<Option<i64>> = proto.index_computed.iter().map(|m| m.offset).collect();
    assert_eq!(
        offsets,
        vec![Some(-1), Some(1), None, Some(1), None, None]
    );

    let text = disassemble_protos(&protos, &globals);
    assert!(text.contains("GET_INDEX_COMPUTED"), "missing opcode:\n{text}");
    assert!(text.contains("(offset -1)"), "missing negative offset:\n{text}");
    assert!(text.contains("(offset 1)"), "missing positive offset:\n{text}");

    // Shared/transferable proto form keeps the compiled displacement.
    let shared = proto.to_shared();
    assert_eq!(shared.index_computed[0].offset, Some(-1));
    assert_eq!(shared.index_computed[1].offset, Some(1));
    assert_eq!(shared.index_computed[2].offset, None);
    let rebuilt = shared.into_proto();
    let rebuilt_offsets: Vec<Option<i64>> =
        rebuilt.index_computed.iter().map(|m| m.offset).collect();
    assert_eq!(rebuilt_offsets, offsets);
}

#[test]
fn computed_index_works_across_repl_chunks_and_after_errors() {
    let parse = |src: &str| {
        let tokens = lexer::lex(src).expect("lex");
        parser::parse(tokens).expect("parse")
    };
    let mut interp = Interpreter::new();
    interp
        .run_repl(&parse("xs = [5, 6, 7]\ni = 1"))
        .expect("define state");
    let value = interp
        .run_repl(&parse("xs[i + 1]"))
        .expect("run chunk")
        .expect("trailing value");
    assert_eq!(value.repr(), "7");

    let err = interp
        .run_repl(&parse("xs[i % 0]"))
        .expect_err("remainder by zero must error");
    assert_eq!(
        (err.kind(), err.msg(), err.line()),
        ("zero_division", "division by zero (in '%')", 1)
    );
    let value = interp
        .run_repl(&parse("xs[i - 1]"))
        .expect("run after error")
        .expect("trailing value");
    assert_eq!(value.repr(), "5");
    let value = interp
        .run_repl(&parse("xs[i - 1] = 50\nxs"))
        .expect("assign after error")
        .expect("trailing value");
    assert_eq!(value.repr(), "[50, 6, 7]");
}
