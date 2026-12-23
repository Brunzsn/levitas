//! Regression tests for issue #179: direct value-source lowering of
//! place-assignment RHS/index operands and method receiver place
//! segments, plus the clone-free runtime resolution paths.

use levitas_core::Value;
use levitas_executor::vm::disasm::{compile_for_disassembly, disassemble_protos};
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

pub mod common;
use common::TempProject;

fn run_on(interp: &mut Interpreter, source: &str) -> Value {
    let tokens = lexer::lex(source).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => v,
        Ok(None) => Value::None,
        Err(e) => panic!("expected success, got error: {e}\nsource:\n{source}"),
    }
}

fn fresh_interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("register bundled modules");
    interp
}

fn repr_of(source: &str) -> String {
    run_on(&mut fresh_interp(), source).repr()
}

fn err_of(source: &str) -> String {
    let tokens = lexer::lex(source).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let mut interp = fresh_interp();
    match interp.run_repl(&stmts) {
        Ok(v) => panic!("expected error, got success: {:?}", v.map(|v| v.repr())),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn disasm(source: &str) -> String {
    let stmts = parser::parse(lexer::lex(source).expect("lex")).expect("parse");
    let (protos, globals) = compile_for_disassembly(&stmts).expect("compile");
    disassemble_protos(&protos, &globals)
}

fn fn_section(text: &str) -> String {
    let Some((_, rest)) = text.split_once("proto #1") else {
        return text.to_string();
    };
    match rest.split_once("\nproto #") {
        Some((section, _)) => section.to_string(),
        None => rest.to_string(),
    }
}

#[test]
fn simple_place_operands_emit_direct_sources_without_temps() {
    // Local RHS and local index.
    let d = disasm("function f(xs, i, v) { xs[i] = v }\n");
    let s = fn_section(&d);
    assert!(s.contains("ASSIGN_PLACE"), "{s}");
    assert!(s.contains("[l2(i)]"), "{s}");
    assert!(s.contains("<- l3(v)"), "{s}");
    assert!(!s.contains("LOAD_LOCAL"), "{s}");
    assert!(!s.contains("CLEAR_TEMPS"), "{s}");

    // Constant RHS and constant index.
    let d = disasm("function f(xs) { xs[0] = 7 }\n");
    let s = fn_section(&d);
    assert!(s.contains("ASSIGN_PLACE"), "{s}");
    assert!(s.contains("<- k"), "{s}");
    assert!(!s.contains("LOAD_CONST"), "{s}");
    assert!(!s.contains("CLEAR_TEMPS"), "{s}");

    // Computed index operand (`i % 1024`) stays direct metadata: no
    // temp LOAD_LOCAL/REM_CONST/clear.
    let d = disasm("function f(xs, i) { xs[i % 1024] = i }\n");
    let s = fn_section(&d);
    assert!(s.contains("ASSIGN_PLACE"), "{s}");
    assert!(s.contains("l2(i) % k0(1024)"), "{s}");
    assert!(s.contains("<- l2(i)"), "{s}");
    assert!(!s.contains("LOAD_LOCAL"), "{s}");
    assert!(!s.contains("REM_CONST"), "{s}");
    assert!(!s.contains("CLEAR_TEMPS"), "{s}");

    // Module-global RHS and index: no LOAD_GLOBAL temp, direct global
    // source operands.
    let d = disasm("gi = 0\ngv = 1\nfunction f(xs) { xs[gi] = gv }\n");
    let s = fn_section(&d);
    assert!(s.contains("ASSIGN_PLACE"), "{s}");
    assert!(s.contains("[global=g"), "{s}");
    assert!(s.contains("<- global=g"), "{s}");
    assert!(!s.contains("LOAD_GLOBAL"), "{s}");
    assert!(!s.contains("CLEAR_TEMPS"), "{s}");

    // Imported RHS and index: no LOAD_IMPORT temp.
    let d = disasm("from a import idx, val\nfunction f(xs) { xs[idx] = val }\n");
    let s = fn_section(&d);
    assert!(s.contains("ASSIGN_PLACE"), "{s}");
    let assign = s.lines().find(|l| l.contains("ASSIGN_PLACE")).expect("assign line");
    assert!(assign.contains("(\"idx\")]"), "{s}");
    assert!(assign.contains("<- n") && assign.contains("(\"val\")"), "{s}");
    assert!(!s.contains("LOAD_IMPORT"), "{s}");
    assert!(!s.contains("CLEAR_TEMPS"), "{s}");

    // Captured RHS and index: no LOAD_CAPTURE temp.
    let d = disasm(
        "function outer() {\n  idx = 1\n  val = 2\n  function inner(xs) { xs[idx] = val }\n  return inner\n}\n",
    );
    let inner = d.split("proto #2").nth(1).expect("inner proto");
    assert!(inner.contains("ASSIGN_PLACE"), "{d}");
    assert!(inner.contains("[c0(idx)]"), "{d}");
    assert!(inner.contains("<- c1(val)"), "{d}");
    assert!(!d.contains("LOAD_CAPTURE"), "{d}");
    assert!(!inner.contains("CLEAR_TEMPS"), "{d}");
}

#[test]
fn method_receiver_place_segments_use_direct_sources() {
    let d = disasm("function f(rows, i) { rows[i].append(1) }\n");
    let s = fn_section(&d);
    assert!(s.contains("METHOD_CALL"), "{s}");
    assert!(s.contains("l1(rows)[l2(i)].append"), "{s}");
    assert!(!s.contains("LOAD_LOCAL"), "{s}");

    let d = disasm("from a import idx\nfunction f(rows) { rows[idx].append(1) }\n");
    let s = fn_section(&d);
    assert!(s.contains("].append"), "{s}");
    assert!(s.contains("n0(\"idx\")") || s.contains("n1(\"idx\")"), "{s}");
    assert!(!s.contains("LOAD_IMPORT"), "{s}");

    let d = disasm("gi = 0\nfunction f(rows) { rows[gi].push(1) }\n");
    let s = fn_section(&d);
    assert!(s.contains("[global=g") && s.contains("].push"), "{s}");
    assert!(!s.contains("LOAD_GLOBAL"), "{s}");
}

#[test]
fn local_global_import_and_capture_operands_semantics() {
    // Local simple sources for plain/compound, nested segments, map dot,
    // and record writes.
    assert_eq!(
        repr_of(
            "record P { x, y }\nfunction f() {\n  xs = [0, 0, 0]\n  i = 1\n  v = 7\n  xs[i] = v\n  xs[i] += 3\n  m = {}\n  k = \"a\"\n  m[k] = v\n  m.b = 2\n  m.b += xs[i]\n  a = [[0, 0], [0, 0]]\n  j = 0\n  a[i][j] = v\n  a[i][j] += 1\n  p = P { x: 1, y: 2 }\n  p.x = v\n  p.x += 2\n  return [xs, m, a, p]\n}\nf()"
        ),
        "[[0, 10, 0], {\"a\": 7, \"b\": 12}, [[0, 0], [8, 0]], P { x: 9, y: 2 }]"
    );
    // Global RHS/index operands on a local root and a global root.
    assert_eq!(
        repr_of(
            "gi = 1\ngv = 9\nfunction f() {\n  xs = [0, 0, 0]\n  xs[gi] = gv\n  xs[gi] += 1\n  return xs\n}\nf()"
        ),
        "[0, 10, 0]"
    );
    assert_eq!(
        repr_of(
            "gi = 1\ngv = 9\ngxs = [0, 0, 0]\nfunction f() {\n  gxs[gi] = gv\n  gxs[gi] += 1\n}\nf()\ngxs"
        ),
        "[0, 10, 0]"
    );
    // Captured RHS/index operands.
    assert_eq!(
        repr_of(
            "function outer() {\n  idx = 1\n  val = 9\n  function inner() {\n    xs = [0, 0, 0]\n    xs[idx] = val\n    xs[idx] += 1\n    m = {}\n    m[idx] = val\n    return [xs, m]\n  }\n  return inner()\n}\nouter()"
        ),
        "[[0, 10, 0], {1: 9}]"
    );
    // Method receiver place chains with local/global/capture segment sources.
    assert_eq!(
        repr_of(
            "function f() {\n  rows = [[1], [2]]\n  i = 1\n  rows[i].append(9)\n  rows[0].push(8)\n  return rows\n}\nf()"
        ),
        "[[1, 8], [2, 9]]"
    );
    assert_eq!(
        repr_of(
            "gi = 1\nfunction f() {\n  rows = [[1], [2]]\n  rows[gi].append(9)\n  return rows\n}\nf()"
        ),
        "[[1], [2, 9]]"
    );
    assert_eq!(
        repr_of(
            "function outer() {\n  i = 1\n  function inner() {\n    rows = [[1], [2]]\n    rows[i].append(9)\n    return rows\n  }\n  return inner()\n}\nouter()"
        ),
        "[[1], [2, 9]]"
    );
}

#[test]
fn project_imported_operands_and_global_places() {
    // Imported RHS/index operands in a function and through a method
    // receiver place chain; imports stay readable as operands while
    // mutations land on the local/global place roots.
    let project = TempProject::new("imported-place-sources");
    project.write("defs.lv", "idx = 1\nval = 7\n");
    project.write(
        "main.lv",
        "from defs import idx, val\nfunction f() {\n  xs = [0, 0]\n  xs[idx] = val\n  xs[idx] += 1\n  m = {}\n  m[idx] = val\n  rows = [[5], [6]]\n  rows[idx].append(val)\n  return [xs, m, rows]\n}\nresult = f()\n",
    );
    let mut interp = fresh_interp();
    interp.run_entry_file(&project.entry()).expect("run project");
    let result = interp.get_global("result").expect("result global");
    assert_eq!(
        result.repr(),
        "[[0, 8], {1: 7}, [[5], [6, 7]]]"
    );
    // Imported mutation is still rejected with the exact error.
    let project = TempProject::new("imported-place-sources-err");
    project.write("defs.lv", "idx = 1\nval = 7\n");
    project.write("main.lv", "from defs import idx, val\nidx[0] = val\n");
    let mut interp = fresh_interp();
    let e = interp.run_entry_file(&project.entry()).expect_err("imported assign must fail");
    assert_eq!(
        format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
        "err:immutable:cannot mutate imported binding 'idx' (read-only):2"
    );
}

#[test]
fn computed_index_operands_work_and_preserve_diagnostics() {
    assert_eq!(
        repr_of(
            "function f() {\n  xs = [10, 20, 30]\n  i = 1\n  xs[i % 2] = 99\n  return xs\n}\nf()"
        ),
        "[10, 99, 30]"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  m = {1: 10}\n  k = 1\n  m[k % 2] += 5\n  return m[1]\n}\nf()"
        ),
        "15"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  rows = [[1], [2]]\n  i = 3\n  rows[i % 2].append(9)\n  return rows\n}\nf()"
        ),
        "[[1], [2, 9]]"
    );
    assert_eq!(
        err_of(
            "function f() {\n  xs = [0]\n  xs[\n    bad_i % 2\n  ] = 1\n  bad_i = 0\n  return xs\n}\nf()"
        ),
        "err:undefined:local variable 'bad_i' is used before assignment:4"
    );
}

#[test]
fn computed_index_place_errors_keep_kind_message_and_line() {
    // Arithmetic/type errors in a computed place index report the binary
    // expression line, not the assignment line.
    assert_eq!(
        err_of(
            "function f() {\n  xs = range(2)\n  i = 1\n  xs[i % 0] = 9\n}\nf()"
        ),
        "err:zero_division:division by zero (in '%'):4"
    );
    assert_eq!(
        err_of(
            "function f() {\n  xs = range(2)\n  i = 1\n  xs[i + 9223372036854775807] = 9\n}\nf()"
        ),
        "err:value:integer overflow:4"
    );
    assert_eq!(
        err_of(
            "function f() {\n  xs = range(2)\n  s = \"x\"\n  xs[s % 2] = 9\n}\nf()"
        ),
        "err:type:left operand must be a number, got string:4"
    );
    // A float index result is computed successfully; assigning it fails as
    // a non-integer key at the assignment instruction line.
    assert_eq!(
        err_of(
            "function f() {\n  xs = range(2)\n  i = 1\n  xs[i + 0.5] = 9\n}\nf()"
        ),
        "err:value:index must be an integer:4"
    );
    // Multiline expression: overflow reports the inner binary line (3).
    assert_eq!(
        err_of(
            "function f(xs, i) {\n  xs[\n    i + 1\n  ] = 9\n}\nf(range(2), 9223372036854775807)"
        ),
        "err:value:integer overflow:3"
    );
}

#[test]
fn computed_index_errors_for_global_capture_and_import_sources() {
    // Global lhs: an unset global reports its source line; arithmetic error
    // on a set global reports the binary line.
    assert_eq!(
        err_of(
            "if false { bad_g = 0 }\nfunction f() {\n  xs = range(2)\n  xs[bad_g % 2] = 9\n}\nf()"
        ),
        "err:undefined:undefined variable 'bad_g':4"
    );
    assert_eq!(
        err_of(
            "g = 1\nfunction f() {\n  xs = range(2)\n  xs[g % 0] = 9\n}\nf()"
        ),
        "err:zero_division:division by zero (in '%'):4"
    );
    // Capture lhs: unset capture reports its source line; arithmetic error
    // on a set capture reports the binary line.
    assert_eq!(
        err_of(
            "function make() {\n  f = function() {\n    xs = range(2)\n    xs[idx % 2] = 9\n  }\n  idx = 1\n  return f\n}\nmake()()"
        ),
        "err:undefined:local variable 'idx' is used before assignment:4"
    );
    assert_eq!(
        err_of(
            "function make() {\n  idx = 1\n  f = function() {\n    xs = range(2)\n    xs[idx % 0] = 9\n  }\n  return f\n}\nmake()()"
        ),
        "err:zero_division:division by zero (in '%'):5"
    );
    // Import lhs: arithmetic and type errors resolve the imported source and
    // report the binary expression line.
    let project = TempProject::new("computed-index-import-zero");
    project.write("defs.lv", "idx = 1\n");
    project.write(
        "main.lv",
        "from defs import idx\nfunction f() {\n  xs = range(2)\n  xs[idx % 0] = 9\n}\nf()\n",
    );
    let mut interp = fresh_interp();
    let e = interp
        .run_entry_file(&project.entry())
        .expect_err("imported computed-index zero division");
    assert_eq!(
        format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
        "err:zero_division:division by zero (in '%'):4"
    );
    let project = TempProject::new("computed-index-import-type");
    project.write("defs.lv", "name = \"x\"\n");
    project.write(
        "main.lv",
        "from defs import name\nfunction f() {\n  xs = range(2)\n  xs[name % 2] = 9\n}\nf()\n",
    );
    let mut interp = fresh_interp();
    let e = interp
        .run_entry_file(&project.entry())
        .expect_err("imported computed-index type error");
    assert_eq!(
        format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
        "err:type:left operand must be a number, got string:4"
    );
}

#[test]
fn computed_index_fast_fallback_errors_do_not_mutate() {
    // Unique local list (`range`), one IndexComputed segment and a direct
    // constant RHS makes OP_ASSIGN_PLACE eligible for the fast arm. Each
    // error forces try_fast_step to return false (arithmetic helper returns
    // None, non-integer result, or path validation fails) before mutation;
    // the generic path reports the error and leaves the list intact.
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  i = 1\n  try { xs[i % 0] = 9 } catch e { }\n  return xs\n}\nf()"
        ),
        "[0, 1, 2]"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  i = 1\n  try { xs[i + 9223372036854775807] = 9 } catch e { }\n  return xs\n}\nf()"
        ),
        "[0, 1, 2]"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  s = \"x\"\n  try { xs[s % 2] = 9 } catch e { }\n  return xs\n}\nf()"
        ),
        "[0, 1, 2]"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  i = 1\n  try { xs[i + 0.5] = 9 } catch e { }\n  return xs\n}\nf()"
        ),
        "[0, 1, 2]"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  i = 1\n  try { xs[i + 10] = 9 } catch e { }\n  return xs\n}\nf()"
        ),
        "[0, 1, 2]"
    );
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  i = 1\n  try { xs[i % 0] += 9 } catch e { }\n  return xs\n}\nf()"
        ),
        "[0, 1, 2]"
    );
    // Same shape succeeds through the fast arm when the key is valid.
    assert_eq!(
        repr_of(
            "function f() {\n  xs = range(3)\n  i = 1\n  xs[i % 2] = 9\n  return xs\n}\nf()"
        ),
        "[0, 9, 2]"
    );
}

#[test]
fn deferred_operand_errors_keep_kind_message_line_and_order() {
    // RHS is resolved before the index operands: the later-line RHS
    // uninitialized local wins even though the index name appears first
    // in source text.
    assert_eq!(
        err_of(
            "function f() {\n  xs = [0]\n  xs[bad_i] = bad_v\n  bad_i = 0\n  bad_v = 1\n  return xs\n}\nf()"
        ),
        "err:undefined:local variable 'bad_v' is used before assignment:3"
    );
    assert_eq!(
        err_of(
            "function f() {\n  xs = [0]\n  xs[bad_i] = 1\n  bad_i = 0\n  return xs\n}\nf()"
        ),
        "err:undefined:local variable 'bad_i' is used before assignment:3"
    );
    // Declared-but-unassigned module globals used as RHS/index.
    assert_eq!(
        err_of(
            "if false { bad_g = 1 }\nxs = [0]\nxs[0] = bad_g"
        ),
        "err:undefined:undefined variable 'bad_g':3"
    );
    assert_eq!(
        err_of(
            "if false { bad_gi = 0 }\nxs = [0]\nxs[bad_gi] = 1"
        ),
        "err:undefined:undefined variable 'bad_gi':3"
    );
    // Uninitialized captures used as RHS/index operands.
    assert_eq!(
        err_of(
            "function make() {\n  f = function() {\n    xs = [0]\n    xs[idx] = val\n  }\n  idx = 0\n  val = 1\n  return f\n}\nmake()()"
        ),
        "err:undefined:local variable 'val' is used before assignment:4"
    );
    assert_eq!(
        err_of(
            "function make() {\n  val = 1\n  f = function() {\n    xs = [0]\n    xs[idx] = val\n  }\n  idx = 0\n  return f\n}\nmake()()"
        ),
        "err:undefined:local variable 'idx' is used before assignment:5"
    );
    // Captured root compound assignment still reads/apply-checks the old
    // prior value before reporting the immutable root, and the deferred
    // value does not alter that precedence.
    assert_eq!(
        err_of(
            "function make() {\n  xs = [1]\n  f = function() { xs[0] += 1 }\n  return f\n}\nmake()()"
        ),
        "err:immutable:cannot mutate captured binding 'xs' (captured by value; use a cell):3"
    );
    // Argument evaluation precedes receiver segment source resolution.
    assert_eq!(
        err_of(
            "function f() {\n  rows = [[1]]\n  rows[bad_i].append(bad_arg)\n  bad_i = 0\n  bad_arg = 1\n}\nf()"
        ),
        "err:undefined:local variable 'bad_arg' is used before assignment:3"
    );
    // Sort receiver segments resolve before the builtin-only root error,
    // preserving the old temp-instruction error order.
    assert_eq!(
        err_of(
            "function f() {\n  len[bad_i].sort()\n  bad_i = 0\n}\nf()"
        ),
        "err:undefined:local variable 'bad_i' is used before assignment:2"
    );
}

#[test]
fn cow_alias_and_repl_semantics_stay_unchanged() {
    // Local nested place COW isolation with simple index sources.
    assert_eq!(
        repr_of(
            "function f() {\n  a = [[1, 2], [3]]\n  b = a\n  i = 0\n  j = 1\n  a[i][j] = 99\n  a[i][j] += 1\n  return [a, b]\n}\nf()"
        ),
        "[[[1, 100], [3]], [[1, 2], [3]]]"
    );
    // Global root COW isolation with global index operand.
    assert_eq!(
        repr_of(
            "gi = 0\na = [[1]]\nb = a\nfunction f() { a[gi][0] = 99 }\nf()\n[a, b]"
        ),
        "[[[99]], [[1]]]"
    );
    // Compound list/map/record COW isolation.
    assert_eq!(
        repr_of(
            "record P { x }\nfunction f() {\n  m = {\"a\": [1]}\n  n = m\n  k = \"a\"\n  m[k] += [2]\n  p = P { x: [1] }\n  q = p\n  p.x += [2]\n  return [m, n, p, q]\n}\nf()"
        ),
        "[{\"a\": [1, 2]}, {\"a\": [1]}, P { x: [1, 2] }, P { x: [1] }]"
    );
    // Method receiver segment mutation keeps COW isolation.
    assert_eq!(
        repr_of(
            "function f() {\n  a = [[1]]\n  b = a\n  i = 0\n  a[i].append(2)\n  return [a, b]\n}\nf()"
        ),
        "[[[1, 2]], [[1]]]"
    );
    // REPL global place assignment still resolves the global index/RHS
    // and persists across snippets.
    let mut interp = fresh_interp();
    interp.run_repl(&parser::parse(lexer::lex("xs = [0, 0]\ni = 1\nv = 5\n").unwrap()).unwrap()).expect("setup");
    let out = interp
        .run_repl(&parser::parse(lexer::lex("xs[i] = v\nxs[i] += 2\n[xs, v]\n").unwrap()).unwrap())
        .expect("assign")
        .expect("value");
    assert_eq!(out.repr(), "[[0, 7], 5]");
}

#[test]
fn mixed_direct_and_fallback_operands_preserve_source_order() {
    // RHS direct Global is read before a later fallback index side effect:
    // the pinned old list forces bump()'s global append to COW-copy instead
    // of mutating the alias being assigned.
    assert_eq!(
        repr_of(
            "gv = [1]\nfunction bump() { gv.append(2); return 0 }\nfunction f() {\n  xs = [none]\n  xs[bump()] = gv\n  return [xs, gv]\n}\nf()"
        ),
        "[[[1]], [1, 2]]"
    );
    // Same ordering with a global-rooted place target.
    assert_eq!(
        repr_of(
            "gv = [1]\nxs = [none]\nfunction bump() { gv.append(2); return 0 }\nfunction f() { xs[bump()] = gv }\nf()\n[xs, gv]"
        ),
        "[[[1]], [1, 2]]"
    );
    // RHS fallback side effect runs before a following direct index source.
    assert_eq!(
        repr_of(
            "gk = [1]\nm = {[1]: 0, [1, 2]: 0}\nfunction bump() { gk.append(2); return 7 }\nfunction f() {\n  m[gk] = bump()\n  return [m[[1]], m[[1, 2]], gk]\n}\nf()"
        ),
        "[0, 7, [1, 2]]"
    );
    // Direct index before a fallback index mutating that global list key:
    // the direct key is pinned as the old [1] key before bump() runs.
    assert_eq!(
        repr_of(
            "gk = [1]\nm = {[1]: {\"x\": 10}, [1, 2]: {\"x\": 20}}\nfunction bump() { gk.append(2); return \"x\" }\nfunction f() {\n  m[gk][bump()] = 99\n  return [m[[1]][\"x\"], m[[1, 2]][\"x\"], gk]\n}\nf()"
        ),
        "[99, 20, [1, 2]]"
    );
    // Compound assignment follows the same mixed-operand order.
    assert_eq!(
        repr_of(
            "gk = [1]\nm = {[1]: {\"x\": 10}, [1, 2]: {\"x\": 20}}\nfunction bump() { gk.append(2); return \"x\" }\nfunction f() {\n  m[gk][bump()] += 5\n  return [m[[1]][\"x\"], m[[1, 2]][\"x\"], gk]\n}\nf()"
        ),
        "[15, 20, [1, 2]]"
    );
    // Mixed method-receiver place chain: direct first segment pinned
    // before fallback, and fallback before subsequent direct segment.
    assert_eq!(
        repr_of(
            "gk = [1]\nm = {[1]: {\"x\": [0]}, [1, 2]: {\"x\": [0]}}\nfunction bump() { gk.append(2); return \"x\" }\nfunction f() {\n  m[gk][bump()].append(9)\n  return [m[[1]][\"x\"], m[[1, 2]][\"x\"], gk]\n}\nf()"
        ),
        "[[0, 9], [0], [1, 2]]"
    );
    assert_eq!(
        repr_of(
            "gk = [1]\nrows = {\"r\": {[1]: [0], [1, 2]: [0]}}\nfunction bump() { gk.append(2); return \"r\" }\nfunction f() {\n  rows[bump()][gk].append(9)\n  return [rows[\"r\"][[1]], rows[\"r\"][[1, 2]], gk]\n}\nf()"
        ),
        "[[0], [0, 9], [1, 2]]"
    );
}

#[test]
fn mixed_direct_and_fallback_error_precedence_is_source_order() {
    // Deferred direct RHS error precedes a later fallback index side effect.
    assert_eq!(
        repr_of(
            "log = []\nfunction bump() { log.append(1); return 0 }\nfunction f() {\n  xs = [0]\n  try { xs[bump()] = bad_v } catch e { return log }\n  bad_v = 1\n  return log\n}\nf()"
        ),
        "[]"
    );
    assert_eq!(
        repr_of(
            "log = []\nif false { bad_g = 0 }\nfunction bump() { log.append(1); return 0 }\nfunction f() {\n  xs = [0]\n  try { xs[bump()] = bad_g } catch e { return log }\n}\nf()"
        ),
        "[]"
    );
    // Compound RHS direct error also precedes fallback index side effect.
    assert_eq!(
        repr_of(
            "log = []\nfunction bump() { log.append(1); return 0 }\nfunction f() {\n  xs = [0]\n  try { xs[bump()] += bad_v } catch e { return log }\n  bad_v = 1\n  return log\n}\nf()"
        ),
        "[]"
    );
    // Direct index error precedes a later fallback index side effect for
    // both OP_ASSIGN_PLACE and method receiver place chains.
    assert_eq!(
        repr_of(
            "log = []\nfunction bump() { log.append(1); return 0 }\nfunction f() {\n  rows = [[0]]\n  try { rows[bad_i][bump()] = 7 } catch e { return log }\n  bad_i = 0\n  return log\n}\nf()"
        ),
        "[]"
    );
    assert_eq!(
        repr_of(
            "log = []\nfunction bump() { log.append(1); return 0 }\nfunction f() {\n  rows = [[0]]\n  try { rows[bad_i][bump()].append(7) } catch e { return log }\n  bad_i = 0\n  return log\n}\nf()"
        ),
        "[]"
    );
    // Computed direct index error is flushed before a later fallback too.
    assert_eq!(
        repr_of(
            "log = []\nfunction bump() { log.append(1); return 0 }\nfunction f() {\n  rows = [[0]]\n  try { rows[bad_i % 2][bump()] = 7 } catch e { return log }\n  bad_i = 0\n  return log\n}\nf()"
        ),
        "[]"
    );
}

#[test]
fn invalid_target_evaluates_rhs_before_raising() {
    // Direct deferred RHS errors precede the invalid-target error.
    assert_eq!(
        err_of(
            "if false { bad_global = 1 }\nfunction f() {}\n(f())[0] = bad_global"
        ),
        "err:undefined:undefined variable 'bad_global':3"
    );
    assert_eq!(
        err_of(
            "function f() {\n  xs = [0]\n  (xs[0])[0] = bad_v\n  bad_v = 1\n}\nf()"
        ),
        "err:undefined:local variable 'bad_v' is used before assignment:3"
    );
    // Complex RHS side effects also run before the invalid-target error.
    assert_eq!(
        repr_of(
            "log = []\nfunction rhs() { log.append(1); return 2 }\ntry { (rhs())[0] = rhs() } catch e { }\nlog"
        ),
        "[1]"
    );
}
