use super::*;


#[test]
fn caller_locals_are_not_visible_in_callee() {
    let err = run_source(
        "function helper() { return x }\nfunction outer() {\n  x = 41\n  return helper()\n}\nouter()",
    )
    .unwrap_err();
    assert!(err.msg().contains("undefined variable 'x'"), "{}", err.msg());
}


#[test]
fn closure_does_not_capture_caller_locals() {
    let err = run_source(
        "function make() { return () => x }\nfunction caller() {\n  x = 7\n  return make()()\n}\ncaller()",
    )
    .unwrap_err();
    assert!(err.msg().contains("undefined variable 'x'"), "{}", err.msg());
}


#[test]
fn lexical_closure_capture_still_works() {
    let value = run_source(
        "function make() {\n  n = 10\n  return (d) => n + d\n}\nmake()(5)",
    )
    .unwrap()
    .expect("value");
    assert!(matches!(value, Value::Number(Number::Int(15))), "{}", value.repr());
}


#[test]
fn globals_are_visible_inside_functions() {
    let value = run_source("g = 3\nfunction f() { return g }\nf()").unwrap().expect("value");
    assert!(matches!(value, Value::Number(Number::Int(3))), "{}", value.repr());
}


#[test]
fn default_reading_later_param_is_uninitialized_local() {
    err_contains("function f(a=b, b=2) { return a }\nf()", "local variable 'b' is used before assignment");
    // No fall-through to a same-named global.
    err_contains("b=99\nfunction f(a=b, b=2) { return a }\nf()", "local variable 'b' is used before assignment");
    // Also when the later parameter is a method receiver in a default.
    err_contains("function f(a=b.append(1), b=[]) { return a }\nf()", "local variable 'b' is used before assignment");
}


#[test]
fn default_reading_body_local_is_uninitialized_local() {
    err_contains("function f(a=local) { local=5; return a }\nf()", "local variable 'local' is used before assignment");
    err_contains("local=99\nfunction f(a=local) { local=5; return a }\nf()", "local variable 'local' is used before assignment");
}


#[test]
fn default_may_read_globals_and_builtins() {
    // Global assigned after definition but before the call.
    assert_eq!(eval_repr("function f(a=g) { return a }\ng=42\nf()"), "42");
    assert_eq!(eval_repr("function f(a=length([1, 2, 3])) { return a }\nf()"), "3");
    assert_eq!(eval_repr("function f(a=string(7)) { return a }\nf()"), "\"7\"");
}


#[test]
fn binding_error_precedence_follows_spec_steps() {
    // Step 1 (too many positional) before step 2 (unknown keyword).
    err_contains("function f(a) { return a }\nf(1, 2, zz=3)", "function 'f' expects at most 1 argument(s), got 2");
    // Step 2 (unknown keyword) before step 3 (missing required).
    err_contains("function f(a, b=2) { return a }\nf(zz=1)", "function 'f' got an unexpected keyword argument 'zz'");
}


#[test]
fn binding_checks_complete_before_any_default_runs() {
    // Each default below would raise division by zero; the binding error
    // must win, proving defaults (and the body) never ran.
    err_contains("function f(a=1/0) { return a }\nf(1, 2)", "function 'f' expects at most 1 argument(s), got 2");
    err_contains("function f(a=1/0) { return a }\nf(zz=1)", "function 'f' got an unexpected keyword argument 'zz'");
    err_contains("function f(a, b=1/0) { return a }\nf(1, a=2)", "function 'f' got multiple values for argument 'a'");
    err_contains("function f(r, a=1/0) { return r }\nf()", "function 'f' missing required argument(s): 'r'");
    // Unknown keyword also beats a default side effect: the mark() call
    // in the default must not happen, proven by a raising default above.
}


#[test]
fn defaults_capture_enclosing_bindings_at_definition_time() {
    // Nested definition: default reads the enclosing local.
    assert_eq!(eval_repr("function make() { n=10; function inner(a=n+1) { return a } return inner() }\nmake()"), "11");
    // Snapshot is taken at definition time: later reassignment in the
    // defining scope is not visible to the default.
    assert_eq!(eval_repr("function make() { n=10; function inner(a=n) { return a } n=99; return inner() }\nmake()"), "10");
    // A default that is itself a closure captures the enclosing local.
    assert_eq!(eval_repr("function make() { n=5; function inner(f=()=>n) { return f() } return inner() }\nmake()"), "5");
    // A default can call a function captured from the enclosing scope.
    assert_eq!(eval_repr("function make() { function helper(x) { return x*3 } function inner(a=helper(4)) { return a } return inner() }\nmake()"), "12");
    // Enclosing parameters are captured into defaults too, whether the
    // inner function is a definition or a function expression.
    assert_eq!(eval_repr("function make(n) { function inner(a=n) { return a } return inner() }\nmake(7)"), "7");
    assert_eq!(eval_repr("function make() { n=10; g=function(a=n) { return a }; return g() }\nmake()"), "10");
    // Default is a lambda with its own default, closing over an outer local.
    assert_eq!(eval_repr("function make() { n=2; function inner(f=(x=n)=>x*10) { return f() } return inner() }\nmake()"), "20");
}


#[test]
fn nested_function_defaults_capture_like_the_body() {
    let source = "function make() { n=10; return (d=n) => d + 1 }\nmake()()";
    assert_eq!(eval_repr(source), "11");
    let source2 = "function make() { n=10; f=(d=n) => d + 1; n=99; return f() }\nmake()";
    assert_eq!(eval_repr(source2), "11");
}


#[test]
fn existing_calls_and_recursion_still_work() {
    assert_eq!(eval_repr("function fib(n) { if n < 2 { return n } return fib(n-1) + fib(n-2) }\nfib(10)"), "55");
    // Too few arguments for a plain function uses the §6.3 message.
    err_contains("function f(a, b) { return a }\nf(1)", "function 'f' missing required argument(s): 'b'");
    err_contains("function f(a, b) { return a }\nf(1, 2, 3)", "function 'f' expects at most 2 argument(s), got 3");
    // Non-callable values keep their existing error shape.
    err_contains("x=1\nx()", "cannot call value of type number");
}


#[test]
fn default_expression_control_flow_stays_in_callee_frame() {
    // A break/continue block arm in a default belongs to the callee frame:
    // it is an outside-loop error, never control flow for the caller's loop.
    assert_error(
        "function f(x = match 1 { _ => { break } }) {\n}\nwhile true {\n  f()\n  break\n}\n",
        "'break' outside a loop",
    );
    assert_error(
        "function f(x = match 1 { _ => { continue } }) {\n}\nwhile true {\n  f()\n  break\n}\n",
        "'continue' outside a loop",
    );
    // A return in a default returns from the callee, not the caller.
    assert_repr(
        "function f(x = match 1 { _ => { return 5 } }) {\n}\nfunction g() {\n  y = f()\n  return [y, \"g\"]\n}\ng()",
        "[5, \"g\"]",
    );
    // Returning from a default skips later defaults and the body.
    assert_repr(
        "function f(a = match 1 { _ => { return 7 } }, b = 1 / 0) { return a }\nf()",
        "7",
    );
    // The outside-loop error is catchable and finally still runs.
    assert_repr(
        "function f(x = match 1 { _ => { break } }) {\n}\nwhile true {\n  try { f() } catch e { result = [e.kind, e.message]\n  break }\n}\nresult",
        "[\"value\", \"'break' outside a loop\"]",
    );
}


#[test]
fn static_local_read_before_assignment_does_not_fall_back_to_global() {
    assert_error(r#"
g = 99
function f() {
  result = g
  g = 1
  return result
}
f()
"#, "local variable 'g' is used before assignment");
    assert_error(r#"
g = 99
function f() {
  if true { result = g }
  g = 1
  return result
}
f()
"#, "local variable 'g' is used before assignment");
}


#[test]
fn bare_assignment_in_function_writes_local_not_global() {
    assert_number(r#"
g = 99
function f() {
  g = 1
  return g
}
f()
"#, 1.0);
    assert_number(r#"
g = 99
function f() {
  g = 1
  return g
}
f()
g
"#, 99.0);
}


#[test]
fn compound_assignment_to_global_name_is_uninitialized_local() {
    assert_error(r#"
x = 100
function f() {
  x += 1
  return x
}
f()
"#, "local variable 'x' is used before assignment");
}


#[test]
fn compound_assignment_updates_initialized_local_and_top_level_global() {
    assert_number(r#"
function f() {
  x = 10
  x += 5
  x *= 2
  return x
}
f()
"#, 30.0);
    assert_number(r#"
x = 10
x += 5
x
"#, 15.0);
}


#[test]
fn parameter_shadows_captured_and_global() {
    assert_number(r#"
x = 100
function outer() {
  x = 10
  function inner(x) { return x }
  return inner(5)
}
outer()
"#, 5.0);
}


#[test]
fn local_assignment_shadows_captured_without_changing_outer() {
    assert_repr(r#"
function outer() {
  x = 10
  function inner() {
x = 20
return x
  }
  y = inner()
  return [y, x]
}
outer()
"#, "[20, 10]");
}


#[test]
fn uninitialized_local_shadows_captured_value() {
    assert_error(r#"
function grand() {
  x = 7
  function mid() {
result = x
x = 20
return result
  }
  return mid()
}
grand()
"#, "local variable 'x' is used before assignment");
}


#[test]
fn captured_value_shadows_global() {
    assert_number(r#"
v = 99
function outer() {
  v = 10
  function inner() { return v }
  return inner()
}
outer()
"#, 10.0);
}


#[test]
fn closure_snapshot_ignores_later_reassignment() {
    assert_number(r#"
function make() {
  n = 10
  f = () => n
  n = 99
  return f()
}
make()
"#, 10.0);
}


#[test]
fn closure_snapshot_is_cow_isolated_from_later_mutation() {
    assert_repr(r#"
function make() {
  xs = [1, 2]
  f = () => xs
  xs.append(3)
  xs[0] = 99
  return f()
}
make()
"#, "[1, 2]");
}


#[test]
fn closure_captures_each_loop_iteration_by_value() {
    assert_repr(r#"
function make() {
  fs = []
  for x in [1, 2, 3] { fs.append(() => x) }
  return [fs[0](), fs[1](), fs[2]()]
}
make()
"#, "[1, 2, 3]");
}


#[test]
fn uninitialized_outer_local_suppresses_capture() {
    assert_error(r#"
function outer() {
  function inner() { return y }
  y = 42
  return inner()
}
outer()
"#, "local variable 'y' is used before assignment");
}


#[test]
fn uninitialized_capture_suppresses_outer_captured_value() {
    assert_error(r#"
function grand() {
  y = 7
  function outer() {
function inner() { return y }
y = 42
return inner()
  }
  return outer()
}
grand()
"#, "local variable 'y' is used before assignment");
}


#[test]
fn nested_closure_capture_merging_precedence() {
    assert_number(r#"
function a() {
  x = 1
  y = 10
  function b() {
x = 2
function c() { return x + y }
return c()
  }
  return b()
}
a()
"#, 12.0);
}


#[test]
fn nested_named_function_recursion() {
    assert_number(r#"
function outer() {
  function fact(n) {
if n <= 1 { return 1 }
return n * fact(n - 1)
  }
  return fact(5)
}
outer()
"#, 120.0);
}


#[test]
fn named_function_expression_recursion() {
    assert_number(r#"
fact = function fact(n) {
  if n <= 1 { return 1 }
  return n * fact(n - 1)
}
fact(5)
"#, 120.0);
}


#[test]
fn top_level_mutual_recursion_via_globals() {
    assert_bool(r#"
function is_even(n) {
  if n == 0 { return true }
  return is_odd(n - 1)
}
function is_odd(n) {
  if n == 0 { return false }
  return is_even(n - 1)
}
is_even(10)
"#, true);
}


#[test]
fn globals_are_looked_up_dynamically_not_captured() {
    assert_number(r#"
g = 1
function f() { return g }
g = 2
f()
"#, 2.0);
    assert_number(r#"
g = 1
function outer() {
  function inner() { return g }
  return inner
}
f = outer()
g = 2
f()
"#, 2.0);
}


#[test]
fn binding_and_keyword_errors_are_catchable_with_arity_kind() {
    let prefix = "function f(a, b=2) { return a }\nxs=[]\n";
    assert_eq!(eval_repr(&format!("{}try {{ y = f(1, 2, 3) }} catch e {{ result = [e.kind, e.message] }}\nresult", prefix)), "[\"arity\", \"function 'f' expects at most 2 argument(s), got 3\"]");
    assert_eq!(eval_repr("function g(a, b) { return a }\ntry { y = g(1) } catch e { result = [e.kind, e.message] }\nresult"), "[\"arity\", \"function 'g' missing required argument(s): 'b'\"]");
    assert_eq!(eval_repr(&format!("{}try {{ y = f(1, zz=2) }} catch e {{ result = [e.kind, e.message] }}\nresult", prefix)), "[\"arity\", \"function 'f' got an unexpected keyword argument 'zz'\"]");
    assert_eq!(eval_repr(&format!("{}try {{ y = f(1, a=2) }} catch e {{ result = [e.kind, e.message] }}\nresult", prefix)), "[\"arity\", \"function 'f' got multiple values for argument 'a'\"]");
    assert_eq!(eval_repr("try { y = length(x=[1]) } catch e { result = [e.kind, e.message] }\nresult"), "[\"arity\", \"length() does not accept keyword arguments\"]");
    assert_eq!(eval_repr(&format!("{}try {{ xs.append(v=1) }} catch e {{ result = [e.kind, e.message] }}\nresult", prefix)), "[\"arity\", \"append() does not accept keyword arguments\"]");
}


#[test]
fn global_container_mutation_from_function_persists() {
    assert_repr(r#"
g = [1]
function f() {
  g.append(2)
  g[0] = 99
  return g
}
f()
g
"#, "[99, 2]");
    assert_number(r#"
m = {}
function f() { m["k"] = 7 }
f()
m["k"]
"#, 7.0);
}


#[test]
fn global_container_mutation_is_cow_isolated_from_alias() {
    assert_repr(r#"
g = [1]
h = g
function f() { g.append(2) }
f()
h
"#, "[1]");
}


#[test]
fn copy_of_captured_value_is_locally_mutable() {
    assert_repr(r#"
function outer() {
  xs = [1, 2]
  function inner() {
ys = xs.copy()
ys.append(3)
return ys
  }
  return [inner(), xs]
}
outer()
"#, "[[1, 2, 3], [1, 2]]");
}


#[test]
fn destructuring_binds_nested_locals() {
    assert_number(r#"
function f() {
  [a, [b, c]] = [1, [2, 3]]
  return a + b + c
}
f()
"#, 6.0);
    assert_number(r#"
[a, [b, c]] = [1, [2, 3]]
a + b + c
"#, 6.0);
}


#[test]
fn destructuring_evaluates_rhs_first_and_binds_locals() {
    assert_repr(r#"
log = []
function rhs() {
  log.append(1)
  return [10, 20]
}
[a, b] = rhs();
result = [log, a, b]
result
"#, "[[1], 10, 20]");
    assert_number(r#"
x = 99
function f() {
  [x, y] = [1, 2]
  return x + y
}
f()
"#, 3.0);
}


#[test]
fn destructuring_read_before_assignment_is_uninitialized_local() {
    assert_error(r#"
v = 99
function f() {
  result = v;
  [v] = [1]
  return result
}
f()
"#, "local variable 'v' is used before assignment");
}


#[test]
fn loop_variable_remains_bound_after_loop() {
    assert_repr(r#"
function f() {
  total = 0
  for x in [1, 2, 3] { total += x }
  return [total, x]
}
f()
"#, "[6, 3]");
    assert_number(r#"
for x in [1, 2] {}
x
"#, 2.0);
}


#[test]
fn loop_variable_is_static_local_before_loop() {
    assert_error(r#"
x = 99
function f() {
  result = x
  for x in [1] {}
  return result
}
f()
"#, "local variable 'x' is used before assignment");
}


#[test]
fn for_pattern_destructuring_remains_bound() {
    assert_repr(r#"
function f() {
  total = 0
  for [a, b] in [[1, 2], [3, 4]] { total += a + b }
  return [total, a, b]
}
f()
"#, "[10, 3, 4]");
}


#[test]
fn no_block_scope_if_bindings_remain_in_frame() {
    assert_number(r#"
function f() {
  if true { y = 5 }
  return y
}
f()
"#, 5.0);
    assert_number(r#"
function f() {
  n = 0
  while n < 1 {
z = 9
n += 1
  }
  return z
}
f()
"#, 9.0);
}


#[test]
fn nested_function_bindings_do_not_leak_to_enclosing() {
    assert_error(r#"
function outer() {
  function inner() {
z = 5
return z
  }
  inner()
  return z
}
outer()
"#, "undefined variable 'z'");
}


#[test]
fn nested_function_name_is_enclosing_local_before_definition() {
    assert_error(r#"
function outer() {
  result = inner
  function inner() { return 1 }
  return result
}
outer()
"#, "local variable 'inner' is used before assignment");
}


#[test]
fn builtins_can_be_shadowed_by_parameters_and_locals() {
    assert_number(r#"
function f(print) { return print }
f(42)
"#, 42.0);
    assert_number(r#"
function g() {
  length = 5
  return length
}
g()
"#, 5.0);
}


#[test]
fn uninitialized_local_never_falls_back_to_builtin() {
    assert_error(r#"
function f() {
  x = print
  print = 42
  return x
}
f()
"#, "local variable 'print' is used before assignment");
}


#[test]
fn catch_binding_is_function_wide_local_before_try() {
    assert_error(r#"
e = "global"
function f() {
  result = e
  try { throw "boom" } catch e { }
  return result
}
f()
"#, "local variable 'e' is used before assignment");
}


#[test]
fn catch_binding_binds_error_locally_and_remains_after_try() {
    assert_repr(r#"
function f() {
  try { throw "boom" } catch e { note = e.kind }
  return [e.kind, e.message, note]
}
f()
"#, "[\"user\", \"boom\", \"user\"]");
    assert_repr(r#"
e = "global"
function f() {
  try { throw "x" } catch e { }
  return e.kind
}
f()
"#, "\"user\"");
}


#[test]
fn elif_branches_share_the_function_frame() {
    assert_repr(r#"
function f(x) {
  if x == 1 { y = "one" } elif x == 2 { y = "two" } else { y = "other" }
  return y
}
[f(1), f(2), f(3)]
"#, "[\"one\", \"two\", \"other\"]");
    assert_error(r#"
y = "global"
function f(x) {
  result = y
  if x == 1 { y = "one" } elif x == 2 { y = "two" }
  return result
}
f(2)
"#, "local variable 'y' is used before assignment");
}


#[test]
fn finally_return_flow_and_finally_bindings_remain_bound() {
    assert_repr(r#"
g = []
function f() {
  try { g.append("t"); return 7 } finally { g.append("f") }
}
r = f()
result = [r, g]
result
"#, "[7, [\"t\", \"f\"]]");
    assert_number(r#"
function f() {
  try { throw "x" } catch e { } finally { z = 5 }
  return z
}
f()
"#, 5.0);
}


#[test]
fn closure_captures_catch_binding_and_uninitialized_catch_suppresses() {
    assert_repr(r#"
function f() {
  try { throw "hi" } catch e { g = () => e.message }
  return g()
}
f()
"#, "\"hi\"");
    assert_error(r#"
function f() {
  g = () => e
  try { throw "hi" } catch e { }
  return g()
}
f()
"#, "local variable 'e' is used before assignment");
}


#[test]
fn scoping_error_kinds_match_upstream_catalogue() {
    assert_repr(r#"
function outer() {
  xs = [1]
  function inner() {
try { xs.append(2) } catch e { return [e.kind, e.message] }
return ["no-error"]
  }
  return inner()
}
outer()
"#, "[\"immutable\", \"cannot mutate captured binding 'xs' (captured by value; use a cell)\"]");
    assert_repr(r#"
x = 99
function f() {
  try { result = x; x = 1 } catch e { return [e.kind, e.message] }
  return "no-error"
}
f()
"#, "[\"undefined\", \"local variable 'x' is used before assignment\"]");
    assert_repr(r#"
result = "none"
try { print.append(1) } catch e { result = [e.kind, e.message] }
result
"#, "[\"undefined\", \"undefined variable 'print'\"]");
}
