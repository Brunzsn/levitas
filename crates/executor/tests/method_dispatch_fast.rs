//! Fast-path and diagnostics coverage for local read-only method calls,
//! dynamic builtin values, and namespace module-export calls (issue #201).

use levitas_executor::Interpreter;

fn run_vm(src: &str) -> String {
    let tokens = levitas_syntax::lexer::lex(src).expect("lex");
    let stmts = levitas_syntax::parser::parse(tokens).expect("parse");
    let mut interp = Interpreter::new();
    match interp.run_repl(&stmts) {
        Ok(Some(v)) => format!("ok:{}", v.repr()),
        Ok(None) => "ok:none".to_string(),
        Err(e) => format!("err:{}:{}:{}", e.kind(), e.msg(), e.line()),
    }
}

fn run_process_vm(src: &str) -> String {
    let tokens = levitas_syntax::lexer::lex(src).expect("lex");
    let stmts = levitas_syntax::parser::parse(tokens).expect("parse");
    let mut interp = Interpreter::new();
    interp.register_bundled_modules().expect("bundled modules");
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

fn check_process(name: &str, src: &str, expected: &str) {
    let actual = run_process_vm(src);
    assert_eq!(actual, expected, "case {name}:\nsource:\n{src}");
}

#[test]
fn local_readonly_methods_fast_path_results() {
    check(
        "containers_and_strings",
        concat!(
            "s = \"the quick brown fox jumps over the lazy dog\"\n",
            "xs = [1, 2, 3, 4]\n",
            "m = {\"a\": 1, \"b\": 2}\n",
            "bs = b\"hi\"\n",
            "nums = [1, 2, 1, 3, 1]\n",
            "[xs.length(), bs.length(), s.length(), m.length(),\n",
            " m.get(\"b\"), m.get(\"z\"), m.get(\"z\", 9),\n",
            " xs.get(0), xs.get(-1), bs.get(1),\n",
            " xs.index(2), nums.count(1),\n",
            " s.contains(\"brown\"), s.contains(\"zebra\"),\n",
            " s.starts_with(\"the\"), s.ends_with(\"dog\"),\n",
            " s.find(\"brown\"), s.find(\"zebra\"),\n",
            " bs.contains(b\"i\"), bs.contains(255), bs.find(b\"i\"), bs.find(255),\n",
            " xs.copy() == xs, s.copy() == s, m.copy() == m]\n",
        ),
        "ok:[4, 2, 43, 2, 2, none, 9, 1, 4, 105, 1, 3, true, false, true, true, 10, -1, true, false, 1, -1, true, true, true]",
    );
    check(
        "unicode_string_find_and_length",
        concat!(
            "s = \"héllo\"\n",
            "[s.length(), s.find(\"l\"), s.find(\"é\"), s.contains(\"é\"),\n",
            " s.starts_with(\"h\"), s.ends_with(\"o\")]\n",
        ),
        "ok:[5, 2, 1, true, true, true]",
    );
    check(
        "map_get_default_hit_and_miss",
        "m = {\"a\": 1}\n[m.get(\"a\", 9), m.get(\"z\", 9), m.get(\"z\"), m.has(\"a\"), m.contains(\"z\")]\n",
        "ok:[1, 9, none, true, false]",
    );
    check(
        "readonly_loop",
        "xs = [1, 2, 3, 4]\ns = 0\nfor i in range(100) { s += xs.length() }\ns\n",
        "ok:400",
    );
}

#[test]
fn local_readonly_fast_path_diagnostics_stay_exact() {
    let cases = [
        (
            "contains_no_args",
            "s = \"x\"\ns.contains()\n",
            "err:arity:contains() expects 1 argument(s), got 0:2",
        ),
        (
            "starts_with_two_args",
            "s = \"x\"\ns.starts_with(\"a\", \"b\")\n",
            "err:arity:starts_with() expects 1 argument(s), got 2:2",
        ),
        (
            "find_wrong_type",
            "s = \"x\"\ns.find(1)\n",
            "err:type:find() argument must be a string, got number:2",
        ),
        (
            "ends_with_wrong_type",
            "s = \"x\"\ns.ends_with(none)\n",
            "err:type:ends_with() argument must be a string, got none:2",
        ),
        (
            "contains_keyword",
            "s = \"x\"\ns.contains(x = \"x\")\n",
            "err:arity:contains() does not accept keyword arguments:2",
        ),
        (
            "length_extra_arg",
            "xs = [1]\nxs.length(1)\n",
            "err:arity:length() expects 0 argument(s), got 1:2",
        ),
        (
            "map_get_missing_args",
            "m = {\"a\": 1}\nm.get()\n",
            "err:arity:get() expects 1 or 2 argument(s), got 0:2",
        ),
        (
            "map_get_too_many_args",
            "m = {\"a\": 1}\nm.get(\"a\", 2, 3)\n",
            "err:arity:get() expects 1 or 2 argument(s), got 3:2",
        ),
        (
            "map_get_nan_key",
            "m = {\"a\": 1}\nm.get(float(\"NaN\"))\n",
            "err:value:cannot use NaN as a map key:2",
        ),
        (
            "map_get_keyword",
            "m = {\"a\": 1}\nm.get(k = \"a\")\n",
            "err:arity:get() does not accept keyword arguments:2",
        ),
        (
            "map_has_two_args",
            "m = {\"a\": 1}\nm.has(1, 2)\n",
            "err:arity:has() expects 1 argument(s), got 2:2",
        ),
        (
            "bytes_contains_wrong_type",
            "b = b\"hi\"\nb.contains(\"x\")\n",
            "err:type:contains() argument must be a byte integer or bytes, got string:2",
        ),
        (
            "bytes_find_byte_range",
            "b = b\"hi\"\nb.find(256)\n",
            "err:value:byte value must be in 0..255:2",
        ),
        (
            "list_get_bounds",
            "xs = [1]\nxs.get(5)\n",
            "err:index:index out of bounds: 5 (length 1):2",
        ),
        (
            "list_get_wrong_key_type",
            "xs = [1]\nxs.get(\"a\")\n",
            "err:type:index must be a number, got string:2",
        ),
        (
            "list_index_missing",
            "xs = [1]\nxs.index(2)\n",
            "err:value:index: value not in list: 2:2",
        ),
        (
            "bytes_get_bounds",
            "b = b\"hi\"\nb.get(-3)\n",
            "err:index:index out of bounds: -3 (length 2):2",
        ),
        (
            "undefined_receiver",
            "function f() {\n  xs.length()\n  xs = [1]\n  return xs\n}\nf()\n",
            "err:undefined:local variable 'xs' is used before assignment:2",
        ),
        (
            "undefined_default_arg_after_hit",
            "function f() {\n  m = {\"a\": 1}\n  return m.get(\"a\", z)\n  z = 2\n}\nf()\n",
            "err:undefined:local variable 'z' is used before assignment:3",
        ),
    ];
    for (name, src, expected) in cases {
        check(name, src, expected);
    }
}

#[test]
fn dynamic_builtin_values_fast_path_results_and_errors() {
    check(
        "dynamic_builtin_values",
        concat!(
            "f = abs\n",
            "g = length\n",
            "h = type\n",
            "mn = min\n",
            "[f(-3), f(4), f(-2.5), g([1, 2, 3]), g(\"héllo\"), g(b\"abc\"),\n",
            " h(1), h(\"x\"), mn(3, 1, 2)]\n",
        ),
        "ok:[3, 4, 2.5, 3, 5, 3, \"number\", \"string\", 1]",
    );
    check(
        "dynamic_builtin_loop",
        "f = abs\ns = 0\nfor i in range(100) { s += f(-i) }\ns\n",
        "ok:4950",
    );
    check(
        "dynamic_non_pure_builtin",
        "f = args\nf()\n",
        "ok:[]",
    );
    let cases = [
        (
            "abs_missing_arg",
            "f = abs\nf()\n",
            "err:arity:abs() expects 1 argument(s), got 0:2",
        ),
        (
            "abs_extra_arg",
            "f = abs\nf(1, 2)\n",
            "err:arity:abs() expects 1 argument(s), got 2:2",
        ),
        (
            "abs_wrong_type",
            "f = abs\nf(\"x\")\n",
            "err:type:abs() argument must be a number, got string:2",
        ),
        (
            "abs_keyword",
            "f = abs\nf(1, x = 2)\n",
            "err:arity:abs() does not accept keyword arguments:2",
        ),
        (
            "abs_overflow",
            "f = abs\nf(-9223372036854775807 - 1)\n",
            "err:value:integer overflow:2",
        ),
        (
            "length_wrong_type",
            "f = length\nf(1)\n",
            "err:type:length() of 1 (type number):2",
        ),
        (
            "undefined_builtin_arg",
            "function run() {\n  f = abs\n  return f(y)\n  y = 1\n}\nrun()\n",
            "err:undefined:local variable 'y' is used before assignment:3",
        ),
        (
            "non_callable_dynamic_value",
            "f = 5\nf(1)\n",
            "err:type:cannot call value of type number (5):2",
        ),
    ];
    for (name, src, expected) in cases {
        check(name, src, expected);
    }
}

#[test]
fn namespace_module_export_calls_and_diagnostics() {
    check_process(
        "pid_namespace_call",
        "import std.process as process\nfunction run() {\n  s = 0\n  for i in range(100) { s += process.pid() }\n  return [process.pid() > 0, s == process.pid() * 100]\n}\nrun()\n",
        "ok:[true, true]",
    );
    check_process(
        "missing_export_call",
        "import std.process as process\nprocess.nosuch()\n",
        "err:key:module 'std.process' has no exported name 'nosuch': module has no method 'nosuch':2",
    );
    check_process(
        "private_export_call",
        "import std.process as process\nprocess._hidden()\n",
        "err:value:name '_hidden' in module 'std.process' is private:2",
    );
    check_process(
        "namespace_call_keyword_error",
        "import std.process as process\nprocess.pid(x = 1)\n",
        "err:arity:native function std.process.pid() does not accept keyword arguments:2",
    );
}
