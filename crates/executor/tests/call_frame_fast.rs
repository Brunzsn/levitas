//! Synchronous user-function call/return fast-path coverage (issue #202):
//! recursive/direct/dynamic/closure calls, default and keyword binding,
//! mixed keyword calls, self materialization, pooled-frame reuse, and exact
//! fallback diagnostics.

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

fn check(name: &str, src: &str, expected: &str) {
    let actual = run_vm(src);
    assert_eq!(actual, expected, "case {name}:\nsource:\n{src}");
}

#[test]
fn call_frame_fast_path_shapes_and_results() {
    check(
        "recursive_fib_loop",
        concat!(
            "function fib(n) {\n",
            "  if n <= 1 { return n }\n",
            "  return fib(n - 1) + fib(n - 2)\n",
            "}\n",
            "s = 0\n",
            "for i in range(3) { s += fib(14) }\n",
            "s\n",
        ),
        "ok:1131",
    );
    check(
        "mutual_recursion",
        concat!(
            "function even(n) {\n",
            "  if n == 0 { return true }\n",
            "  return odd(n - 1)\n",
            "}\n",
            "function odd(n) {\n",
            "  if n == 0 { return false }\n",
            "  return even(n - 1)\n",
            "}\n",
            "[even(12), odd(12), even(7), odd(7)]\n",
        ),
        "ok:[true, false, false, true]",
    );
    check(
        "defaults_keywords_mixed_and_omitted",
        concat!(
            "function f(a, b = 2, c = 3) { return a + b + c }\n",
            "s = 0\n",
            "for i in range(10) {\n",
            "  s += f(i) + f(i, 5, 6) + f(c = 9, a = i) + f(i, c = 9) + f(a = i, b = 4)\n",
            "}\n",
            "[f(1), f(1, 5, 6), f(c = 9, a = 1), f(1, c = 9), f(a = 1, b = 4), s]\n",
        ),
        "ok:[6, 12, 12, 12, 8, 675]",
    );
    check(
        "dependent_default_with_keyword_omission",
        concat!(
            "function f(a, b = a + 1, c = 100) { return [a, b, c] }\n",
            "[f(1), f(1, 10), f(a = 2), f(a = 2, c = 7), f(4, c = 5)]\n",
        ),
        "ok:[[1, 2, 100], [1, 10, 100], [2, 3, 100], [2, 3, 7], [4, 5, 5]]",
    );
    check(
        "closures_higher_order_and_nested",
        concat!(
            "function make(k) { return x => x + k }\n",
            "function apply(fn, x) { return fn(x) }\n",
            "function make1(a) { return function(b) { return function(c) { return a + b + c } } }\n",
            "add = (a, b) => a + b\n",
            "f = make(3)\n",
            "s = 0\n",
            "for i in range(20) { s += f(i) + add(i, 2) + apply(f, i) }\n",
            "[s, f(4), apply(make(5), 4), add(2, 3), make1(1)(2)(3)]\n",
        ),
        "ok:[730, 7, 9, 5, 6]",
    );
    check(
        "function_expression_self_recursion",
        concat!(
            "fact = function f(n) {\n",
            "  if n <= 1 { return 1 }\n",
            "  return n * f(n - 1)\n",
            "}\n",
            "[fact(5), fact(0)]\n",
        ),
        "ok:[120, 1]",
    );
    check(
        "closure_snapshot_semantics",
        concat!(
            "function run() {\n",
            "  x = 1\n",
            "  f = () => x\n",
            "  x = 2\n",
            "  s = 0\n",
            "  for i in range(5) { s += f() }\n",
            "  return s\n",
            "}\n",
            "run()\n",
        ),
        "ok:5",
    );
}

#[test]
fn call_frame_fast_path_fallback_diagnostics_are_exact() {
    check(
        "unexpected_keyword_after_fast_calls",
        concat!(
            "function f(a, b = 2) { return a + b }\n",
            "s = 0\n",
            "for i in range(5) { s += f(i) }\n",
            "f(1, c = 3)\n",
        ),
        "err:arity:function 'f' got an unexpected keyword argument 'c':4",
    );
    check(
        "multiple_values_positional_and_keyword",
        "function f(a, b = 2) { return a + b }\nf(1, a = 2)\n",
        "err:arity:function 'f' got multiple values for argument 'a':2",
    );
    check(
        "missing_required_with_keyword",
        "function f(a, b = 2) { return a + b }\nf(b = 3)\n",
        "err:arity:function 'f' missing required argument(s): 'a':2",
    );
    check(
        "missing_required_after_fast_keyword_calls",
        concat!(
            "function f(a, b = 2) { return a + b }\n",
            "s = 0\n",
            "for i in range(4) { s += f(i, b = i) }\n",
            "f(b = 5)\n",
        ),
        "err:arity:function 'f' missing required argument(s): 'a':4",
    );
    check(
        "deferred_unset_arg_precedes_keyword_error",
        concat!(
            "function f(a) { return a }\n",
            "function g() {\n",
            "  return f(x, z = 1)\n",
            "  x = 2\n",
            "}\n",
            "g()\n",
        ),
        "err:undefined:local variable 'x' is used before assignment:3",
    );
    check(
        "deferred_unset_arg_precedes_multiple_values",
        concat!(
            "function f(a) { return a }\n",
            "function g() {\n",
            "  return f(x, a = 1)\n",
            "  x = 2\n",
            "}\n",
            "g()\n",
        ),
        "err:undefined:local variable 'x' is used before assignment:3",
    );
    check(
        "unset_return_register_falls_back",
        concat!(
            "function f() {\n",
            "  return x\n",
            "  x = 1\n",
            "}\n",
            "f()\n",
        ),
        "err:undefined:local variable 'x' is used before assignment:2",
    );
    check(
        "callee_error_line_after_fast_frames",
        concat!(
            "function recur(n) {\n",
            "  if n == 0 { return nope }\n",
            "  return recur(n - 1)\n",
            "}\n",
            "function run() { return recur(3) }\n",
            "run()\n",
        ),
        "err:undefined:undefined variable 'nope':2",
    );
    check(
        "wrong_arity_positional_after_fast_frames",
        concat!(
            "function f(a, b = 2) { return a + b }\n",
            "s = 0\n",
            "for i in range(3) { s += f(i) }\n",
            "f(1, 2, 3)\n",
        ),
        "err:arity:function 'f' expects at most 2 argument(s), got 3:4",
    );
}

#[test]
fn wide_keyword_parameter_list_falls_back_exact() {
    let params: Vec<String> = (0..70).map(|i| format!("p{i}")).collect();
    let args: Vec<String> = (0..70).map(|i| format!("p{i} = {i}")).collect();
    let src = format!(
        "function wide({}) {{ return p0 + p69 }}\nwide({})\n",
        params.join(", "),
        args.join(", ")
    );
    check("wide_keywords", &src, "ok:69");
}
