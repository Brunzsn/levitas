use super::*;


#[cfg(feature = "vm-counters")]
#[test]
fn vm_counters_track_steps_and_are_deterministic() {
    let source = "function add_one(x) { return x + 1 }\ntotal = 0\nfor i in range(8) { total = add_one(total) }\ntotal";
    let tokens = lexer::lex(source).unwrap();
    let stmts = parser::parse(tokens).unwrap();
    let mut first = Interpreter::new();
    first.run_repl(&stmts).unwrap();
    let first_counts = first.vm_counters().clone();
    assert!(first_counts.steps > 0);
    assert_eq!(
        first_counts.steps,
        first_counts.opcodes.iter().sum::<u64>()
    );
    assert!(
        first_counts.opcodes[vm::bytecode::core_isa::CoreOp::LoopJump.opcode() as usize] > 0
    );
    assert!(first_counts.calls > 0);

    let mut second = Interpreter::new();
    second.run_repl(&stmts).unwrap();
    let second_counts = second.vm_counters();
    assert_eq!(first_counts.steps, second_counts.steps);
    assert_eq!(first_counts.opcodes, second_counts.opcodes);
    assert_eq!(first_counts.calls, second_counts.calls);
    assert_eq!(first_counts.method_calls, second_counts.method_calls);
    assert_eq!(first_counts.awaits, second_counts.awaits);

    second.reset_vm_counters();
    assert_eq!(second.vm_counters().steps, 0);
}


#[test]
fn async_functions_and_top_level_await_run() {
    assert_eq!(ok_value("async function f() { return 1 }\nawait f()").repr(), "1");
    assert_eq!(ok_value("x = async () => 2\nawait x()").repr(), "2");
    // Synchronous programs are unaffected.
    assert_eq!(ok_value("function f() { return 1 }\nf()").repr(), "1");
}


#[test]
fn repetition_counts() {
    assert_display("\"ab\" * 3", "ababab");
    assert_display("3 * \"ab\"", "ababab");
    assert_eq!(eval_repr("[1, 2] * 2"), "[1, 2, 1, 2]");
    assert_display("\"a\" * 0", "");
    assert_display("\"a\" * -3", "");
    assert_eq!(eval_repr("[1] * 0"), "[]");
    // Repeat counts require actual int values (SPEC 5.7); floats reject.
    assert_error("\"a\" * 2.0", "repeat count must be an integer, got float");
    assert_error("\"a\" * 2.5", "repeat count must be an integer, got float");
    assert_error("2.0 * \"a\"", "repeat count must be an integer, got float");
    assert_error("[1] * 2.0", "repeat count must be an integer, got float");
    assert_error("b\"a\" * 2.0", "repeat count must be an integer, got float");
    assert_int("length(\"a\" * 1000000)", 1000000);
    assert_error("\"a\" * 1000001", "repeat count is too large");
    assert_error("9223372036854775807 * \"a\"", "repeat count is too large");
}


#[test]
fn integer_requirement_applications() {
    // Valid int sites still work.
    assert_int("[10, 20, 30][1]", 20);
    assert_display("\"abc\"[1]", "b");
    assert_int("[10, 20, 30].get(1)", 20);
    assert_int("l = [10, 20, 30]\nl.pop(1)", 20);
    assert_eq!(eval_repr("l = [1, 3]\nl.insert(1, 2)\nl"), "[1, 2, 3]");
    assert_eq!(eval_repr("[1, 2, 3, 4][1:3]"), "[2, 3]");
    assert_eq!(eval_repr("[1, 2, 3, 4, 5][::2]"), "[1, 3, 5]");
    assert_display("\"abcd\"[1:3]", "bc");
    assert_eq!(eval_repr("l = [1, 2]\nl[1] = 99\nl"), "[1, 99]");
    assert_eq!(eval_repr("[0, 1, 2][::9223372036854775807]"), "[0]");
    assert_eq!(eval_repr("s = -9223372036854775807 - 1; [0, 1, 2][::s]"), "[2]");
    // Every int-only site rejects floats (SPEC 5.7; no float coercion).
    for (src, expected) in [
        ("[10, 20, 30][1.0]", "index must be an integer, got float"),
        ("\"abc\"[1.0]", "index must be an integer, got float"),
        ("[10, 20, 30].get(1.0)", "index must be an integer, got float"),
        ("l = [10, 20, 30]\nl.pop(1.0)", "index must be an integer, got float"),
        ("l = [1, 3]\nl.insert(1.0, 2)", "insert index must be an integer, got float"),
        ("[1, 2, 3, 4][1.0:3.0]", "slice index must be an integer, got float"),
        ("[1, 2, 3, 4, 5][::2.0]", "slice step must be an integer, got float"),
        ("\"abcd\"[1.0:3.0]", "slice index must be an integer, got float"),
        ("l = [1, 2]\nl[1.0] = 99", "index must be an integer, got float"),
        ("[1][1.5]", "index must be an integer, got float"),
        ("[1][\"a\"]", "index must be an integer, got string"),
        ("[1][9007199254740992.0]", "index must be an integer, got float"),
        ("[1, 2, 3][::1.5]", "slice step must be an integer, got float"),
        ("[1, 2, 3][\"a\":]", "slice index must be an integer, got string"),
        ("l = [1]\nl.insert(1.5, 9)", "insert index must be an integer, got float"),
        ("exit(1.5)", "exit() argument must be an integer, got float"),
        ("exit(\"a\")", "exit() argument must be an integer, got string"),
        ("range(1.0)", "range() argument must be an integer, got float"),
        ("range(0, 3, 1.0)", "range() argument must be an integer, got float"),
    ] {
        assert_error(src, expected);
    }
    assert_error("[1][9007199254740993]", "index out of bounds: 9007199254740993 (length 1)");
}


#[test]
fn defaults_and_keyword_combinations() {
    let source = "function f(a, b=2, c=3) { return [a, b, c] };[f(1), f(1, 5), f(1, c=9), f(a=1, c=9), f(c=9, a=1), f(1, 5, c=9), f(b=8, a=1), f(a=1, b=7, c=6)]";
    assert_eq!(eval_repr(source), "[[1, 2, 3], [1, 5, 3], [1, 2, 9], [1, 2, 9], [1, 2, 9], [1, 5, 9], [1, 8, 3], [1, 7, 6]]");
}


#[test]
fn required_params_can_be_supplied_by_keyword_in_any_order() {
    let source = "function f(a, b, c=30) { return [a, b, c] };[f(c=3, b=2, a=1), f(1, b=2), f(b=2, a=1)]";
    assert_eq!(eval_repr(source), "[[1, 2, 3], [1, 2, 30], [1, 2, 30]]");
}


#[test]
fn defaults_read_earlier_params_and_earlier_defaults() {
    let source = "function f(a, b=a+1, c=b+1) { return [a, b, c] }\nfunction g(a=2, b=a*10) { return b };[f(1), f(3), f(a=10), g(), g(5)]";
    assert_eq!(eval_repr(source), "[[1, 2, 3], [3, 4, 5], [10, 11, 12], 20, 50]");
}


#[test]
fn defaults_are_fresh_per_call() {
    let source = "function counter(xs=[]) { xs.append(1); return xs };[counter(), counter(), counter()]";
    assert_eq!(eval_repr(source), "[[1], [1], [1]]");
    // A fresh default list is not shared with a supplied argument either.
    let source2 = "function f(xs=[9]) { return xs }\na=f()\na.append(8);[f(), a]";
    assert_eq!(eval_repr(source2), "[[9], [9, 8]]");
}


#[test]
fn defaults_not_evaluated_at_definition_time() {
    let source = "log=[]\nfunction mark(v) { log.append(v); return v }\nfunction f(a=mark(1), b=mark(2)) { return [a, b] }\nlog";
    assert_eq!(eval_repr(source), "[]");
}


#[test]
fn defaults_evaluated_left_to_right_only_when_omitted() {
    let prefix = "log=[]\nfunction mark(v) { log.append(v); return v }\nfunction f(a=mark(1), b=mark(2), c=mark(3)) { return [a, b, c] }\n";
    // All omitted: declaration order.
    assert_eq!(eval_repr(&format!("{}r=f();[r, log]", prefix)), "[[1, 2, 3], [1, 2, 3]]");
    // Leading supplied positionally: its default is skipped.
    assert_eq!(eval_repr(&format!("{}r=f(9);[r, log]", prefix)), "[[9, 2, 3], [2, 3]]");
    // Supplied by keyword (out of declaration order): only the rest run,
    // still in declaration order.
    assert_eq!(eval_repr(&format!("{}r=f(c=99);[r, log]", prefix)), "[[1, 2, 99], [1, 2]]");
    assert_eq!(eval_repr(&format!("{}r=f(b=20);[r, log]", prefix)), "[[1, 20, 3], [1, 3]]");
    // All supplied: no default runs at all.
    assert_eq!(eval_repr(&format!("{}r=f(7, 8, 9);[r, log]", prefix)), "[[7, 8, 9], []]");
    assert_eq!(eval_repr(&format!("{}r=f(a=7, b=8, c=9);[r, log]", prefix)), "[[7, 8, 9], []]");
}


#[test]
fn supplied_arguments_skip_defaults_that_would_raise() {
    assert_eq!(eval_repr("function f(a=missing_name) { return a }\nf(3)"), "3");
    assert_eq!(eval_repr("function f(a=1/0) { return a }\nf(9)"), "9");
    assert_eq!(eval_repr("function f(a=1, b=missing_name) { return [a, b] }\nf(b=4)"), "[1, 4]");
}


#[test]
fn default_errors_propagate_from_the_call() {
    err_contains("function f(a=missing_name) { return a }\nf()", "undefined variable 'missing_name'");
    err_contains("function f(a=1/0) { return a }\nf()", "division by zero");
}


#[test]
fn default_reads_functions_own_name() {
    let value = eval_value("function f(a=f) { return a == f }\nf()");
    assert!(matches!(value, Value::Bool(true)), "{}", value.repr());
    assert_eq!(eval_repr("function f(a=f) { return type(a) }\nf()"), "\"function\"");
    // The own-name default can drive recursion.
    let source = "function count(n, me=count) { if n == 0 { return 0 } return 1 + me(n - 1) }\ncount(3)";
    assert_eq!(eval_repr(source), "3");
}


#[test]
fn too_many_positional_arguments_errors() {
    err_contains("function f(a, b=2) { return a }\nf(1, 2, 3)", "function 'f' expects at most 2 argument(s), got 3");
    err_contains("g=(a)=>a\ng(1, 2)", "function '<function>' expects at most 1 argument(s), got 2");
    err_contains("g=function foo(a) { return a }\ng(1, 2)", "function 'foo' expects at most 1 argument(s), got 2");
    err_contains("function f() { return 1 }\nf(1)", "function 'f' expects at most 0 argument(s), got 1");
}


#[test]
fn missing_required_argument_errors() {
    err_contains("function f(a, b) { return a }\nf(1)", "function 'f' missing required argument(s): 'b'");
    err_contains("function f(a, b, c=3) { return a }\nf()", "function 'f' missing required argument(s): 'a', 'b'");
    err_contains("function f(a, b=2, c=3) { return a }\nf(c=9)", "function 'f' missing required argument(s): 'a'");
    err_contains("g=(a, b)=>a\ng(1)", "function '<function>' missing required argument(s): 'b'");
}


#[test]
fn unexpected_keyword_argument_errors() {
    err_contains("function f(a) { return a }\nf(1, zz=2)", "function 'f' got an unexpected keyword argument 'zz'");
    err_contains("function f(a) { return a }\nf(zz=2)", "function 'f' got an unexpected keyword argument 'zz'");
    err_contains("g=(a)=>a\ng(a=1, zz=2)", "function '<function>' got an unexpected keyword argument 'zz'");
}


#[test]
fn multiple_values_for_argument_errors() {
    err_contains("function f(a, b=2) { return a }\nf(1, a=5)", "function 'f' got multiple values for argument 'a'");
    err_contains("function f(a, b=2) { return a }\nf(1, 2, b=5)", "function 'f' got multiple values for argument 'b'");
}


#[test]
fn lambda_and_function_expression_defaults() {
    let source = "g=(a, b=2)=>[a, b]\nh=x=>x*2;[g(1), g(1, 9), g(b=5, a=1), h(21)]";
    assert_eq!(eval_repr(source), "[[1, 2], [1, 9], [1, 5], 42]");
    // Parenthesized arrow with only defaults, and with no parameters.
    assert_eq!(eval_repr("g=(a=5)=>a;[g(), g(9), g(a=3)]"), "[5, 9, 3]");
    assert_eq!(eval_repr("g=()=>7\ng()"), "7");
    // Anonymous and named function expressions.
    assert_eq!(eval_repr("g=function(a, b=a+1) { return [a, b] };[g(1), g(b=9, a=1)]"), "[[1, 2], [1, 9]]");
    assert_eq!(eval_repr("g=function foo(a, b=2) { return [a, b] }\ng(a=1)"), "[1, 2]");
    // Single-identifier arrow still works unchanged.
    assert_eq!(eval_repr("g=x=>x+1\ng(41)"), "42");
}


#[test]
fn trailing_commas_in_params_and_args() {
    let source = "function f(a, b=2,) { return [a, b] }\ng=(a, b=3,)=>[a, b];[f(1,), f(1, b=9,), g(1,), g(b=4, a=2,)]";
    assert_eq!(eval_repr(source), "[[1, 2], [1, 9], [1, 3], [2, 4]]");
}


#[test]
fn arbitrary_default_expressions() {
    // Lists, maps, calls with keyword arguments, and lambdas as defaults.
    assert_eq!(eval_repr("function f(a=[1, 2]) { return a }\nf()"), "[1, 2]");
    assert_eq!(eval_repr("function f(d={\"k\": 3}) { return d[\"k\"] }\nf()"), "3");
    assert_eq!(eval_repr("function g(u, v=10) { return u+v }\nfunction f(a=g(u=1, v=2)) { return a }\nf()"), "3");
    assert_eq!(eval_repr("function f(c=(x=4)=>x*2) { return c() }\nf()"), "8");
    assert_eq!(eval_repr("function f(c=(x)=>(y=3)=>x+y) { return c(10)() }\nf()"), "13");
}


#[test]
fn duplicate_parameter_parse_errors() {
    err_contains("function f(a, a) { return a }", "duplicate parameter 'a'");
    err_contains("function f(a, b=1, a=2) { return a }", "duplicate parameter 'a'");
    err_contains("x=function(a, a) { return a }", "duplicate parameter 'a'");
    err_contains("g=(a, b, a)=>a", "duplicate parameter 'a'");
    err_contains("g=(a=1, a)=>a", "duplicate parameter 'a'");
}


#[test]
fn required_after_default_parse_errors() {
    err_contains("function f(a=1, b) { return b }", "required parameter 'b' cannot follow parameter 'a' with a default value");
    err_contains("function f(a, b=1, c) { return c }", "required parameter 'c' cannot follow parameter 'b' with a default value");
    err_contains("x=function(a=1, b) { return b }", "required parameter 'b' cannot follow parameter 'a' with a default value");
    err_contains("g=(a=1, b)=>b", "required parameter 'b' cannot follow parameter 'a' with a default value");
    // Defaults-only and required-then-defaults remain valid.
    assert_eq!(eval_repr("function f(a=1, b=2) { return [a, b] }\nf()"), "[1, 2]");
}


#[test]
fn call_argument_parse_errors() {
    err_contains("function f(a, b=2) { return a }\nf(a=1, 2)", "positional argument follows keyword argument");
    err_contains("function f(a=1) { return a }\nf(a=1, a=2)", "duplicate keyword argument 'a'");
    err_contains("function f(timeout=1) { return timeout }\nf(timeout=1, timeout=2)", "duplicate keyword argument 'timeout'");
    // The same grammar rules apply inside method calls.
    err_contains("xs=[]\nxs.append(x=1, x=2)", "duplicate keyword argument 'x'");
    err_contains("xs=[]\nxs.append(x=1, 2)", "positional argument follows keyword argument");
}


#[test]
fn builtins_are_positional_only() {
    err_contains("print(length(x=[1]))", "length() does not accept keyword arguments");
    // Keyword rejection wins over the arity check (type wants 1 positional).
    err_contains("x=type(a=1, b=2)", "type() does not accept keyword arguments");
    err_contains("x=length([1], extra=2)", "length() does not accept keyword arguments");
    err_contains("print(x=1)", "print() does not accept keyword arguments");
    // Also when the builtin is reached through a variable alias.
    err_contains("g=length\nprint(g(x=[1]))", "length() does not accept keyword arguments");
    // Argument expressions are still evaluated before the rejection:
    // `missing_name` as the keyword value errors first.
    err_contains("x=length(v=missing_name)", "undefined variable 'missing_name'");
}


#[test]
fn evaluation_order_callee_then_arguments() {
    let source = "log=[]\nfunction mark(v) { log.append(v); return v }\nfunction getf() { log.append(\"callee\"); return (x, y)=>x }\ngetf()(mark(\"a1\"), mark(\"a2\"))\nlog";
    assert_eq!(eval_repr(source), "[\"callee\", \"a1\", \"a2\"]");
}


#[test]
fn evaluation_order_keyword_values_in_source_order() {
    let source = "log=[]\nfunction mark(v) { log.append(v); return v }\nfunction f(a, b=0, c=0) { return [a, b, c] }\nr=f(mark(1), c=mark(3), b=mark(2));[r, log]";
    assert_eq!(eval_repr(source), "[[1, 2, 3], [1, 3, 2]]");
}


#[test]
fn keyword_argument_can_supply_every_parameter() {
    let source = "function f(a=1, b=2, c=3) { return [a, b, c] };[f(), f(c=30, b=20, a=10)]";
    assert_eq!(eval_repr(source), "[[1, 2, 3], [10, 20, 30]]");
}


#[test]
fn multiline_params_defaults_and_kwargs() {
    // Parameter list spread over lines, with defaults and a trailing comma.
    let source = "function f(\n  a,\n  b=2,\n  c=3,\n) { return [a, b, c] }\n[f(1), f(1, 5), f(c=9, a=1)]";
    assert_eq!(eval_repr(source), "[[1, 2, 3], [1, 5, 3], [1, 2, 9]]");
    // Newline after '=' in a default continues the default expression.
    assert_eq!(eval_repr("function f(a =\n 2 + 3) { return a }\n[f(), f(9)]"), "[5, 9]");
    // A default list spread over lines inside the parameter list.
    assert_eq!(eval_repr("function f(a=[1,\n2]) { return a }\nf()"), "[1, 2]");
    // Multiline call: newline after '(', after commas, around a keyword
    // argument's '=', and a trailing comma after the keyword argument.
    let source2 = "function f(a, b=2, c=3) { return [a, b, c] }\nf(\n 1,\n c=9,\n b=8,\n)";
    assert_eq!(eval_repr(source2), "[1, 8, 9]");
    assert_eq!(eval_repr("function f(a, b=2) { return [a, b] }\n[f(a =\n 1), f(1, b\n= 7)]"), "[[1, 2], [1, 7]]");
    // Parenthesized arrow with multiline parameters and a default.
    assert_eq!(eval_repr("g = (\n a,\n b=a+1,\n) => [a, b]\ng(1)"), "[1, 2]");
    // Parameter error positions point at the offending name's line.
    err_contains("function f(a,\na) { return a }", "2:1: duplicate parameter 'a'");
    err_contains("function f(a=1,\nb=2,\nc) { return c }", "required parameter 'c' cannot follow parameter 'b' with a default value");
}


#[test]
fn newline_before_postfix_starts_a_new_statement() {
    // '(' on a new line does not call the expression on the preceding line.
    assert_eq!(eval_repr("f = (x) => x + 1\nx = f\n(5)\nx"), "<function>");
    // '[' on a new line does not index the expression on the preceding line
    // (indexing 5 would be a runtime error).
    assert_eq!(eval_repr("x = 5\n[0]\nx"), "5");
}


#[test]
fn fluent_chain_on_next_lines_evaluates() {
    assert!(matches!(&value_of("s = \"  ABC \"\n.strip()\n.lower()\ns"), Value::Str(s) if &**s == "abc"));
    assert!(matches!(&value_of("s = \"  AB \"\nt = s.\nstrip()\nt"), Value::Str(s) if &**s == "AB"));
    assert!(matches!(value_of("x = .5\nx"), Value::Number(Number::Float(0.5))));
}


#[test]
fn else_and_brace_on_next_line_evaluate() {
    assert!(matches!(value_of("x = 0\nif false { x = 1 }\nelse { x = 2 }\nx"), Value::Number(Number::Int(2))));
    assert!(matches!(value_of("x = 0\nif false { x = 1 }\nelse if true { x = 3 }\nelse { x = 2 }\nx"), Value::Number(Number::Int(3))));
    assert!(matches!(value_of("x = 0\nif true\n{\n x = 3\n}\nx"), Value::Number(Number::Int(3))));
    assert!(matches!(value_of("x = 0\nwhile x < 2\n{\n x += 1\n}\nx"), Value::Number(Number::Int(2))));
    assert!(matches!(value_of("x = 0\nfor i in [1, 2]\n{\n x += i\n}\nx"), Value::Number(Number::Int(3))));
    assert!(matches!(value_of("function f()\n{\n return 9\n}\nf()"), Value::Number(Number::Int(9))));
    assert!(matches!(value_of("x = 0\nif false { x = 1 } else\n{ x = 4 }\nx"), Value::Number(Number::Int(4))));
}


#[test]
fn paren_or_bracket_on_new_line_starts_new_statement_when_run() {
    // If "(note)" were parsed as a call of callee, callee would append 1.
    let log = value_of("log = []\nfunction callee(x) { log.append(1) return 0 }\nfunction note() { log.append(2) return 0 }\ncallee\n(note)\nlog");
    assert_eq!(log.repr(), "[]");
    // If "[0]" indexed the result of f(), this would be a runtime error.
    assert!(matches!(value_of("function f() { return 5 }\nf()\n[0]\n7"), Value::Number(Number::Int(7))));
    // x = y is complete before the destructuring assignment on the next line.
    assert!(matches!(value_of("pair = [7, 8]\nx = 0\n[a, b] = pair\na + b"), Value::Number(Number::Int(15))));
}


#[test]
fn return_same_line_vs_next_line_when_run() {
    assert!(matches!(value_of("function f() { return 5 }\nf()"), Value::Number(Number::Int(5))));
    assert!(matches!(value_of("function f() {\n return\n 5\n}\nf()"), Value::None));
    assert!(matches!(value_of("function f(c) { return if c { 1 } else { 2 } }\nf(true)"), Value::Number(Number::Int(1))));
    assert!(matches!(value_of("function f(c) { return if c { 1 } else { 2 } }\nf(false)"), Value::Number(Number::Int(2))));
    assert!(matches!(value_of("function f() { return function() { return 7 } }\ng = f()\ng()"), Value::Number(Number::Int(7))));
    let err = run_source("return 5\n").unwrap_err();
    assert!(err.msg().contains("'return' outside a function"), "{}", err.msg());
}


#[test]
fn multiline_containers_and_comments_when_run() {
    assert_eq!(value_of("x = [\n1,\n2,\n]\nx").repr(), "[1, 2]");
    assert!(matches!(value_of("m = {\"a\":\n42}\nm[\"a\"]"), Value::Number(Number::Int(42))));
    assert!(matches!(value_of("m = {\n\"b\": 2\n}\nm[\"b\"]"), Value::Number(Number::Int(2))));
    assert!(matches!(value_of("y = max(\n3,\n9\n)\ny"), Value::Number(Number::Int(9))));
    assert!(matches!(value_of("x = (10\n+ 5)\nx"), Value::Number(Number::Int(15))));
    assert!(matches!(value_of("x = 1 /* multi\nline */ + 2\nx"), Value::Number(Number::Int(3))));
    assert!(matches!(value_of("function f() {\n return /* c\n*/ 5\n}\nf()"), Value::Number(Number::Int(5))));
}


#[test]
fn if_expression_and_arrow_continuations_when_run() {
    assert!(matches!(value_of("x = if true {\n 10\n}\nelse {\n 20\n}\nx"), Value::Number(Number::Int(10))));
    assert!(matches!(value_of("x = if false {\n 10\n}\nelse {\n 20\n}\nx"), Value::Number(Number::Int(20))));
    assert!(matches!(value_of("f = x =>\n x + 1\nf(4)"), Value::Number(Number::Int(5))));
    assert!(matches!(value_of("g = (a, b) => a +\n b\ng(1, 2)"), Value::Number(Number::Int(3))));
}


#[test]
fn semicolons_when_run() {
    assert!(matches!(value_of("x = 1; y = 2;;\nx + y"), Value::Number(Number::Int(3))));
}


#[test]
fn defaults_raising_errors_are_catchable_with_their_kind() {
    assert_eq!(eval_repr("function f(a=1/0) { return a }\ntry { y=f() } catch e { result=[e.kind, e.message] }\nresult"), "[\"zero_division\", \"division by zero\"]");
    assert_eq!(eval_repr("function f(a=1+\"x\") { return a }\ntry { y=f() } catch e { result=[e.kind, e.message] }\nresult"), "[\"type\", \"cannot add int and string\"]");
    assert_eq!(eval_repr("function f(a=missing_xyz) { return a }\ntry { y=f() } catch e { result=[e.kind, e.message] }\nresult"), "[\"undefined\", \"undefined variable 'missing_xyz'\"]");
    assert_eq!(eval_repr("function boom() { throw \"bang\" }\nfunction f(a=boom()) { return a }\ntry { y=f() } catch e { result=[e.kind, e.message] }\nresult"), "[\"user\", \"bang\"]");
}


#[test]
fn elif_and_try_with_defaulted_functions() {
    // elif statements dispatch on a parameter supplied by its default.
    let source = "function f(a=2) { if a == 1 { return 1 } elif a == 2 { return 2 } else { return 3 } };[f(), f(1), f(9)]";
    assert_eq!(eval_repr(source), "[2, 1, 3]");
    // A function defined in an elif branch, with defaults and keywords.
    let source2 = "x=2\nif x == 1 { function gg(a=1) { return a } } elif x == 2 { function gg(a=4) { return a } } else { function gg(a=3) { return a } }\ngg()";
    assert_eq!(eval_repr(source2), "4");
    // An arrow with defaults defined in an elif branch.
    let source3 = "x=2\nif x == 1 { g=(a=1)=>a } elif x == 2 { g=(a=2, b=a+10)=>[a, b] } else { g=(a=3)=>a }\ng(b=5, a=1)";
    assert_eq!(eval_repr(source3), "[1, 5]");
    // finally runs on a caught binding error raised by a defaulted call.
    let source4 = "function f(a, b) { return a }\nresult=\"\"\ntry { y=f(1) } catch e { result=e.kind } finally { result=result+\"!\" }\nresult";
    assert_eq!(eval_repr(source4), "\"arity!\"");
    // A named function expression with defaults, defined and called in try.
    let source5 = "try { g=function fact(n, acc=1) { if n == 0 { return acc } return fact(n-1, acc=acc*n) } y=g(5) } catch e { y=e.message }\ny";
    assert_eq!(eval_repr(source5), "120");
    // An elif expression is a valid default expression.
    let source6 = "function f(a=if false { 1 } elif true { 2 } else { 3 }) { return a };[f(), f(9)]";
    assert_eq!(eval_repr(source6), "[2, 9]");
}


#[test]
fn elif_statement_selects_each_branch_and_else() {
    for (x, expected) in [(1, "one"), (2, "two"), (3, "three"), (4, "other")] {
        let source = format!(
            "x = {x}\nresult = \"unset\"\nif x == 1 {{\n  result = \"one\"\n}} elif x == 2 {{\n  result = \"two\"\n}} elif x == 3 {{\n  result = \"three\"\n}} else {{\n  result = \"other\"\n}}\nresult"
        );
        assert_eq!(display_of(&source), expected, "x={x}");
    }
}


#[test]
fn for_loop_in_keyword_still_parses() {
    let value = run_source("total = 0\nfor x in [1, 2, 3] { total = total + x }\ntotal")
        .unwrap()
        .expect("value");
    assert!(matches!(value, Value::Number(Number::Int(6))), "{}", value.repr());
}


#[test]
fn elif_expression_chains_and_missing_else_is_none() {
    for (x, expected) in [(1, "one"), (2, "two"), (3, "three")] {
        let source = format!("x = {x}\ny = if x == 1 {{ \"one\" }} elif x == 2 {{ \"two\" }} elif x == 3 {{ \"three\" }} else {{ \"other\" }}\ny");
        assert_eq!(display_of(&source), expected, "x={x}");
    }
    assert_eq!(display_of("x = 9\ny = if x == 1 { \"one\" } elif x == 2 { \"two\" } else { \"other\" }\ny"), "other");
    let missing = run_source("y = if false { \"one\" } elif false { \"two\" }\ny").expect("run").expect("value");
    assert!(matches!(missing, Value::None), "{}", missing.repr());
    assert_eq!(display_of("y = if false { \"one\" } elif false { \"two\" }\ny"), "none");
}


#[test]
fn elif_mixes_with_else_if_in_statements_and_expressions() {
    assert_eq!(
        display_of("x = 3\nresult = \"unset\"\nif x == 1 {\n  result = \"one\"\n} else if x == 2 {\n  result = \"two\"\n} elif x == 3 {\n  result = \"three\"\n} else {\n  result = \"other\"\n}\nresult"),
        "three"
    );
    assert_eq!(
        display_of("x = 3\nresult = \"unset\"\nif x == 1 {\n  result = \"one\"\n} elif x == 2 {\n  result = \"two\"\n} else if x == 3 {\n  result = \"three\"\n} else {\n  result = \"other\"\n}\nresult"),
        "three"
    );
    assert_eq!(display_of("x = 3\ny = if x == 1 { 1 } else if x == 2 { 2 } elif x == 3 { 3 } else { 4 }\ny"), "3");
    assert_eq!(display_of("x = 3\ny = if x == 9 { 9 } elif x == 8 { 8 } else if x == 3 { 33 } else { 44 }\ny"), "33");
    assert_eq!(
        display_of("x = 2\ny = if x == 1 { \"one\" } elif x == 2 { \"two\" }\ny"),
        display_of("x = 2\ny = if x == 1 { \"one\" } else if x == 2 { \"two\" }\ny")
    );
}


#[test]
fn elif_expression_evaluates_only_the_selected_branch() {
    let source = "log = {}\nfunction boom() {\n  log[\"boom\"] = true\n  return \"boom\"\n}\na = if true { \"ok\" } elif boom() == \"boom\" { \"bad\" } else { boom() }\nb = if false { boom() } elif true { \"elif-ok\" } else { boom() }\nresult = [a, b, log]\nresult";
    assert_eq!(display_of(source), "[\"ok\", \"elif-ok\", {}]");
}


#[test]
fn elif_and_else_may_start_a_new_line_after_the_closing_brace() {
    let stmt = "x = 2\nresult = \"unset\"\nif x == 1 {\n  result = \"one\"\n}\nelif x == 2 {\n  result = \"two\"\n}\nelse {\n  result = \"other\"\n}\nresult";
    assert_eq!(display_of(stmt), "two");
    let expr = "x = 2\ny = if x == 1 { \"one\" }\nelif x == 2 { \"two\" }\nelse { \"other\" }\ny";
    assert_eq!(display_of(expr), "two");
}


#[test]
fn elif_inside_functions_loops_and_return() {
    let classify = "function classify(n) {\n  if n < 0 {\n    return \"neg\"\n  } elif n == 0 {\n    return \"zero\"\n  } elif n == 1 {\n    return \"one\"\n  }\n  return \"big\"\n}\n[classify(-1), classify(0), classify(1), classify(2)]";
    assert_eq!(display_of(classify), "[\"neg\", \"zero\", \"one\", \"big\"]");
    let ret = "function f(x) {\n  return if x == 1 { \"one\" } elif x == 2 { \"two\" } else { \"other\" }\n}\n[f(1), f(2), f(3)]";
    assert_eq!(display_of(ret), "[\"one\", \"two\", \"other\"]");
    let break_loop = "x = 0\nwhile true {\n  x = x + 1\n  if x == 1 {\n    y = \"one\"\n  } elif x == 2 {\n    break\n  } else {\n    y = \"other\"\n  }\n}\n[x, y]";
    assert_eq!(display_of(break_loop), "[2, \"one\"]");
}


#[test]
fn identifiers_containing_elif_are_not_keywords() {
    assert_eq!(display_of("elifx = 5\nmyelif = 6\nelifx + myelif"), "11");
}


#[test]
fn elif_else_on_new_lines_evaluate() {
    for (x, expected) in [(1, "one"), (2, "two"), (3, "three"), (4, "other")] {
        let source = format!(
            "x = {x}\nresult = \"unset\"\nif x == 1 {{\n  result = \"one\"\n}}\nelif x == 2 {{\n  result = \"two\"\n}}\nelif x == 3 {{\n  result = \"three\"\n}}\nelse {{\n  result = \"other\"\n}}\nresult"
        );
        assert_eq!(display_of(&source), expected, "x={x}");
    }
    assert!(matches!(value_of("x = 2\ny = if x == 1 { 10 }\nelif x == 2 { 20 }\nelse { 30 }\ny"), Value::Number(Number::Int(20))));
}


#[test]
fn catch_finally_on_new_lines_evaluate() {
    assert!(matches!(&value_of("result = \"\"\ntry { throw \"boom\" }\ncatch e { result = e.message }\nresult"), Value::Str(s) if &**s == "boom"));
    assert!(matches!(&value_of("result = \"\"\ntry { throw \"boom\" }\ncatch e { result = e.kind }\nresult"), Value::Str(s) if &**s == "user"));
    assert!(matches!(value_of("x = 0\ntry { x = 1 }\nfinally { x = x + 10 }\nx"), Value::Number(Number::Int(11))));
    assert!(matches!(value_of("x = 0\ntry { throw \"e\" }\ncatch e { x = 2 }\nfinally { x = x + 10 }\nx"), Value::Number(Number::Int(12))));
    assert!(matches!(&value_of("result = \"\"\ntry\n{\n throw\n \"zap\"\n}\ncatch e\n{\n result = e.message\n}\nresult"), Value::Str(s) if &**s == "zap"));
}


#[test]
fn return_inside_catch_and_newline_rule() {
    assert!(matches!(value_of("function f() {\n try { throw \"x\" }\n catch e { return 7 }\n return 9\n}\nf()"), Value::Number(Number::Int(7))));
    assert!(matches!(value_of("function f() {\n try { throw \"x\" }\n catch e { return\n 7 }\n return 9\n}\nf()"), Value::None));
}


#[test]
fn short_keeps_first_40_chars_and_appends_ellipsis() {
    // At or under 40 chars the repr is kept whole.
    assert_eq!(short(&Value::int(1)), "1");
    assert_eq!(short(&Value::list(vec![Value::int(1), Value::int(2)])), "[1, 2]");
    assert_eq!(short(&Value::str("hi")), "\"hi\"");
    // Exactly 40 chars (quote + 38 + quote): still kept whole.
    assert_eq!(short(&Value::str_owned("a".repeat(38))), format!("\"{}\"", "a".repeat(38)));
    // 41 chars: first 40 chars plus "..." (the closing quote drops).
    assert_eq!(short(&Value::str_owned("a".repeat(39))), format!("\"{}...", "a".repeat(39)));
    // Long reprs cut at 40 chars, not bytes: 20 euro signs are 22
    // repr chars (kept whole) though well over 40 bytes.
    assert_eq!(short(&Value::str_owned("€".repeat(20))), format!("\"{}\"", "€".repeat(20)));
    assert_eq!(short(&Value::str_owned("€".repeat(39))), format!("\"{}...", "€".repeat(39)));
    // The cut is by char of the repr text, even mid-escape: 30
    // newlines repr as quote, 60 escape chars, quote; the first
    // 40 chars end on the backslash of the 20th escape.
    let mut expected = String::from("\"");
    for _ in 0..19 {
        expected.push_str("\\n");
    }
    expected.push('\\');
    expected.push_str("...");
    assert_eq!(short(&Value::str_owned("\n".repeat(30))), expected);
    // Deeply nested values truncate after the 40-char prefix.
    let mut deep = Value::int(1);
    for _ in 0..2_000 {
        deep = Value::list(vec![deep]);
    }
    assert_eq!(short(&deep), format!("{}...", "[".repeat(40)));
}
