//! Fast-path and diagnostics coverage for record, map, and module
//! attribute reads and record/map place writes (issue #203).

use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};

pub mod common;
use common::TempProject;

fn run_vm(src: &str) -> String {
    let tokens = lexer::lex(src).expect("lex");
    let stmts = parser::parse(tokens).expect("parse");
    let mut interp = Interpreter::new();
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => format!("ok:{}", v.repr()),
        Ok(None) => "ok:none".to_string(),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn check(name: &str, src: &str, expected: &str) {
    let actual = run_vm(src);
    assert_eq!(actual, expected, "case {name}:\nsource:\n{src}");
}

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}

fn eval(interp: &mut Interpreter, src: &str) -> String {
    match interp.run_repl(&parse(src)) {
        Ok(Some(v)) => v.repr(),
        Ok(None) => "none".to_string(),
        Err(e) => panic!("expected success, got error: {e}\nsource:\n{src}"),
    }
}

fn entry_error(name: &str, files: &[(&str, &str)]) -> (TempProject, levitas_core::RuntimeError) {
    let project = TempProject::new(name);
    for (rel, contents) in files {
        project.write(rel, contents);
    }
    let mut interp = Interpreter::new();
    let err = interp
        .run_entry_file(&project.entry())
        .expect_err("entry should fail");
    (project, err)
}

#[test]
fn record_map_and_module_attribute_reads_fast_path_results() {
    check(
        "record_read_loop",
        "record Point { x, y }\nfunction run() {\n  p = Point { x: 1, y: 2 }\n  s = 0\n  for i in range(100) { s += p.y }\n  return s\n}\nrun()\n",
        "ok:200",
    );
    check(
        "record_nested_read_loop",
        "record Point { x, y }\nrecord Line { a, b }\nfunction run() {\n  l = Line { a: Point { x: 1, y: 2 }, b: Point { x: 3, y: 4 } }\n  s = 0\n  for i in range(100) { s += l.a.x + l.b.y }\n  return s\n}\nrun()\n",
        "ok:500",
    );
    check(
        "map_dot_get_loop",
        "function run() {\n  m = {\"x\": 1, \"y\": 2, \"z\": 3}\n  s = 0\n  for i in range(100) { s += m.z }\n  return s\n}\nrun()\n",
        "ok:300",
    );
    // Indexed map path (>16 entries) and non-declaration/large record index
    // path both stay on the success-only attribute fast path.
    let mut entries = String::from("m = {");
    for i in 0..20 {
        if i > 0 {
            entries.push_str(", ");
        }
        entries.push_str(&format!("\"k{i}\": {i}"));
    }
    entries.push_str("}\nm.k19\n");
    check("large_map_dot_get", &entries, "ok:19");
    let fields: Vec<String> = (0..8).map(|i| format!("f{i}")).collect();
    let decl = fields.join(", ");
    let access = (0..8)
        .map(|i| format!("w.f{i}"))
        .collect::<Vec<_>>()
        .join(" + ");
    let root = (0..8)
        .map(|i| format!("f{i}: {}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    check(
        "wide_record_read",
        &format!("record Wide {{ {decl} }}\nw = Wide {{ {root} }}\n{access}\n"),
        "ok:36",
    );
    check(
        "error_message_kind_fast_read",
        "r = \"\"\ntry { [1][5] } catch e { r = e.kind + \":\" + e.message }\nr\n",
        "ok:\"index:index out of bounds: 5 (length 1)\"",
    );
}

#[test]
fn record_map_module_attribute_diagnostics_stay_exact() {
    let cases = [
        (
            "missing_record_field",
            "record Point { x, y }\nfunction f() {\n  p = Point { x: 1, y: 2 }\n  return p.z\n}\nf()\n",
            "err:key:record Point has no field 'z':4",
        ),
        (
            "missing_map_key",
            "function f() {\n  m = {\"x\": 1}\n  return m.y\n}\nf()\n",
            "err:key:key not found: \"y\":3",
        ),
        (
            "map_non_string_key_dot_miss",
            "function f() {\n  m = {1: 2}\n  return m.x\n}\nf()\n",
            "err:key:key not found: \"x\":3",
        ),
        (
            "nested_missing_intermediate",
            "record Point { x, y }\nrecord Line { a, b }\nfunction f() {\n  l = Line { a: Point { x: 1, y: 2 }, b: Point { x: 3, y: 4 } }\n  return l.nope.x\n}\nf()\n",
            "err:key:record Line has no field 'nope':5",
        ),
        (
            "nested_missing_final",
            "record Point { x, y }\nrecord Line { a, b }\nfunction f() {\n  l = Line { a: Point { x: 1, y: 2 }, b: Point { x: 3, y: 4 } }\n  return l.a.z\n}\nf()\n",
            "err:key:record Point has no field 'z':5",
        ),
        (
            "non_container_attribute",
            "function f() {\n  x = 1\n  return x.nope\n}\nf()\n",
            "err:type:number has no attribute 'nope' (methods must be called):3",
        ),
    ];
    for (name, src, expected) in cases {
        check(name, src, expected);
    }
}

#[test]
fn record_map_place_writes_fast_path_results_and_cow() {
    check(
        "record_write_loop",
        "record Point { x, y }\nfunction run() {\n  p = Point { x: 0, y: 0 }\n  for i in range(100) { p.x = i }\n  return p.y * 1000 + p.x\n}\nrun()\n",
        "ok:99",
    );
    check(
        "map_dot_set_loop",
        "function run() {\n  m = {\"x\": 0, \"y\": 0}\n  for i in range(100) { m.x = i }\n  return [m.x, m.y]\n}\nrun()\n",
        "ok:[99, 0]",
    );
    check(
        "map_dot_set_new_key_appends",
        "function run() {\n  m = {\"y\": 2}\n  m.x = 1\n  return [m.x, m.y, m.length()]\n}\nrun()\n",
        "ok:[1, 2, 2]",
    );
    check(
        "record_write_shared_cow",
        "record Point { x, y }\nfunction run() {\n  p = Point { x: 1, y: 2 }\n  q = p\n  p.x = 9\n  return [p.x, q.x]\n}\nrun()\n",
        "ok:[9, 1]",
    );
    check(
        "map_write_shared_cow",
        "function run() {\n  m = {\"x\": 1, \"y\": 2}\n  n = m\n  m.x = 9\n  return [m.x, n.x]\n}\nrun()\n",
        "ok:[9, 1]",
    );
    check(
        "record_compound_write_and_global_root",
        "record Point { x, y }\ng = Point { x: 1, y: 2 }\nfunction run() {\n  p = Point { x: 1, y: 2 }\n  p.x += 10\n  g.y = 7\n  return [p.x, g.y]\n}\nrun()\n",
        "ok:[11, 7]",
    );
    let mut entries = String::from("function run() {\n  m = {");
    for i in 0..20 {
        if i > 0 {
            entries.push_str(", ");
        }
        entries.push_str(&format!("\"k{i}\": {i}"));
    }
    entries.push_str("}\n  m.k19 = 42\n  return m.k19\n}\nrun()\n");
    check("large_map_dot_set", &entries, "ok:42");
}

#[test]
fn record_map_and_module_place_write_diagnostics_stay_exact() {
    check(
        "missing_record_field_write",
        "record Point { x, y }\nfunction f() {\n  p = Point { x: 1, y: 2 }\n  p.z = 3\n}\nf()\n",
        "err:key:record Point has no field 'z':4",
    );
    check(
        "missing_field_shared_record_unmutated",
        "record Point { x, y }\nfunction f() {\n  p = Point { x: 1, y: 2 }\n  q = p\n  r = \"\"\n  try { p.z = 3 } catch e { r = e.kind + \":\" + e.message }\n  return [r, p.x, q.x]\n}\nf()\n",
        "ok:[\"key:record Point has no field 'z'\", 1, 1]",
    );

    let (_project, err) = entry_error(
        "attr-place-module-write",
        &[
            ("a.lv", "x = 1\n"),
            (
                "main.lv",
                "import a\nfunction mutate(m) {\n  m.x = 2\n}\nmutate(a)\n",
            ),
        ],
    );
    assert_eq!(
        (err.kind(), err.msg(), err.line()),
        ("immutable", "module 'a' is read-only: cannot assign '.x'", 3)
    );

    let (_project, err) = entry_error(
        "attr-place-module-missing",
        &[
            ("a.lv", "x = 1\n_secret = 2\n"),
            (
                "main.lv",
                "import a\nfunction read(m) {\n  return m.missing\n}\nread(a)\n",
            ),
        ],
    );
    assert_eq!(
        (err.kind(), err.msg(), err.line()),
        ("key", "module 'a' has no exported name 'missing'", 3)
    );

    let (_project, err) = entry_error(
        "attr-place-module-private",
        &[
            ("a.lv", "x = 1\n_secret = 2\n"),
            (
                "main.lv",
                "import a\nfunction read(m) {\n  return m._secret\n}\nread(a)\n",
            ),
        ],
    );
    assert_eq!(
        (err.kind(), err.msg(), err.line()),
        ("value", "name '_secret' in module 'a' is private", 3)
    );
}

#[test]
fn module_attribute_reads_and_nested_paths_fast_path_results() {
    let project = TempProject::new("attr-place-module-reads");
    project.write(
        "a.lv",
        "factor = 3\nrecord Pair { left, right }\npair = Pair { left: 4, right: 5 }\n_secret = 9\n",
    );
    project.write(
        "main.lv",
        "import a\nfunction run(n) {\n  s = 0\n  for i in range(n) { s += a.factor }\n  return s\n}\nfunction nested() { return a.pair.left + a.pair.right }\nfunction dyn(m) { return m.factor }\nresult = [run(100), nested(), dyn(a), a.factor]\n",
    );
    let mut interp = Interpreter::new();
    interp.run_entry_file(&project.entry()).expect("entry should run");
    assert_eq!(eval(&mut interp, "result"), "[300, 9, 3, 3]");

    // Dynamic module attribute paths still fall back to exact diagnostics.
    for (src, expected) in [
        (
            "a.pair.nope",
            "err:key:record Pair has no field 'nope':1",
        ),
        (
            "a.missing",
            "err:key:module 'a' has no exported name 'missing':1",
        ),
        (
            "a._secret",
            "err:value:name '_secret' in module 'a' is private:1",
        ),
    ] {
        let tokens = lexer::lex(src).expect("lex");
        let stmts = parser::parse(tokens).expect("parse");
        let err = interp.run_repl(&stmts).expect_err("expected error");
        assert_eq!(
            format!("err:{}:{}:{}", err.kind(), err.msg(), err.line()),
            expected
        );
    }
}
