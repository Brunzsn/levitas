#![forbid(unsafe_code)]

//! Bundled `std.env` (SPEC 10.5): read-only lookups, snapshots, validation,
//! arity/keyword errors, namespace rules, and capability scoping. Valid
//! process-environment mutations (`set`/`remove`) are exercised in the CLI
//! test binary, which runs each mutation in a child process.

use levitas_core::Value;
use levitas_executor::Interpreter;
use levitas_syntax::{lexer, parser};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::common::TempProject;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}

fn interp() -> Interpreter {
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
    interp
}

fn eval(interp: &mut Interpreter, src: &str) -> Value {
    let stmts = parse(src);
    interp
        .run_repl(&stmts)
        .expect("script should run")
        .expect("expected trailing value")
}

fn lv_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn lv_safe(text: &str) -> bool {
    text.chars().all(|ch| !ch.is_control() && ch != '\\' && ch != '"')
}

/// Pick an existing valid-Unicode environment entry from the test process
/// (read-only) so lookup tests do not depend on a particular platform name.
fn sample_env_pair() -> Option<(String, String)> {
    let mut pairs: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(key, value)| {
            let key = key.into_string().ok()?;
            let value = value.into_string().ok()?;
            if key.is_empty() || key.contains('=') || !lv_safe(&key) || !lv_safe(&value) {
                return None;
            }
            Some((key, value))
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs.into_iter().next()
}

fn missing_key() -> String {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let key = format!("LEVITAS_STD_ENV_MISSING_{}_{}", std::process::id(), n);
    debug_assert!(std::env::var_os(&key).is_none());
    key
}

fn run_errors(header: &str, snippets: &[&str]) -> Vec<(String, String)> {
    crate::common::run_errors(&mut interp(), header, snippets)
}

fn kinds_and_messages(pairs: &[(String, String)]) -> Vec<(&str, &str)> {
    crate::common::kinds_and_messages(pairs)
}

#[test]
fn namespace_exports_and_read_only_rules() {
    let mut interp = interp();
    let value = eval(
        &mut interp,
        "import std.env\nfrom std.env import get as get2, vars as vars2\n[type(env), string(env), type(env.get), string(env.get), type(env.set), string(env.set), type(env.remove), string(env.remove), type(env.has), string(env.has), type(env.vars), string(env.vars), env.get == get2, env.vars == vars2]\n",
    );
    assert_eq!(
        value.repr(),
        "[\"module\", \"<module std.env>\", \"function\", \"<native std.env.get>\", \"function\", \"<native std.env.set>\", \"function\", \"<native std.env.remove>\", \"function\", \"<native std.env.has>\", \"function\", \"<native std.env.vars>\", true, true]"
    );

    let pairs = run_errors(
        "import std.env",
        &[
            "env.get = 1",
            "x = env.nosuch",
            "x = env._hidden",
            "x = env.all",
            "x = env.unset",
        ],
    );
    let seen = kinds_and_messages(&pairs);
    assert_eq!(seen[0].0, "immutable");
    assert!(
        seen[0].1.contains("module 'std.env' is read-only"),
        "{:?}",
        seen[0]
    );
    assert_eq!(seen[1].0, "key");
    assert!(seen[1].1.contains("no exported name 'nosuch'"), "{:?}", seen[1]);
    assert_eq!(seen[2], ("value", "name '_hidden' in module 'std.env' is private"));
    assert_eq!(seen[3].0, "key");
    assert_eq!(seen[4].0, "key");
}

#[test]
fn get_has_and_vars_snapshot_values() {
    let mut interp = interp();
    let missing = missing_key();
    let missing_lit = lv_string(&missing);
    let sample = sample_env_pair();

    let mut src = String::from("import std.env\n");
    src.push_str(&format!("missing = {missing_lit}\n"));
    src.push_str(
        "checks = [env.get(missing), env.get(missing, \"fallback\"), env.has(missing), type(env.vars()), env.vars().has(missing)]\n",
    );
    if let Some((key, value)) = &sample {
        src.push_str(&format!(
            "k = {}\nv = {}\nchecks.append([env.get(k) == v, env.get(k, \"fallback\") == v, env.has(k), env.vars()[k] == v, env.vars().has(k)])\n",
            lv_string(key),
            lv_string(value)
        ));
    }
    // The returned map is a snapshot: local mutation does not reach the
    // environment, and a later vars() call is unaffected.
    src.push_str(
        "m = env.vars()\nm.set(\"LEVITAS_STD_ENV_LOCAL_ONLY\", \"x\")\nm.clear()\nchecks.append([env.has(\"LEVITAS_STD_ENV_LOCAL_ONLY\"), env.vars().has(missing), env.vars() == env.vars()])\nchecks\n",
    );
    let value = eval(&mut interp, &src);
    let mut expected = "[none, \"fallback\", false, \"map\", false, [false, false, true]]".to_string();
    if sample.is_some() {
        expected = "[none, \"fallback\", false, \"map\", false, [true, true, true, true, true], [false, false, true]]".to_string();
    }
    assert_eq!(value.repr(), expected);
}

#[test]
fn vars_keys_are_sorted_and_map_contains_only_strings() {
    let mut interp = interp();
    let value = eval(
        &mut interp,
        "import std.env\nm = env.vars()\nks = m.keys()\nok = true\nprev = none\nfor k in ks {\n  if type(k) != \"string\" { ok = false }\n  if prev != none and not (prev < k) { ok = false }\n  if type(m[k]) != \"string\" { ok = false }\n  prev = k\n}\n[ok, length(ks) == length(m)]\n",
    );
    assert_eq!(value.repr(), "[true, true]");
}

#[test]
fn type_value_and_name_validation_errors() {
    let pairs = run_errors(
        "import std.env",
        &[
            "x = env.get(1)",
            "x = env.get(none)",
            "x = env.get(true, \"d\")",
            "x = env.get(\"K\", 42)",
            "x = env.get(\"K\", none)",
            "x = env.has(1)",
            "x = env.has([])",
            "x = env.remove(none)",
            "x = env.remove({})",
            "x = env.set(1, \"v\")",
            "x = env.set(\"K\", 1)",
            "x = env.set(\"K\", none)",
            "x = env.set(\"K\", true)",
            "x = env.get(\"\")",
            "x = env.has(\"\")",
            "x = env.remove(\"\")",
            "x = env.set(\"\", \"v\")",
            "x = env.get(\"A=B\")",
            "x = env.has(\"A=B\")",
            "x = env.remove(\"A=B\")",
            "x = env.set(\"A=B\", \"v\")",
            "x = env.get(\"A\\0B\")",
            "x = env.has(\"A\\0B\")",
            "x = env.remove(\"A\\0B\")",
            "x = env.set(\"A\\0B\", \"v\")",
            "x = env.set(\"K\", \"a\\0b\")",
        ],
    );
    let seen = kinds_and_messages(&pairs);
    assert_eq!(
        seen,
        [
            ("type", "get() name must be a string, got int"),
            ("type", "get() name must be a string, got none"),
            ("type", "get() name must be a string, got bool"),
            ("type", "get() default must be a string, got int"),
            ("type", "get() default must be a string, got none"),
            ("type", "has() name must be a string, got int"),
            ("type", "has() name must be a string, got list"),
            ("type", "remove() name must be a string, got none"),
            ("type", "remove() name must be a string, got map"),
            ("type", "set() name must be a string, got int"),
            ("type", "set() value must be a string, got int"),
            ("type", "set() value must be a string, got none"),
            ("type", "set() value must be a string, got bool"),
            ("value", "get() name must not be empty"),
            ("value", "has() name must not be empty"),
            ("value", "remove() name must not be empty"),
            ("value", "set() name must not be empty"),
            ("value", "get() name must not contain '='"),
            ("value", "has() name must not contain '='"),
            ("value", "remove() name must not contain '='"),
            ("value", "set() name must not contain '='"),
            ("value", "get() name must not contain a NUL character"),
            ("value", "has() name must not contain a NUL character"),
            ("value", "remove() name must not contain a NUL character"),
            ("value", "set() name must not contain a NUL character"),
            ("value", "set() value must not contain a NUL character"),
        ]
    );
}

#[test]
fn arity_and_keyword_errors() {
    let pairs = run_errors(
        "import std.env",
        &[
            "x = env.get()",
            "x = env.get(\"A\", \"B\", \"C\")",
            "x = env.set()",
            "x = env.set(\"A\")",
            "x = env.set(\"A\", \"B\", \"C\")",
            "x = env.remove()",
            "x = env.remove(\"A\", \"B\")",
            "x = env.has()",
            "x = env.has(\"A\", \"B\")",
            "x = env.vars(1)",
            "x = env.get(nope = \"A\")",
            "x = env.set(nope = \"A\", value = \"B\")",
            "x = env.remove(nope = \"A\")",
            "x = env.has(nope = \"A\")",
            "x = env.vars(x = 1)",
        ],
    );
    let seen = kinds_and_messages(&pairs);
    assert_eq!(
        seen,
        [
            ("arity", "get() expects 1 or 2 argument(s), got 0"),
            ("arity", "get() expects 1 or 2 argument(s), got 3"),
            ("arity", "set() expects 2 argument(s), got 0"),
            ("arity", "set() expects 2 argument(s), got 1"),
            ("arity", "set() expects 2 argument(s), got 3"),
            ("arity", "remove() expects 1 argument(s), got 0"),
            ("arity", "remove() expects 1 argument(s), got 2"),
            ("arity", "has() expects 1 argument(s), got 0"),
            ("arity", "has() expects 1 argument(s), got 2"),
            ("arity", "vars() expects 0 argument(s), got 1"),
            ("arity", "native function std.env.get() got an unexpected keyword argument 'nope'"),
            ("arity", "native function std.env.set() got an unexpected keyword argument 'nope'"),
            ("arity", "native function std.env.remove() got an unexpected keyword argument 'nope'"),
            ("arity", "native function std.env.has() got an unexpected keyword argument 'nope'"),
            ("arity", "native function std.env.vars() does not accept keyword arguments"),
        ]
    );

    let key = format!("LEVITAS_TEST_ENV_KW_{}", std::process::id());
    let mut interp = interp();
    let value = eval(
        &mut interp,
        &format!(
            r#"import std.env
key = "{key}"
out = []
out.append(env.has(name = key))
out.append(env.get(name = key))
out.append(env.get(name = key, default = "fallback"))
out.append(env.remove(name = key))
out.append(env.remove(name = key))
out"#
        ),
    );
    assert_eq!(
        value.repr(),
        "[false, none, \"fallback\", false, false]"
    );
}

#[test]
fn bare_interpreter_does_not_find_std_env() {
    let project = TempProject::new("bare");
    project.write("std/env.lv", "v = 999\nget = 0\n");
    let mut interp = Interpreter::new();
    interp.set_project_root(project.dir.clone());
    let stmts = parse("import std.env\n");
    let e = interp.run_repl(&stmts).expect_err("std.env must not resolve");
    assert_eq!(e.kind(), "io");
    assert!(e.msg().contains("module 'std.env' not found"), "{}", e.msg());
}

#[test]
fn bundled_registration_is_lazy_and_enables_std_env() {
    let project = TempProject::new("entry");
    project.write("std/env.lv", "v = 999\nget = 0\n");
    project.write(
        "main.lv",
        "import std.env\nfrom std.env import get, has, vars\nresult = [env.get == get, env.has == has, env.vars == vars, type(env), string(env)]\n",
    );
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("register bundled");
    interp
        .run_entry_file(&project.entry())
        .expect("entry should run");
    let stmts = parse("result\n");
    let v = interp
        .run_repl(&stmts)
        .expect("lookup result")
        .expect("result value");
    assert_eq!(
        v.repr(),
        "[true, true, true, \"module\", \"<module std.env>\"]"
    );
    // Registration alone does not install script bindings.
    let mut fresh = Interpreter::new();
    fresh.register_bundled_modules().expect("register bundled");
    let stmts = parse("env\n");
    let e = fresh.run_repl(&stmts).expect_err("env is not a builtin");
    assert_eq!(e.kind(), "undefined");
}
