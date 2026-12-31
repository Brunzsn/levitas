use super::*;


#[test]
fn number_literals_have_exact_subtypes() {
    assert_int("9223372036854775807", i64::MAX);
    assert_int("42", 42);
    assert_float("1.0", 1.0);
    assert_float(".5", 0.5);
    assert_float("1e3", 1000.0);
    assert_float("1e+3", 1000.0);
    assert_float("1e-2", 0.01);
    assert_display("type(1)", "int");
    assert_display("type(1.0)", "float");
    assert_error("9223372036854775808", "integer literal out of range");
    assert_error("99999999999999999999999999", "integer literal out of range");
    assert_error("-9223372036854775808", "integer literal out of range");
}


#[test]
fn number_formatting() {
    for (src, expected) in [
        ("0.0", "0"), ("-0.0", "0"), ("4 / 2", "2"), ("string(1.0)", "1"),
        ("1.5", "1.5"), ("0.5 + 0.25", "0.75"), ("1e20", "100000000000000000000"),
        ("float(\"inf\")", "inf"), ("float(\"-inf\")", "-inf"), ("float(\"NaN\")", "NaN"),
        ("9223372036854775807", "9223372036854775807"),
        ("-9223372036854775807 - 1", "-9223372036854775808"),
    ] {
        assert_display(src, expected);
    }
    assert_float("4 / 2", 2.0);
}


#[test]
fn exact_mixed_equality() {
    for (src, expected) in [
        ("9007199254740993 == 9007199254740992.0", "false"),
        ("9007199254740993 != 9007199254740992.0", "true"),
        ("9007199254740993 == 9007199254740993", "true"),
        ("1 == 1.0", "false"),
        ("1.0 == 1", "false"),
        ("-0.0 == 0", "false"),
        ("0.0 == -0.0", "true"),
        ("float(\"NaN\") == float(\"NaN\")", "false"),
        ("float(\"NaN\") != float(\"NaN\")", "true"),
        ("[9007199254740993] == [9007199254740992.0]", "false"),
        ("[1] == [1.0]", "false"),
        ("{1: \"a\"} == {1.0: \"a\"}", "false"),
        ("9223372036854775807 == 9223372036854775808.0", "false"),
        ("(-9223372036854775807 - 1) == -9223372036854775808.0", "false"),
        ("1 == 1.5", "false"),
    ] {
        assert_display(src, expected);

    }
}


#[test]
fn split_ordering_and_min_max() {
    for (src, expected) in [
        ("1 < 2", "true"),
        ("2 <= 2", "true"),
        ("-1 > -2", "true"),
        ("1.5 < 2.5", "true"),
        ("-1.0 > -1.5", "true"),
        ("-1.0 < -1.5", "false"),
        ("1.0 <= 1.0", "true"),
        ("1.0 >= 1.0", "true"),
        ("min(3, 1, 2)", "1"),
        ("max(\"a\", \"b\")", "b"),
    ] {
        assert_display(src, expected);
    }
    // Mixed int/float ordering and min/max are catchable type errors.
    for (src, expected) in [
        ("9007199254740993 > 9007199254740992.0", "cannot compare int and float"),
        ("1 < 1.5", "cannot compare int and float"),
        ("-1 > -1.5", "cannot compare int and float"),
        ("1 <= 1.0", "cannot compare int and float"),
        ("max(9007199254740992.0, 9007199254740993)", "cannot compare int and float"),
        ("max(1, 1.0)", "cannot compare float and int"),
        ("min(1.0, 1)", "cannot compare int and float"),
    ] {
        assert_error(src, expected);
    }
    // Ties keep the earlier argument.
    assert_int("max(1, 1)", 1);
    assert_float("max(1.0, 1.0)", 1.0);
    assert_error("float(\"NaN\") < 1.0", "cannot compare NaN");
    assert_error("1.0 < float(\"NaN\")", "cannot compare NaN");
    assert_error("min(float(\"NaN\"), 1.0)", "cannot compare NaN");
    assert_error("1 < \"a\"", "cannot compare int and string");
    assert_error("\"a\" < 1", "cannot compare string and int");
    assert_error("min(1, \"a\")", "cannot compare");
    assert_error("min()", "min() expects at least 1 argument, got 0");
    assert_error("max()", "max() expects at least 1 argument, got 0");
}


#[test]
fn map_keys_are_distinct_across_int_and_float() {
    // int and float keys never identify (SPEC 4.8); lookups with the other
    // numeric type miss rather than coercing.
    assert_error("m = {1: \"a\"}\nm[1.0]", "key not found");
    assert_error("m = {1.0: \"a\"}\nm[1]", "key not found");
    assert_display("length({1: \"a\", 1.0: \"b\"})", "2");
    assert_display("{1: \"a\", 1.0: \"b\"}[1]", "a");
    assert_display("{1: \"a\", 1.0: \"b\"}[1.0]", "b");
    assert_display("1.0 in {1: \"a\"}", "false");
    assert_display("1 in {1: \"a\"}", "true");
    assert_display("9007199254740992.0 in {9007199254740993: \"a\"}", "false");
    assert_eq!(eval_repr("m = {1: \"a\", 2: \"b\"}\nm[1.0] = \"c\"\nm"), "{1: \"a\", 2: \"b\", 1: \"c\"}");
    assert_eq!(eval_repr("m = {1: \"a\", 2: \"b\"}\nm[1.0] = \"c\"\nm.keys()"), "[1, 2, 1]");
    assert_display("m = {1: \"a\"}\nm.get(1.0)", "none");
    assert_display("m = {}\nm.get(1.0, \"d\")", "d");
    assert_eq!(eval_repr("m = {1: \"a\", 2: \"b\"}\nm.set(1.0, \"c\")\nm"), "{1: \"a\", 2: \"b\", 1: \"c\"}");
    assert_display("m = {1: \"a\"}\nm.contains(1.0)", "false");
    assert_display("m = {1: \"a\"}\nm.has(1.0)", "false");
    assert_eq!(eval_repr("m = {1: \"a\", 2: \"b\"}\nx = m.pop(1); [x, m]"), "[\"a\", {2: \"b\"}]");
    assert_eq!(eval_repr("m = {1: \"a\", 2: \"b\"}\nx = m.remove(1); [x, m]"), "[\"a\", {2: \"b\"}]");
    assert_error("m = {1: \"a\"}\nm.pop(1.0)", "key not found");
    assert_error("{9007199254740993: \"a\"}[9007199254740992.0]", "key not found");
    // NaN keys are rejected everywhere a key is used.
    assert_error("{float(\"NaN\"): 1}", "cannot use NaN as a map key");
    assert_error("{[float(\"NaN\")]: 1}", "cannot use NaN as a map key");
    assert_error("m = {}\nm[float(\"NaN\")] = 1", "cannot use NaN as a map key");
    assert_error("float(\"NaN\") in {1: 2}", "cannot use NaN as a map key");
    assert_error("m = {1: 2}\nm.get(float(\"NaN\"))", "cannot use NaN as a map key");
    assert_error("m = {1: 2}\nm.set(float(\"NaN\"), 3)", "cannot use NaN as a map key");
}


#[test]
fn checked_exact_arithmetic() {
    assert_int("9223372036854775807 - 1", 9223372036854775806);
    assert_display("9007199254740993 * 3", "27021597764222979");
    // ** always produces float for both int/int and float/float (SPEC 5.2).
    assert_float("2 ** 62", 4611686018427387904.0);
    assert_float("2 ** 10", 1024.0);
    assert_float("(-2) ** 3", -8.0);
    assert_float("0 ** 0", 1.0);
    assert_float("2 ** 3", 8.0);
    assert_int("5 % 3", 2);
    assert_int("-5 % 3", -2);
    assert_int("5 % -3", 2);
    assert_display("5.5 % 2.0", "1.5");
    assert_int("x = -9223372036854775807 - 1\nx % -1", 0);
    assert_float("x = -9223372036854775807 - 1\nx / -1", 9223372036854775808.0);
    assert_float("5 / 2", 2.5);
    assert_float("2 ** -1", 0.5);
    assert_float("4.0 ** 0.5", 2.0);
    assert_float("2.0 ** 3.0", 8.0);
    assert_float("1.0 + 0.5", 1.5);
    assert_float("2.0 * 1.5", 3.0);
    assert_float("9223372036854775807.0 + 1.0", 9223372036854775808.0);
    assert_float("x = 4\nx /= 2\nx", 2.0);
    assert_float("x = 2\nx **= 10\nx", 1024.0);
    assert_error("9223372036854775807 + 1", "integer overflow");
    assert_error("9223372036854775807 * 2", "integer overflow");
    assert_error("4611686018427387904 * 2", "integer overflow");
    assert_error("(-9223372036854775807 - 1) - 1", "integer overflow");
    assert_error("x = -9223372036854775807 - 1; -x", "integer overflow");
    assert_error("x = 9223372036854775807\nx += 1", "integer overflow");
    // Mixed numeric operands never mix implicitly (SPEC 5.2).
    assert_error("1 + 0.5", "cannot add int and float");
    assert_error("1.5 + 1", "cannot add float and int");
    assert_error("1 - 0.5", "cannot subtract int and float");
    assert_error("2 * 1.5", "cannot multiply int and float");
    assert_error("1 / 2.0", "cannot divide int and float");
    assert_error("1 % 2.0", "cannot take remainder of int and float");
    assert_error("1 ** 2.0", "cannot exponentiate int and float");
    assert_error("1 / 0", "division by zero");
    assert_error("1.0 / 0.0", "division by zero");
    assert_error("1.0 / -0.0", "division by zero");
    assert_error("5 % 0", "division by zero (in '%')");
    assert_error("5.5 % 0.0", "division by zero (in '%')");
}


#[test]
fn arithmetic_type_errors() {
    assert_error("\"a\" + 1", "cannot add string and int");
    assert_error("1 + \"a\"", "cannot add int and string");
    assert_error("\"a\" * \"b\"", "cannot multiply string and string");
    assert_error("[1] * \"b\"", "cannot multiply list and string");
    assert_error("\"a\" - 1", "left operand must be a number, got string");
    assert_error("1 - \"a\"", "right operand must be a number, got string");
    assert_error("\"a\" / 2", "left operand must be a number, got string");
    assert_error("1 / \"a\"", "right operand must be a number, got string");
    assert_error("\"a\" ** 2", "left operand must be a number, got string");
    assert_error("1 ** \"a\"", "right operand must be a number, got string");
    assert_error("-\"a\"", "operand of '-' must be a number, got string");
    assert_error("-[1]", "operand of '-' must be a number, got list");
    assert_error("1 + 1.0", "cannot add int and float");
}


#[test]
fn bitwise_operators_and_precedence() {
    for (src, expected) in [
        ("5 & 3", "1"), ("5 | 3", "7"), ("5 ^ 3", "6"), ("~5", "-6"), ("~0", "-1"),
        ("~~5", "5"), ("1 << 4", "16"), ("256 >> 4", "16"), ("-8 >> 2", "-2"),
        ("-1 >> 1", "-1"), ("1 << 62", "4611686018427387904"), ("255 & 15", "15"),
        ("1 << 63", "-9223372036854775808"),
        // precedence: | loosest here, then ^, then &, then shifts, then +;
        // unary ~ applies after ** on its operand; comparisons are loosest.
        ("1 | 2 & 3", "3"), ("1 ^ 3 & 1", "0"), ("1 | 2 ^ 3", "1"),
        ("4 & 1 << 2", "4"), ("1 << 2 + 1", "8"), ("1 + 2 << 1", "6"),
        ("1 | 2 == 3", "true"), ("1 & 3 == 1", "true"),
        ("-2 ** 2", "-4"), ("2 ** -1", "0.5"), ("2 ** ~0", "0.5"),
        ("--5", "5"), ("~1 + 1", "-1"),
    ] {
        assert_display(src, expected);
    }
    assert_int("5 & 3", 1);
    assert_int("1 << 4", 16);
    assert_int("~0", -1);
    // Bitwise and shift operators require actual int operands (SPEC 5.2/5.7):
    // floats are rejected even when integral.
    for (src, expected) in [
        ("5.0 & 3", "bitwise operand must be an integer, got float"),
        ("5 & 3.0", "bitwise operand must be an integer, got float"),
        ("~1.0", "bitwise operand must be an integer, got float"),
        ("1 << 4.0", "bitwise operand must be an integer, got float"),
        ("1.5 & 1", "bitwise operand must be an integer, got float"),
        ("1 & 1.5", "bitwise operand must be an integer, got float"),
        ("~1.5", "bitwise operand must be an integer, got float"),
        ("\"a\" & 1", "bitwise operand must be an integer, got string"),
        ("1 | \"a\"", "bitwise operand must be an integer, got string"),
        ("~\"a\"", "bitwise operand must be an integer, got string"),
        ("1.5 << 1", "bitwise operand must be an integer, got float"),
        ("1 << 1.5", "bitwise operand must be an integer, got float"),
        ("1 >> 64.0", "bitwise operand must be an integer, got float"),
        ("~2 ** 2", "bitwise operand must be an integer, got float"),
        ("1 << 64", "shift count out of range"),
        ("1 << -1", "shift count out of range"),
        ("1 << 9223372036854775807", "shift count out of range"),
    ] {
        assert_error(src, expected);
    }
}

#[test]
fn builtin_numeric_conversions() {
    assert_int("integer(1.9)", 1);
    assert_int("integer(-1.9)", -1);
    assert_int("integer(1.0)", 1);
    assert_int("integer(42)", 42);
    assert_int("integer(true)", 1);
    assert_int("integer(false)", 0);
    assert_int("integer(9223372036854775807)", i64::MAX);
    assert_int("integer(\" 42 \")", 42);
    assert_int("integer(\"42.9\")", 42);
    assert_int("integer(\"-42.9\")", -42);
    assert_int("integer(\"4e2\")", 400);
    assert_int("integer(\"+7\")", 7);
    assert_error("integer(1e30)", "cannot convert number to integer");
    assert_error("integer(float(\"inf\"))", "cannot convert number to integer");
    assert_error("integer(float(\"NaN\"))", "cannot convert number to integer");
    assert_error("integer(9223372036854775808.0)", "cannot convert number to integer");
    assert_error("integer(\"abc\")", "invalid integer: \"abc\"");
    assert_error("integer(\"9999999999999999999\")", "invalid integer: \"9999999999999999999\"");
    assert_error("integer(none)", "cannot convert none to integer");
    assert_error("integer([1])", "cannot convert list to integer");

    assert_float("float(1)", 1.0);
    assert_float("float(1.5)", 1.5);
    assert_float("float(true)", 1.0);
    assert_float("float(false)", 0.0);
    assert_float("float(\" 1.5 \")", 1.5);
    assert_display("float(\"inf\")", "inf");
    assert_float("float(9223372036854775807)", 9223372036854775808.0);
    assert_error("float(\"abc\")", "invalid float: \"abc\"");
    assert_error("float(none)", "cannot convert none to float");
    assert_error("float([1])", "cannot convert list to float");

    assert_int("abs(-5)", 5);
    assert_float("abs(-5.5)", 5.5);
    assert_int("abs(5)", 5);
    assert_display("abs(-0.0)", "0");
    assert_error("abs(-9223372036854775807 - 1)", "integer overflow");
    assert_error("abs(\"a\")", "abs() argument must be a number, got string");
}


#[test]
fn numeric_errors_carry_spec_kinds() {
    // Error-kind mechanism (upstream err_kind): numeric/runtime sites keep
    // their messages/lines and carry the SPEC 6.2/11.4 kind categories.
    let cases: &[(&str, &str)] = &[
        ("x = 9223372036854775807 + 1", "value:integer overflow"),
        ("x = -9223372036854775807 - 1; x = -x", "value:integer overflow"),
        ("x = 1 / 0", "zero_division:division by zero"),
        ("x = 5 % 0", "zero_division:division by zero (in '%')"),
        ("x = 1.5 & 1", "type:bitwise operand must be an integer, got float"),
        ("x = \"a\" & 1", "type:bitwise operand must be an integer, got string"),
        ("x = ~1.5", "type:bitwise operand must be an integer, got float"),
        ("x = 1 << 64", "value:shift count out of range"),
        ("x = integer(1e30)", "value:cannot convert number to integer"),
        ("x = integer(\"abc\")", "value:invalid integer: \"abc\""),
        ("x = integer(none)", "type:cannot convert none to integer"),
        ("x = float(\"abc\")", "value:invalid float: \"abc\""),
        ("x = float(none)", "type:cannot convert none to float"),
        ("x = abs(\"a\")", "type:abs() argument must be a number, got string"),
        ("x = abs(-9223372036854775807 - 1)", "value:integer overflow"),
        ("x = range(0, 10000001)", "value:range() is too large"),
        ("x = range(0, 10, 0)", "value:range() step must not be zero"),
        ("x = \"a\" * 1000001", "value:repeat count is too large"),
        ("x = \"a\" + 1", "type:cannot add string and int"),
        ("x = 1 < \"a\"", "type:cannot compare int and string"),
        ("x = 1 < 1.0", "type:cannot compare int and float"),
        ("x = float(\"NaN\") < 1.0", "value:cannot compare NaN"),
        ("x = [1][5]", "index:index out of bounds: 5 (length 1)"),
        ("x = [1][1.5]", "type:index must be an integer, got float"),
        ("m = {}; m[float(\"NaN\")] = 1", "value:cannot use NaN as a map key"),
        ("x = exit(1.5)", "type:exit() argument must be an integer, got float"),
    ];
    for &(stmt, expected) in cases {
        let source = format!(
            "s = \"\"\ntry {{ {} }} catch e {{ s = e.kind + \":\" + e.message }}\ns",
            stmt
        );
        assert_eq!(eval_display(&source), expected, "source: {}", source);
    }
}


#[test]
fn equality_in_calls_and_defaults_is_not_a_keyword_argument() {
    // `==` must not be mistaken for keyword `=`.
    assert_eq!(eval_repr("function f(a) { return a }\nf(1 == 1)"), "true");
    assert_eq!(eval_repr("function f(a=1 == 1) { return a }\nf()"), "true");
    assert_eq!(eval_repr("function f(a) { return a }\nf(a=1 == 2)"), "false");
}


#[test]
fn function_values_display_unchanged() {
    assert_eq!(eval_repr("function foo(a) { return a }\nstring(foo)"), "\"<fn foo>\"");
    assert_eq!(eval_repr("g=(a)=>a\nstring(g)"), "\"<function>\"");
    assert_eq!(eval_repr("g=function bar(a) { return a }\nstring(g)"), "\"<fn bar>\"");
    assert_eq!(eval_repr("string(length)"), "\"<builtin length>\"");
}


#[test]
fn trailing_operators_evaluate_on_next_line() {
    assert!(matches!(value_of("x = 10 -\n3\nx"), Value::Number(Number::Int(7))));
    assert!(matches!(value_of("x = 2 **\n3\nx"), Value::Number(Number::Float(f)) if f == 8.0));
    assert!(matches!(value_of("x = 1\nx +=\n5\nx"), Value::Number(Number::Int(6))));
    assert!(matches!(value_of("x = 1\nx *=\n4\nx"), Value::Number(Number::Int(4))));
    assert!(matches!(value_of("x = true and\nfalse\nx"), Value::Bool(false)));
    assert!(matches!(value_of("x = not\nfalse\nx"), Value::Bool(true)));
    assert!(matches!(value_of("x = -\n5\nx"), Value::Number(Number::Int(-5))));
    assert!(matches!(value_of("x = 2 in\n[1, 2]\nx"), Value::Bool(true)));
    assert!(matches!(value_of("x = 1 ==\n1\nx"), Value::Bool(true)));
}


#[test]
fn leading_operators_when_run() {
    let err = run_source("a = 1\n+ a\n").unwrap_err();
    assert!(err.msg().contains("2:1: expected expression, found Plus"), "{}", err.msg());
    let err = run_source("a = true\nand false\n").unwrap_err();
    assert!(err.msg().contains("2:1: expected expression, found 'and'"), "{}", err.msg());
    // "- x" is a separate unary-negation statement, so x keeps its value.
    assert!(matches!(value_of("x = 5\n- x\nx"), Value::Number(Number::Int(5))));
}


#[test]
fn destructuring_errors_are_exact() {
    assert_error("[a, b] = 5", "cannot destructure 5 (type int) as a list");
    assert_error("[a, b] = [1, 2, 3]", "cannot destructure list of length 3 into 2 names");
    assert_error("[a, [b, c]] = [1, [2]]", "cannot destructure list of length 1 into 2 names");
    assert_error("[a, [b, c]] = [1, 2]", "cannot destructure 2 (type int) as a list");
}


#[test]
fn builtin_is_a_first_class_value() {
    assert_repr(r#"
p = print
p
"#, "<builtin print>");
}


#[test]
fn bitwise_and_numbers_with_newline_continuations() {
    // Trailing bitwise/shift operators continue onto the next line.
    assert_int("x = 5 &\n3\nx", 1);
    assert_int("x = 1 |\n2 & 3\nx", 3);
    assert_int("x = 1 <<\n4\nx", 16);
    assert_int("x = 256 >>\n4\nx", 16);
    assert_int("x = ~\n5\nx", -6);
    assert_int("x = 9007199254740992 +\n1\nx", 9007199254740993);
    // Inside parentheses newlines are ignored, even before an operator.
    assert_int("x = (5 &\n3)\nx", 1);
    assert_int("x = (1\n| 2)\nx", 3);
    // Fluent chains on following lines compose with number results.
    assert_int("x = \" 42 \"\n.strip()\n.length()\nx", 2);
    assert_display("x = 4 /\n2\nx", "2");
    assert_display("x = 1 <\n2\nx", "true");
    // A leading bitwise/comparison operator does not continue the statement.
    assert_error("x = 5\n& 3\nx", "expected expression");
    assert_error("x = 1\n| 2\nx", "expected expression");
    // Chaining is still rejected across newlines.
    assert_error("x = 1 <\n2 <\n3\nx", "comparison operators cannot be chained");
    assert_error("x = 1 ==\n1 ==\ntrue\nx", "comparison operators cannot be chained");
}

#[test]
fn bytes_values_are_exact_integers_and_keys() {
    assert_int("b = b\"\\x00\\xff\"\nb[1]", 255);
    assert_int("b\"\\xff\"[0] & 15", 15);
    assert_int("length(b\"abc\")", 3);
    assert_int("enumerate(b\"ab\")[1].first", 1);
    assert_int("enumerate(b\"ab\")[1].second", 98);
    assert_eq!(eval_repr("b = b\"ab\" + b\"cd\"\nb"), "b\"abcd\"");
    assert_eq!(eval_repr("l = [b\"b\", b\"a\"]\nl.sort()\nl"), "[b\"a\", b\"b\"]");
    assert_display("m = {b\"k\": 1}\nm[b\"k\"]", "1");
    assert_eq!(eval_repr("b = bytes([65, 66])\nb"), "b\"AB\"");
    assert_error("b = bytes([256])", "byte value must be in 0..255");
    assert_error("b = bytes([1.5])", "byte must be an integer, got float");
    assert_error("b = bytes([65.0, 66])", "byte must be an integer, got float");
}

#[test]
fn numeric_defaults_and_keyword_arguments() {
    assert_int("function f(x=1, y=0.5) { return x }\nf()", 1);
    assert_float("function f(x=1, y=0.5) { return y }\nf()", 0.5);
    assert_eq!(eval_repr("function f(x=1, y=0.5) { return [x, y] }\nf(x=9007199254740993)"), "[9007199254740993, 0.5]");
    assert_eq!(eval_repr("function f(x=1, y=0.5) { return [x, y] }\nf(y=2.5)"), "[1, 2.5]");
    assert_int("function f(a=2, b=a * 3) { return b }\nf()", 6);
    assert_int("function f(a=2, b=a * 3) { return b }\nf(a=9007199254740993)", 27021597764222979);
    // Keyword binding failures carry the arity kind (SPEC 6.3).
    for (stmt, expected) in [
        ("function f(a) { return a }\nx = f(zz=2)", "arity:function 'f' got an unexpected keyword argument 'zz'"),
        ("function f(a, b=2) { return a }\nx = f(1, a=5)", "arity:function 'f' got multiple values for argument 'a'"),
        ("function f(a, b) { return a }\nx = f(1)", "arity:function 'f' missing required argument(s): 'b'"),
        ("x = length([1], extra=2)", "arity:length() does not accept keyword arguments"),
    ] {
        let source = format!(
            "s = \"\"\ntry {{ {} }} catch e {{ s = e.kind + \":\" + e.message }}\ns",
            stmt
        );
        assert_eq!(eval_display(&source), expected, "source: {}", source);
    }
}

#[test]
fn chained_comparisons_are_rejected_through_interpreter() {
    let cases: &[(&str, &str)] = &[
        ("1 < 2 < 3", "1:7: comparison operators cannot be chained; use parentheses to group comparisons"),
        ("a < b == c", "1:7: comparison operators cannot be chained; use parentheses to group comparisons"),
        ("a == b < c", "1:8: comparison operators cannot be chained; use parentheses to group comparisons"),
        ("x in ys in zs", "1:9: comparison operators cannot be chained; use parentheses to group comparisons"),
        ("not a == b == c", "1:12: comparison operators cannot be chained; use parentheses to group comparisons"),
        (
            "a = 1\nb = 2\nc = 3\na == b == c",
            "4:8: comparison operators cannot be chained; use parentheses to group comparisons",
        ),
    ];
    for &(source, expected) in cases {
        let err = run_source(source).unwrap_err();
        assert_eq!(err.msg(), expected, "source: {:?}", source);
    }
}

#[test]
fn normal_comparisons_equality_and_membership_still_work() {
    let cases: &[(&str, bool)] = &[
        ("1 < 2", true),
        ("2 <= 2", true),
        ("3 > 4", false),
        ("3 >= 3", true),
        ("1 != 2", true),
        ("1 == 1", true),
        ("1 + 2 == 3", true),
        ("2 * 3 > 5", true),
        ("1 + 2 < 3 + 4", true),
        ("1 < 2 and 2 < 3", true),
        ("1 < 2 and 3 < 2", false),
        ("not 1 == 1", false),
        ("not 1 == 2", true),
        ("not 1 in [1, 2]", false),
        ("2 in [1, 2, 3]", true),
        ("4 in [1, 2, 3]", false),
        ("ys = [1, 2]\n2 in ys and 1 in ys", true),
        ("\"a\" in \"abc\"", true),
    ];
    for &(source, expected) in cases {
        let value = run_source(source).unwrap().expect("value");
        assert!(
            matches!(value, Value::Bool(actual) if actual == expected),
            "{:?} evaluated to {}, expected {}",
            source,
            value.repr(),
            expected
        );
    }
}


#[test]
fn nan_map_keys_rejected_in_literals_and_indexing() {
    for source in [
        // Map literals: direct, nested list, map-as-key carrying NaN as a value.
        "m = {float(\"NaN\"): 1}",
        "m = {[float(\"NaN\")]: 1}",
        "m = {[1, [float(\"NaN\")]]: 1}",
        "m = {{\"a\": float(\"NaN\")}: 1}",
        "m = {{\"a\": [float(\"NaN\")]}: 1}",
        "m = {[{\"a\": float(\"NaN\")}]: 1}",
        "m = {\"a\": 1, float(\"NaN\"): 2}",
        // Index reads.
        "m = {\"a\": 1}\nm[float(\"NaN\")]",
        "m = {\"a\": 1}\nm[[float(\"NaN\")]]",
        "m = {\"a\": 1}\nm[[1, [float(\"NaN\")]]]",
        "m = {\"a\": 1}\nm[{\"a\": float(\"NaN\")}]",
        // Index assignment: final and intermediate segments.
        "m = {\"a\": 1}\nm[float(\"NaN\")] = 2",
        "m = {\"a\": 1}\nm[[float(\"NaN\")]] = 2",
        "m = {\"a\": 1}\nm[{\"b\": [float(\"NaN\")]}] = 2",
        "m = {\"a\": {\"b\": 1}}\nm[[float(\"NaN\")]][\"b\"] = 2",
        "m = {\"a\": {\"b\": 1}}\nm[\"a\"][[float(\"NaN\")]][\"b\"] = 2",
        // Compound assignment: final and intermediate segments.
        "m = {\"a\": 1}\nm[float(\"NaN\")] += 2",
        "m = {\"a\": 1}\nm[[float(\"NaN\")]] += 2",
        "m = {\"a\": {\"b\": 1}}\nm[\"a\"][[float(\"NaN\")]][\"b\"] += 2",
        // Membership against a map.
        "m = {\"a\": 1}\nfloat(\"NaN\") in m",
        "m = {\"a\": 1}\n[float(\"NaN\")] in m",
        "m = {\"a\": 1}\n{\"x\": float(\"NaN\")} in m",
    ] {
        nan_key_error(source);
    }
}


#[test]
fn nan_variable_keys_rejected_everywhere() {
    let prelude = "nan = float(\"NaN\")\n";
    for tail in [
        "m = {nan: 1}",
        "m = {[nan]: 1}",
        "m = {\"a\": 1}\nm[nan]",
        "m = {\"a\": 1}\nm[[nan]]",
        "d = {\"a\": 1}\nd[nan] = 1",
        "d = {\"a\": 1}\nd[[nan]] = 1",
        "d = {\"a\": 1}\nd[nan] += 1",
        "m = {\"a\": 1}\nnan in m",
        "m = {\"a\": 1}\nm.get(nan)",
        "m = {\"a\": 1}\nm.get(nan, 0)",
        "m = {\"a\": 1}\nm.set(nan, 1)",
        "m = {\"a\": 1}\nm.contains(nan)",
        "m = {\"a\": 1}\nm.has(nan)",
        "m = {\"a\": 1}\nm.pop(nan, 0)",
        "m = {\"a\": 1}\nm.remove(nan)",
    ] {
        nan_key_error(&format!("{prelude}{tail}"));
    }
}


#[test]
fn nan_values_and_safe_keys_still_work() {
    // NaN as a map value, in a list, and in a nested map value is fine.
    assert!(matches!(nan_ok("m = {\"a\": float(\"NaN\")}\nm[\"a\"]"), Value::Number(n) if n.is_nan()));
    assert!(matches!(nan_ok("[float(\"NaN\"), 1][0]"), Value::Number(n) if n.is_nan()));
    assert!(matches!(nan_ok("m = {\"k\": {\"a\": float(\"NaN\")}}\nm[\"k\"][\"a\"]"), Value::Number(n) if n.is_nan()));
    // Safe composite keys: lists and maps without NaN.
    assert!(matches!(nan_ok("m = {[1, [2, 3]]: 5}\nm[[1, [2, 3]]]"), Value::Number(Number::Int(5))));
    assert!(matches!(nan_ok("m = {{\"a\": 1}: 5}\nm[{\"a\": 1}]"), Value::Number(Number::Int(5))));
    // Safe scalar keys: bool, none, string, non-integer float, function.
    assert!(matches!(nan_ok("m = {true: 1, none: 2, \"x\": 3, 1.5: 4}\nm[true] + m[none] + m[\"x\"] + m[1.5]"), Value::Number(Number::Int(10))));
    assert!(matches!(nan_ok("function f() { return 1 }\nm = {f: 7}\nm[f]"), Value::Number(Number::Int(7))));
    // Duplicate folding and ordinary map operations are unchanged.
    assert!(matches!(nan_ok("m = {\"a\": 1, \"a\": 2}\nm[\"a\"] + length(m)"), Value::Number(Number::Int(3))));
    assert!(matches!(nan_ok("m = {\"a\": 1}\nm.get(\"missing\", 42)"), Value::Number(Number::Int(42))));
    assert!(matches!(nan_ok("m = {\"a\": 1}\nm.contains(\"a\")"), Value::Bool(true)));
    assert!(matches!(nan_ok("m = {}\nm.set(\"a\", 3)\nm[\"a\"]"), Value::Number(Number::Int(3))));
    assert!(matches!(nan_ok("\"a\" in {\"a\": 1}"), Value::Bool(true)));
    // Equality and list membership are unchanged (NaN != NaN, not rejected).
    assert!(matches!(nan_ok("float(\"NaN\") == float(\"NaN\")"), Value::Bool(false)));
    assert!(matches!(nan_ok("[float(\"NaN\")] == [float(\"NaN\")]"), Value::Bool(false)));
    assert!(matches!(nan_ok("float(\"NaN\") in [float(\"NaN\")]"), Value::Bool(false)));
    assert!(matches!(nan_ok("{\"a\": float(\"NaN\")} == {\"a\": float(\"NaN\")}"), Value::Bool(false)));
}


#[test]
fn non_map_nan_uses_keep_existing_errors() {
    let err = run_source("[10, 20][float(\"NaN\")]").unwrap_err();
    assert!(err.msg().contains("index must be an integer"), "{}", err.msg());
    let err = run_source("\"ab\"[float(\"NaN\")]").unwrap_err();
    assert!(err.msg().contains("index must be an integer"), "{}", err.msg());
    let err = run_source("{\"a\": 1}[\"b\"]").unwrap_err();
    assert!(err.msg().contains("key not found"), "{}", err.msg());
}


#[test]
fn failed_nan_key_operations_do_not_mutate_the_map() {
    let mut interp = Interpreter::new();
    run_on(&mut interp, "d = {\"a\": 1}").unwrap();
    for source in [
        "d[float(\"NaN\")] = 2",
        "d[[float(\"NaN\")]] = 2",
        "d[float(\"NaN\")] += 2",
        "d.set(float(\"NaN\"), 2)",
        "d.pop(float(\"NaN\"), 0)",
        "d.remove(float(\"NaN\"), 0)",
    ] {
        let err = run_on(&mut interp, source).unwrap_err();
        assert_eq!(err.msg(), "cannot use NaN as a map key", "source: {source}");
        assert_eq!(err.kind(), "value", "source: {source}");
        let len = run_on(&mut interp, "length(d)").unwrap().expect("length");
        assert!(matches!(len, Value::Number(Number::Int(1))), "source: {source}");
        let a = run_on(&mut interp, "d[\"a\"]").unwrap().expect("d[a]");
        assert!(matches!(a, Value::Number(Number::Int(1))), "source: {source}");
    }
}


#[test]
fn nan_key_validation_happens_after_rhs_and_index_evaluation() {
    // SPEC 6.5: RHS first, then index sub-expressions, then validation.
    let mut interp = Interpreter::new();
    run_on(
        &mut interp,
        "log = []\nfunction rhs() {\n  log.append(\"rhs\")\n  return 2\n}\nfunction idx() {\n  log.append(\"idx\")\n  return [float(\"NaN\")]\n}\nd = {}",
    )
    .unwrap();
    let err = run_on(&mut interp, "d[idx()] = rhs()").unwrap_err();
    assert_eq!(err.msg(), "cannot use NaN as a map key");
    assert_eq!(err.kind(), "value");
    let order = run_on(&mut interp, "log[0] + \",\" + log[1]").unwrap().expect("order");
    assert!(matches!(&order, Value::Str(s) if &**s == "rhs,idx"), "{}", order.repr());
    let len = run_on(&mut interp, "length(d)").unwrap().expect("length");
    assert!(matches!(len, Value::Number(Number::Int(0))));
}


#[test]
fn elif_statement_without_else_and_first_truthy_wins() {
    assert_eq!(
        display_of("result = \"unset\"\nif true {\n  result = \"first\"\n} elif true {\n  result = \"elif\"\n} else {\n  result = \"else\"\n}\nresult"),
        "first"
    );
    assert_eq!(
        display_of("result = \"unset\"\nif false {\n  result = \"first\"\n} elif false {\n  result = \"elif\"\n}\nresult"),
        "unset"
    );
}


#[test]
fn elif_conditions_run_in_order_only_until_truthy() {
    let source = "log = {}\nfunction check(name, result) {\n  log[name] = true\n  return result\n}\nx = 0\nif check(\"a\", false) {\n  x = 1\n} elif check(\"b\", true) {\n  x = 2\n} elif check(\"c\", true) {\n  x = 3\n} else {\n  x = 4\n}\n[x, log]";
    assert_eq!(display_of(source), "[2, {\"a\": true, \"b\": true}]");
    let expr_source = "log = {}\nfunction check(name, result) {\n  log[name] = true\n  return result\n}\ny = if check(\"d\", true) { \"picked\" } elif check(\"e\", true) { \"no\" } else { \"else\" }\nresult = [y, log]\nresult";
    assert_eq!(display_of(expr_source), "[\"picked\", {\"d\": true}]");
    let falsy_source = "log = {}\nfunction check(name, result) {\n  log[name] = true\n  return result\n}\nz = if check(\"f\", false) { \"no\" } elif check(\"g\", false) { \"no\" }\nresult = [z, log]\nresult";
    assert_eq!(display_of(falsy_source), "[none, {\"f\": true, \"g\": true}]");
}


#[test]
fn elif_conditions_use_truthiness() {
    let source = "a = if 0 { \"zero\" } elif true { \"no\" } else { \"else\" }\nb = if none { \"no\" } elif \"\" { \"empty\" } else { \"else\" }\nc = if false { \"no\" } elif none { \"no\" } else { \"else\" }\nresult = [a, b, c]\nresult";
    assert_eq!(display_of(source), "[\"zero\", \"empty\", \"else\"]");
    let stmt = "result = \"unset\"\nif 0 {\n  result = \"zero\"\n} elif true {\n  result = \"no\"\n}\nresult";
    assert_eq!(display_of(stmt), "zero");
}


#[test]
fn chained_comparisons_across_lines_are_rejected_when_run() {
    let err = run_source("a = 1\nb = 2\nc = 3\na == b\n== c").unwrap_err();
    assert_eq!(err.msg(), "5:1: comparison operators cannot be chained; use parentheses to group comparisons");
    let err = run_source("x = (1 < 2\n< 3)").unwrap_err();
    assert!(err.msg().contains("comparison operators cannot be chained"), "{}", err.msg());
}

#[test]
fn formatted_strings_with_newline_termination_when_run() {
    assert!(matches!(&value_of("name = \"ada\"\nx = f\"hi {name}\"\nx"), Value::Str(s) if &**s == "hi ada"));
    assert!(matches!(&value_of("x = f\"a\" +\n\"b\"\nx"), Value::Str(s) if &**s == "ab"));
    assert!(matches!(&value_of("s = \" AB \"\nx = f\" {s} \"\n.strip()\nx"), Value::Str(s) if &**s == "AB"));
    assert!(matches!(&value_of("name = \"ada\"\nx = [\nf\"{name}\",\n]\nx[0]"), Value::Str(s) if &**s == "ada"));
    assert!(matches!(&value_of("v = 3\nx = f\"outer {f'inner {v}'}\"\nx"), Value::Str(s) if &**s == "outer inner 3"));
}
