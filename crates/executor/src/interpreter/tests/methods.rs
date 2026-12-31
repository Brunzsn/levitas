use super::*;


#[test]
fn parenthesized_mutating_receivers_discard_mutation() {
    // SPEC 7.1: a mutating COW method whose receiver is a parenthesized
    // expression (not a place) is applied to a temporary: the return
    // value is kept, the mutation is discarded.
    assert_eq!(repr_of("xs = [1]; (xs).append(2); xs"), "[1]");
    assert_eq!(repr_of("xs = [1]; xs.append(2); xs"), "[1, 2]");
    assert_eq!(repr_of("xs = [1, 2]; result = (xs).pop(); result"), "2");
    assert_eq!(repr_of("xs = [1, 2]; (xs).pop(); xs"), "[1, 2]");
    assert_eq!(repr_of("xs = [2, 1]; (xs).sort(); xs"), "[2, 1]");
    // Nested place-shaped receiver: (b.items) is parenthesized, so the
    // append/pop lands on a temporary list, not on b.items.
    assert_eq!(repr_of("record Box { items }\nb = Box { items: [1] }; (b.items).append(2); b"), "Box { items: [1] }");
    assert_eq!(repr_of("record Box { items }\nb = Box { items: [1] }; result = (b.items).pop(); result"), "1");
    assert_eq!(repr_of("record Box { items }\nb = Box { items: [1] }; (b.items).pop(); b"), "Box { items: [1] }");
    assert_eq!(repr_of("record Box { items }\nb = Box { items: [1] }; b.items.append(2); b"), "Box { items: [1, 2] }");
}


#[test]
fn method_extraction_is_an_error_for_other_types() {
    err_contains("y = \"hi\".upper", "string has no attribute 'upper' (methods must be called)");
    err_contains("xs = [1]\ny = xs.append", "list has no attribute 'append' (methods must be called)");
    err_contains("y = (1).foo", "int has no attribute 'foo' (methods must be called)");
    err_contains("y = true.foo", "bool has no attribute 'foo' (methods must be called)");
    err_contains("y = none.foo", "none has no attribute 'foo' (methods must be called)");
    assert_eq!(repr_of("m = {\"a\": 1}\nm.a"), "1");
}


#[test]
fn sort_rejects_nan_keys() {
    let err = run_source("values = [float(\"NaN\"), 1.0]\nvalues.sort()").unwrap_err();
    assert!(err.msg().contains("cannot compare NaN"), "{}", err.msg());
}


#[test]
fn range_length_enumerate_and_indices_are_exact() {
    assert_eq!(eval_repr("range(3)"), "[0, 1, 2]");
    assert_eq!(eval_repr("range(1, 4)"), "[1, 2, 3]");
    assert_eq!(eval_repr("range(5, 0, -2)"), "[5, 3, 1]");
    assert_eq!(eval_repr("range(0)"), "[]");
    assert_eq!(eval_repr("range(5, 0)"), "[]");
    assert_eq!(eval_repr("range(0, 10, 3)"), "[0, 3, 6, 9]");
    assert_error("range(1.0, 4.0)", "range() argument must be an integer, got float");
    assert_eq!(eval_repr("range(9007199254740993, 9007199254740996)"), "[9007199254740993, 9007199254740994, 9007199254740995]");
    match eval_value("range(9007199254740993, 9007199254740996)") {
        Value::List(items) => assert!(matches!(items[0], Value::Number(Number::Int(9007199254740993))), "{:?}", items[0]),
        other => panic!("expected list, got {}", other.repr()),
    }
    assert_error("range(1.5)", "range() argument must be an integer, got float");
    assert_error("range(\"a\")", "range() argument must be an integer, got string");
    assert_error("range(0, 10, 0)", "range() step must not be zero");
    assert_error("range(0, 10000001)", "range() is too large");
    assert_error("range(9223372036854775807, -9223372036854775807, -1)", "range() is too large");

    assert_int("length([1, 2])", 2);
    assert_int("length(\"abc\")", 3);
    assert_int("length({1: \"a\"})", 1);
    assert_eq!(
        eval_repr("enumerate([10, 20])"),
        "[Pair { first: 0, second: 10 }, Pair { first: 1, second: 20 }]"
    );
    match eval_value("enumerate([10, 20])") {
        Value::List(items) => match &items[0] {
            Value::Record(rec) => {
                assert_eq!(rec.typ.name(), "Pair");
                assert_eq!(rec.typ.fields(), &["first".to_string(), "second".to_string()]);
                assert!(matches!(rec.fields[0], Value::Number(Number::Int(0))), "{:?}", rec.fields[0]);
                assert_eq!(rec.fields[1], Value::int(10));
            }
            other => panic!("expected Pair record, got {}", other.repr()),
        },
        other => panic!("expected list, got {}", other.repr()),
    }
    assert_error("enumerate(1)", "enumerate() expects a list, string, map or bytes, got int");
    assert_int("[10, 20].index(20)", 1);
    assert_int("[1, 1, 2].count(1)", 2);
    assert_int("\"abc\".find(\"b\")", 1);
    assert_int("\"abc\".find(\"z\")", -1);
    assert_int("[1, 2].length()", 2);
    assert_int("\"abc\".length()", 3);
}


#[test]
fn sort_requires_homogeneous_ordered_keys() {
    assert_eq!(eval_repr("l = [3, 1, 2]\nl.sort()\nl"), "[1, 2, 3]");
    assert_eq!(eval_repr("l = [3.5, 1.5, 2.5]\nl.sort()\nl"), "[1.5, 2.5, 3.5]");
    assert_eq!(
        eval_repr("l = [9007199254740993, 9007199254740992]\nl.sort()\nl"),
        "[9007199254740992, 9007199254740993]"
    );
    // Mixed int/float keys are not comparable at runtime (SPEC 7.2).
    assert_eq!(
        err_msg("l = [9007199254740993, 9007199254740992.0]\nl.sort()"),
        "sort() keys must be all numbers, all strings, or all bytes"
    );
}


#[test]
fn builtin_methods_are_positional_only() {
    err_contains("xs=[]\nxs.append(x=1)", "append() does not accept keyword arguments");
    err_contains("s=\"hi\"\nprint(s.length(x=1))", "length() does not accept keyword arguments");
    err_contains("xs=[1]\nprint(xs.pop(x=0))", "pop() does not accept keyword arguments");
    err_contains("xs=[2, 1]\nxs.sort(key=1)", "sort() does not accept keyword arguments");
    err_contains("xs=[2, 1]\nxs.sort(1, 2, key=3)", "sort() does not accept keyword arguments");
    err_contains("xs=[]\nprint(xs.copy(x=1))", "copy() does not accept keyword arguments");
    // Keyword rejection wins over arity (append wants exactly 1 argument).
    err_contains("xs=[]\nxs.append(1, x=2)", "append() does not accept keyword arguments");
}


#[test]
fn evaluation_order_method_arguments_before_receiver() {
    // Temporary receiver: the receiver call runs after the argument.
    let source = "log=[]\nfunction mark(v) { log.append(v); return v }\nfunction getlist() { log.append(\"recv\"); return [] }\ngetlist().append(mark(\"arg\"))\nlog";
    assert_eq!(eval_repr(source), "[\"arg\", \"recv\"]");
    // Place receiver: index sub-expressions run after the arguments.
    let source2 = "log=[]\nlists=[[1]]\nfunction idx() { log.append(\"idx\"); return 0 }\nfunction mark(v) { log.append(v); return 9 }\nlists[idx()].append(mark(\"arg\"));[lists, log]";
    assert_eq!(eval_repr(source2), "[[[1, 9]], [\"arg\", \"idx\"]]");
}


#[test]
fn evaluation_order_sort_arguments_before_receiver() {
    let source = "log=[]\nfunction getlist() { log.append(\"recv\"); return [2, 1] }\nfunction keyfn() { log.append(\"arg\"); return (x)=>x }\ngetlist().sort(keyfn())\nlog";
    assert_eq!(eval_repr(source), "[\"arg\", \"recv\"]");
    // Place receiver: arguments first, then receiver index expressions
    // exactly once, and the sorted list is written back in place.
    let source2 = "log=[]\nlists=[[3, 1, 2]]\nfunction idx() { log.append(\"idx\"); return 0 }\nfunction keyfn() { log.append(\"arg\"); return (x)=>x }\nlists[idx()].sort(keyfn());[lists, log]";
    assert_eq!(eval_repr(source2), "[[[1, 2, 3]], [\"arg\", \"idx\"]]");
}


#[test]
fn sort_key_function_receives_defaults() {
    // Internal positional calls fill omitted optional parameters.
    let source = "xs=[3, 1, 2]\nxs.sort((x, unused=0)=>x)\nxs";
    assert_eq!(eval_repr(source), "[1, 2, 3]");
}


#[test]
fn captured_index_place_assignment_is_read_only() {
    assert_error(r#"
function outer() {
  xs = [1, 2]
  function inner() { xs[0] = 99 }
  inner()
}
outer()
"#, "cannot mutate captured binding 'xs' (captured by value; use a cell)");
}


#[test]
fn captured_key_place_assignment_is_read_only() {
    assert_error(r#"
function outer() {
  m = {"k": 1}
  function inner() { m.k = 2 }
  inner()
}
outer()
"#, "cannot mutate captured binding 'm' (captured by value; use a cell)");
}


#[test]
fn captured_compound_place_assignment_is_read_only() {
    assert_error(r#"
function outer() {
  xs = [10]
  function inner() { xs[0] += 5 }
  inner()
}
outer()
"#, "cannot mutate captured binding 'xs' (captured by value; use a cell)");
}


#[test]
fn captured_mutating_methods_are_read_only() {
    assert_error(r#"
function outer() {
  xs = [1]
  function inner() { xs.append(2) }
  inner()
}
outer()
"#, "cannot mutate captured binding 'xs' (captured by value; use a cell)");
    assert_error(r#"
function outer() {
  xs = [1]
  function inner() { return xs.pop() }
  inner()
}
outer()
"#, "cannot mutate captured binding 'xs' (captured by value; use a cell)");
    assert_error(r#"
function outer() {
  m = {}
  function inner() { m.set("k", 1) }
  inner()
}
outer()
"#, "cannot mutate captured binding 'm' (captured by value; use a cell)");
}


#[test]
fn captured_sort_is_read_only() {
    assert_error(r#"
function outer() {
  xs = [3, 1, 2]
  function inner() { xs.sort() }
  inner()
}
outer()
"#, "cannot mutate captured binding 'xs' (captured by value; use a cell)");
}


#[test]
fn mutating_method_through_captured_place_is_read_only() {
    assert_error(r#"
function outer() {
  xs = [[1]]
  function inner() { xs[0].append(2) }
  inner()
}
outer()
"#, "cannot mutate captured binding 'xs' (captured by value; use a cell)");
}


#[test]
fn read_only_methods_on_captured_values_are_allowed() {
    assert_repr(r#"
function outer() {
  xs = [1, 2, 3]
  m = {"a": 5}
  s = "hi"
  function inner() {
return [xs.length(), xs.get(1), m.get("a"), m.keys().length(), s.upper(), xs.copy().length()]
  }
  return inner()
}
outer()
"#, "[3, 2, 5, 1, \"HI\", 3]");
}


#[test]
fn place_assignment_to_uninitialized_local_errors() {
    assert_error(r#"
function f() {
  xs[0] = 1
  xs = [9]
  return xs
}
f()
"#, "local variable 'xs' is used before assignment");
}


#[test]
fn compound_place_assignment_updates_local_and_global() {
    assert_repr(r#"
function f() {
  xs = [10]
  xs[0] += 5
  return xs
}
f()
"#, "[15]");
    assert_repr(r#"
g = [10]
function f() { g[0] += 5 }
f()
g
"#, "[15]");
}


#[test]
fn local_mutating_methods_and_sort_persist() {
    assert_repr(r#"
function f() {
  xs = [3, 1, 2]
  xs.sort()
  xs.append(4)
  return xs
}
f()
"#, "[1, 2, 3, 4]");
    assert_repr(r#"
g = [3, 1, 2]
function f() { g.sort() }
f()
g
"#, "[1, 2, 3]");
}


#[test]
fn invalid_destructuring_pattern_ast_is_rejected() {
    let stmt = Stmt {
        line: 1,
        kind: StmtKind::Assign {
            target: Box::new(Expr {
                line: 1,
                kind: ExprKind::List(vec![Expr { line: 1, kind: ExprKind::NumberLit(Number::Int(1)) }]),
            }),
            op: AssignOp::Set,
            value: Expr {
                line: 1,
                kind: ExprKind::List(vec![Expr { line: 1, kind: ExprKind::NumberLit(Number::Int(2)) }]),
            },
        },
    };
    let mut interp = Interpreter::new();
    let e = interp.run(&[stmt]).unwrap_err();
    assert!(e.msg().contains("invalid destructuring pattern"), "{}", e.msg());
}


#[test]
fn invalid_assignment_target_ast_is_rejected() {
    let stmt = Stmt {
        line: 1,
        kind: StmtKind::Assign {
            target: Box::new(Expr {
                line: 1,
                kind: ExprKind::Call(Box::new(Expr { line: 1, kind: ExprKind::Var("f".to_string()) }), vec![]),
            }),
            op: AssignOp::Set,
            value: Expr { line: 1, kind: ExprKind::NumberLit(Number::Int(2)) },
        },
    };
    let mut interp = Interpreter::new();
    let e = interp.run(&[stmt]).unwrap_err();
    assert!(e.msg().contains("invalid assignment target"), "{}", e.msg());
}


#[test]
fn non_rooted_place_assignment_is_invalid_target() {
    assert_error(r#"
function make() { return [1, 2] }
make()[0] = 99
"#, "invalid assignment target");
}


#[test]
fn builtin_only_and_undefined_roots_are_not_places() {
    assert_error("print[0] = 99", "undefined variable 'print'");
    assert_error("print.foo = 99", "undefined variable 'print'");
    assert_error("missing[0] = 99", "undefined variable 'missing'");
}


#[test]
fn place_assignment_evaluation_order_rhs_then_indices_left_to_right() {
    assert_repr(r#"
log = []
function rhs() {
  log.append("rhs")
  return 99
}
function idx1() {
  log.append("i1")
  return 0
}
function idx2() {
  log.append("i2")
  return 1
}
a = [[0, 0], [0, 0]]
a[idx1()][idx2()] = rhs()
log
"#, "[\"rhs\", \"i1\", \"i2\"]");
}


#[test]
fn place_assignment_path_copies_for_cow_isolation() {
    assert_repr(r#"
a = [[1, 2], [3]]
b = a
b[0][1] = 99;
[a, b]
"#, "[[[1, 2], [3]], [[1, 99], [3]]]");
}


#[test]
fn intermediate_and_final_place_errors() {
    assert_error(r#"
m = {}
m["k"][0] = 1
"#, "key not found: \"k\"");
    assert_error("a = [1]\na[5] = 2", "index out of bounds: 5 (length 1)");
    assert_error(r#"
s = "hi"
s[0] = "x"
"#, "strings are immutable: cannot assign to a string index");
    assert_error(r#"
s = "hi"
s[0].x = 1
"#, "cannot mutate through a string index (strings are immutable)");
}


#[test]
fn map_final_place_assignment_inserts_new_key() {
    assert_number(r#"
m = {}
m["k"] = 1
m["k"]
"#, 1.0);
}


#[test]
fn builtin_only_root_mutating_method_calls_are_undefined() {
    for source in [
        "print.append(1)",
        "print.push(1)",
        "print.extend([1])",
        "print.pop()",
        "print.insert(0, 1)",
        "print.remove(1)",
        "print.clear()",
        "print.set(\"k\", 1)",
        "print.sort()",
    ] {
        assert_error(source, "undefined variable 'print'");
    }
}


#[test]
fn bound_builtin_name_mutating_methods_work() {
    assert_repr(r#"
print = [1]
print.append(2)
print
"#, "[1, 2]");
    assert_repr(r#"
function f(print) {
  print.append(2)
  return print
}
f([1])
"#, "[1, 2]");
    assert_repr(r#"
function f() {
  print = [1]
  print.append(2)
  return print
}
f()
"#, "[1, 2]");
}


#[test]
fn parenthesized_comparisons_still_work() {
    let cases: &[(&str, bool)] = &[
        ("(1 < 2) == true", true),
        ("(1 < 2) == false", false),
        ("(1 == 1) == true", true),
        ("not (1 == 1) == false", true),
        ("(2 in [1, 2]) == true", true),
        ("x = 3; (x == 3) == true", true),
        ("a = 1; b = 1; c = true; (a == b) == c", true),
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
fn nan_map_keys_rejected_in_map_methods() {
    for source in [
        "m = {\"a\": 1}\nm.get(float(\"NaN\"))",
        "m = {\"a\": 1}\nm.get(float(\"NaN\"), 0)",
        "m = {\"a\": 1}\nm.get([float(\"NaN\")], 0)",
        "m = {\"a\": 1}\nm.set(float(\"NaN\"), 2)",
        "m = {\"a\": 1}\nm.set([1, float(\"NaN\")], 2)",
        "m = {\"a\": 1}\nm.set({\"x\": float(\"NaN\")}, 2)",
        "m = {\"a\": 1}\nm.contains(float(\"NaN\"))",
        "m = {\"a\": 1}\nm.has([float(\"NaN\")])",
        "m = {\"a\": 1}\nm.pop(float(\"NaN\"), 0)",
        "m = {\"a\": 1}\nm.pop(float(\"NaN\"))",
        "m = {\"a\": 1}\nm.remove(float(\"NaN\"), 0)",
        "m = {\"a\": 1}\nm.remove([float(\"NaN\")])",
        "m = {\"a\": {}}\nm[\"a\"].set(float(\"NaN\"), 1)",
        "m = {\"a\": {\"b\": 1}}\nm[[float(\"NaN\")]].get(\"b\")",
        "{}.get(float(\"NaN\"), 0)",
        "{}.set(float(\"NaN\"), 1)",
    ] {
        nan_key_error(source);
    }
}


#[test]
fn readonly_methods_work_on_captured_bindings() {
    let got = val(r#"
        function make() {
            xs = [10, 20, 20]
            m = {"a": 1}
            s = " Hi "
            return () => [xs.length(), xs.count(20), xs.index(20), xs.get(-1), m.length(), m.keys(), m.get("a"), m.has("a"), s.strip(), s.upper(), xs.copy()]
        }
        make()()
    "#);
    assert_eq!(got, list(vec![
        num(3.0), num(2.0), num(1.0), num(20.0), num(1.0),
        list(vec![s("a")]), num(1.0), Value::Bool(true),
        s("Hi"), s(" HI "), list(vec![num(10.0), num(20.0), num(20.0)]),
    ]));
}


#[test]
fn readonly_methods_work_on_temporaries_locals_and_globals() {
    assert_eq!(
        val(r#"[[10, 20].length(), {"a": 1}.get("a", 9), "ab".upper(), "abc"[0].upper(), [1, 2].pop()]"#),
        list(vec![num(2.0), num(1.0), s("AB"), s("A"), num(2.0)])
    );
    assert_eq!(
        val("g = [1, 2, 3]
function f(xs) { return [xs.length(), g.length(), xs.get(0)] }
f([9])"),
        list(vec![num(1.0), num(3.0), num(9.0)])
    );
    assert_eq!(val("[10, 20, 30].get(-1)"), num(30.0));
}


#[test]
fn mutating_methods_on_local_places_inside_functions() {
    assert_eq!(
        val(r#"
            function f(xs) {
                ys = [1]
                ys.append(2)
                xs.push(3)
                m = {}
                m.set("a", 1)
                return [xs, ys, m]
            }
            f([9])
        "#),
        list(vec![
            list(vec![num(9.0), num(3.0)]),
            list(vec![num(1.0), num(2.0)]),
            map_of(vec![(s("a"), num(1.0))]),
        ])
    );
}


#[test]
fn mutating_methods_on_global_places_inside_functions_persist() {
    assert_eq!(
        val(r#"
            g = [1]
            m = {"a": 1}
            function f() {
                g.append(2)
                m.set("b", 2)
            }
            f();
            [g, m]
        "#),
        list(vec![
            list(vec![num(1.0), num(2.0)]),
            map_of(vec![(s("a"), num(1.0)), (s("b"), num(2.0))]),
        ])
    );
}


#[test]
fn mutating_nested_place_path_copies_and_isolates_aliases() {
    assert_eq!(
        val(r#"
            xs = [[1], [2]]
            ys = xs
            xs[0].append(99)
            m = {"inner": [1]}
            n = m
            m.inner.append(2)
            bag = [{"v": [1]}]
            bag2 = bag
            bag[0]["v"].append(5);
            [xs, ys, m, n, bag, bag2]
        "#),
        list(vec![
            list(vec![list(vec![num(1.0), num(99.0)]), list(vec![num(2.0)])]),
            list(vec![list(vec![num(1.0)]), list(vec![num(2.0)])]),
            map_of(vec![(s("inner"), list(vec![num(1.0), num(2.0)]))]),
            map_of(vec![(s("inner"), list(vec![num(1.0)]))]),
            list(vec![map_of(vec![(s("v"), list(vec![num(1.0), num(5.0)]))])]),
            list(vec![map_of(vec![(s("v"), list(vec![num(1.0)]))])]),
        ])
    );
}


#[test]
fn captured_mutating_methods_are_rejected() {
    assert_eq!(
        err_msg("function make() { xs = [1, 2]; return () => xs.append(3) }
make()()"),
        "cannot mutate captured binding 'xs' (captured by value; use a cell)"
    );
    assert_eq!(
        err_msg("function make() { xs = [1, 2]; return () => xs.pop() }
make()()"),
        "cannot mutate captured binding 'xs' (captured by value; use a cell)"
    );
    assert_eq!(
        err_msg("function make() { m = {}; return () => m.set(\"a\", 1) }
make()()"),
        "cannot mutate captured binding 'm' (captured by value; use a cell)"
    );
    assert_eq!(
        err_msg("function make() { xs = [[1]]; return () => xs[0].append(2) }
make()()"),
        "cannot mutate captured binding 'xs' (captured by value; use a cell)"
    );
    assert_eq!(
        err_msg("function make() { xs = [2, 1]; return () => xs.sort() }
make()()"),
        "cannot mutate captured binding 'xs' (captured by value; use a cell)"
    );
}


#[test]
fn temp_receiver_mutation_is_discarded_but_return_value_kept() {
    assert_eq!(val("[1, 2, 3].pop()"), num(3.0));
    assert_eq!(val("([1, 2, 3]).pop()"), num(3.0));
    assert_eq!(
        val("base = [1, 2]\nfunction getbase() { return base }\n(getbase()).append(3)\nbase"),
        list(vec![num(1.0), num(2.0)])
    );
    assert_eq!(val("{\"a\": 1}.pop(\"a\")"), num(1.0));
    assert_eq!(
        val("base = [1, 2]
function getbase() { return base }
getbase().append(3)
base"),
        list(vec![num(1.0), num(2.0)])
    );
    assert_eq!(
        val("base = [1, 2]
function getbase() { return base }
getbase().pop()
base"),
        list(vec![num(1.0), num(2.0)])
    );
    assert_eq!(
        val("base = [1, 2]
function getbase() { return base }
getbase().pop()"),
        num(2.0)
    );
}


#[test]
fn builtin_only_and_undefined_roots() {
    assert_eq!(err_msg("print.append(1)"), "undefined variable 'print'");
    assert_eq!(err_msg("nope.append(1)"), "undefined variable 'nope'");
    assert_eq!(err_msg("nope.length()"), "undefined variable 'nope'");
    assert_eq!(err_msg("print.length()"), "function has no method 'length'");
    assert_eq!(val("print.copy()"), Value::Builtin("print".to_string()));
}


#[test]
fn unknown_method_messages_by_receiver_type() {
    assert_eq!(err_msg("[1].foo()"), "list has no method 'foo'");
    assert_eq!(err_msg("{\"a\": 1}.foo()"), "map has no method 'foo'");
    assert_eq!(err_msg("\"x\".foo()"), "string has no method 'foo'");
    assert_eq!(err_msg("none.foo()"), "none has no method 'foo'");
    assert_eq!(err_msg("true.foo()"), "bool has no method 'foo'");
    assert_eq!(err_msg("(5).foo()"), "int has no method 'foo'");
    assert_eq!(err_msg("function f() { return 1 }
f.foo()"), "function has no method 'foo'");
    assert_eq!(err_msg("print.foo()"), "function has no method 'foo'");
    assert_eq!(err_msg("[1].has(1)"), "list has no method 'has'");
    // A mutating name on a bound non-container dispatches by type.
    assert_eq!(err_msg("s = \"x\"\ns.append(1)"), "string has no method 'append'");
    assert_eq!(err_msg("n = 5\nn.append(1)"), "int has no method 'append'");
}


#[test]
fn copy_works_on_any_value_with_arity_check() {
    assert_eq!(
        val(r#"[(5).copy(), none.copy(), true.copy(), "x".copy(), [1].copy(), {"a": 1}.copy()]"#),
        list(vec![
            num(5.0), Value::None, Value::Bool(true), s("x"),
            list(vec![num(1.0)]),
            map_of(vec![(s("a"), num(1.0))]),
        ])
    );
    assert_eq!(val("function f(x) { return x }
f.copy() == f"), Value::Bool(true));
    assert_eq!(
        val(r#"
            function make() {
                xs = [1, 2]
                function inner() { c = xs.copy(); c.append(9); return [c, xs.copy()] }
                return inner
            }
            make()()
        "#),
        list(vec![
            list(vec![num(1.0), num(2.0), num(9.0)]),
            list(vec![num(1.0), num(2.0)]),
        ])
    );
    assert_eq!(err_msg("[1].copy(1)"), "copy() expects 0 argument(s), got 1");
    assert_eq!(err_msg("(5).copy(1, 2)"), "copy() expects 0 argument(s), got 2");
}


#[test]
fn attribute_extraction_is_an_error_for_non_maps() {
    assert_eq!(err_msg("xs = [1]\nxs.length"), "list has no attribute 'length' (methods must be called)");
    assert_eq!(err_msg("\"x\".upper"), "string has no attribute 'upper' (methods must be called)");
    assert_eq!(err_msg("(5).foo"), "int has no attribute 'foo' (methods must be called)");
    assert_eq!(err_msg("none.foo"), "none has no attribute 'foo' (methods must be called)");
}


#[test]
fn sort_is_stable_and_calls_key_in_item_order() {
    assert_eq!(
        val("xs = [3, 1, 2]\nxs.sort()\nxs"),
        list(vec![num(1.0), num(2.0), num(3.0)])
    );
    assert_eq!(
        val("xs = [\"b\", \"a\"]\nxs.sort()\nxs"),
        list(vec![s("a"), s("b")])
    );
    assert_eq!(
        val(r#"
            xs = [[1, "a"], [1, "b"], [0, "c"]]
            function byfirst(p) { return p[0] }
            xs.sort(byfirst)
            xs
        "#),
        list(vec![
            list(vec![num(0.0), s("c")]),
            list(vec![num(1.0), s("a")]),
            list(vec![num(1.0), s("b")]),
        ])
    );
    assert_eq!(
        val(r#"
            log = []
            function key(x) { log.append(x); return 0 - x }
            xs = [3, 1, 2]
            xs.sort(key);
            [xs, log]
        "#),
        list(vec![
            list(vec![num(3.0), num(2.0), num(1.0)]),
            list(vec![num(3.0), num(1.0), num(2.0)]),
        ])
    );
    assert_eq!(val("xs = [2, 1]\nxs.sort() == none"), Value::Bool(true));
    assert_eq!(val("xs = []\nxs.sort()\nxs"), list(vec![]));
    assert_eq!(val("xs = []\nxs.sort((x) => x.foo)\nxs"), list(vec![]));
    assert_eq!(val("[2, 1].sort()"), Value::None);
}


#[test]
fn sort_errors() {
    assert_eq!(err_msg("\"abc\".sort()"), "sort() must be called on a list, got string");
    assert_eq!(err_msg("(5).sort()"), "sort() must be called on a list, got int");
    assert_eq!(err_msg("m = {}\nm.sort()"), "sort() must be called on a list, got map");
    assert_eq!(
        err_msg("xs = [1, \"a\"]\nxs.sort()"),
        "sort() keys must be all numbers, all strings, or all bytes"
    );
    assert_eq!(
        err_msg("xs = [true, false]\nxs.sort()"),
        "sort() keys must be all numbers, all strings, or all bytes"
    );
    assert_eq!(
        err_msg("function key(x) { if x == 1 { return \"a\" } return 2 }
xs = [1, 2]
xs.sort(key)"),
        "sort() keys must be all numbers, all strings, or all bytes"
    );
    assert_eq!(err_msg("[1, 2].sort((x) => float(\"NaN\"))"), "cannot compare NaN");
    assert_eq!(
        err_msg("xs = [1, 2]\nxs.sort((x) => if x == 1 { 1.0 } else { 2 })"),
        "sort() keys must be all numbers, all strings, or all bytes"
    );
    assert_eq!(
        err_msg("function key(x) { return x.foo }
xs = [1]
xs.sort(key)"),
        "int has no attribute 'foo' (methods must be called)"
    );
    assert_eq!(err_msg("[1].sort(1, 2)"), "sort() expects 0 or 1 argument(s), got 2");
}


#[test]
fn sort_mutating_semantics_global_nested_temp() {
    assert_eq!(
        val("g = [2, 1]
function srt() { g.sort() }
srt()
g"),
        list(vec![num(1.0), num(2.0)])
    );
    assert_eq!(val("m = [[2, 1]]\nm[0].sort()\nm"), list(vec![list(vec![num(1.0), num(2.0)])]));
    assert_eq!(
        val("o = {\"xs\": [2, 1]}\no.xs.sort()\no"),
        map_of(vec![(s("xs"), list(vec![num(1.0), num(2.0)]))])
    );
    assert_eq!(
        val("base = [2, 1]
function getbase() { return base }
getbase().sort()
base"),
        list(vec![num(2.0), num(1.0)])
    );
    assert_eq!(
        val("xs = [2, 1]\nys = xs\nxs.sort();\n[xs, ys]"),
        list(vec![
            list(vec![num(1.0), num(2.0)]),
            list(vec![num(2.0), num(1.0)]),
        ])
    );
}


#[test]
fn method_args_evaluate_before_receiver_left_to_right() {
    assert_eq!(
        val(r#"
            log = []
            function mark(v) { log.append(v); return v }
            function getlist() { log.append("recv"); return [10, 20] }
            r = getlist().get(mark(1));
            [r, log]
        "#),
        list(vec![num(20.0), list(vec![num(1.0), s("recv")])])
    );
    assert_eq!(
        val(r#"
            log = []
            function idx() { log.append("idx"); return 0 }
            function argval() { log.append("arg"); return 99 }
            xs = [[1], [2]]
            xs[idx()].append(argval());
            [xs, log]
        "#),
        list(vec![
            list(vec![list(vec![num(1.0), num(99.0)]), list(vec![num(2.0)])]),
            list(vec![s("arg"), s("idx")]),
        ])
    );
    assert_eq!(
        val(r#"
            log = []
            function idxf() { log.append("index"); return 1 }
            function valf() { log.append("value"); return 9 }
            xs = [0, 0]
            xs.insert(idxf(), valf());
            [xs, log]
        "#),
        list(vec![
            list(vec![num(0.0), num(9.0), num(0.0)]),
            list(vec![s("index"), s("value")]),
        ])
    );
    assert_eq!(
        val(r#"
            log = []
            function getlist() { log.append("recv"); return [2, 1] }
            function getkey() { log.append("keyarg"); return (x) => 0 - x }
            getlist().sort(getkey())
            log
        "#),
        list(vec![s("keyarg"), s("recv")])
    );
    assert_eq!(
        val(r#"
            log = []
            function idx() { log.append("idx"); return 0 }
            m = [[2, 1], [4, 3]]
            m[idx()].sort();
            [m, log]
        "#),
        list(vec![
            list(vec![list(vec![num(1.0), num(2.0)]), list(vec![num(4.0), num(3.0)])]),
            list(vec![s("idx")]),
        ])
    );
    assert_eq!(
        val(r#"
            log = []
            function idx() { log.append("idx"); return 1 }
            a = ["x", "yy"]
            r = a[idx()].length();
            [r, log]
        "#),
        list(vec![num(2.0), list(vec![s("idx")])])
    );
}


#[test]
fn method_arity_errors_are_uniform() {
    assert_eq!(err_msg("[1].pop(1, 2)"), "pop() expects 0 or 1 argument(s), got 2");
    assert_eq!(err_msg("[1].get()"), "get() expects 1 argument(s), got 0");
    assert_eq!(err_msg("[1].append()"), "append() expects 1 argument(s), got 0");
    assert_eq!(err_msg("[1].length(1)"), "length() expects 0 argument(s), got 1");
    assert_eq!(err_msg("m = {}\nm.get()"), "get() expects 1 or 2 argument(s), got 0");
    assert_eq!(err_msg("m = {}\nm.pop(\"a\", 1, 2)"), "pop() expects 1 or 2 argument(s), got 3");
    assert_eq!(err_msg("\"x\".upper(1)"), "upper() expects 0 argument(s), got 1");
    assert_eq!(err_msg("\"a b\".split(\"x\", \"y\")"), "split() expects 0 or 1 argument(s), got 2");
}


#[test]
fn list_method_semantics_edges() {
    assert_eq!(err_msg("[].pop()"), "pop from empty list");
    assert_eq!(err_msg("[].pop(0)"), "index out of bounds: 0 (length 0)");
    assert_eq!(
        val("xs = [1, 2]\nxs.insert(-99, 0)\nxs.insert(99, 3)\nxs"),
        list(vec![num(0.0), num(1.0), num(2.0), num(3.0)])
    );
    assert_eq!(err_msg("xs = [1]\nxs.insert(\"a\", 1)"), "insert index must be an integer, got string");
    assert_eq!(err_msg("[1].extend(\"x\")"), "extend() expects a list, got string");
    assert_eq!(err_msg("xs = [1]\nxs.remove(9)"), "remove: value not in list: 9");
    assert_eq!(err_msg("xs = [1]\nxs.index(9)"), "index: value not in list: 9");
    assert_eq!(err_msg("[1].get(5)"), "index out of bounds: 5 (length 1)");
    assert_eq!(
        val("xs = [1]\nxs.extend(xs)\nxs"),
        list(vec![num(1.0), num(1.0)])
    );
    assert_eq!(
        val("xs = [1, 2, 3]\nr = xs.pop();\n[r, xs]"),
        list(vec![num(3.0), list(vec![num(1.0), num(2.0)])])
    );
    assert_eq!(val("xs = [1, 2]\nxs.clear()\nxs"), list(vec![]));
    assert_eq!(val("xs = []\nxs.append(1) == none"), Value::Bool(true));
}


#[test]
fn map_method_semantics_and_nan_keys() {
    assert_eq!(
        val("m = {\"a\": 1};\n[m.get(\"x\"), m.get(\"x\", 7), m.get(\"a\"), m.contains(\"a\"), m.has(\"x\")]"),
        list(vec![Value::None, num(7.0), num(1.0), Value::Bool(true), Value::Bool(false)])
    );
    assert_eq!(
        val("m = {\"a\": 1, \"b\": 2, \"c\": 3}\nm.pop(\"b\")\nm.keys()"),
        list(vec![s("a"), s("c")])
    );
    assert_eq!(err_msg("m = {\"a\": 1}\nm.pop(\"x\")"), "key not found: \"x\"");
    assert_eq!(val("m = {\"a\": 1}\nm.pop(\"x\", 9)"), num(9.0));
    assert_eq!(
        eval_repr("m = {\"a\": 1, \"b\": 2}\nm.set(\"a\", 9)\nm.set(\"c\", 3)\nm.items()"),
        "[Pair { first: \"a\", second: 9 }, Pair { first: \"b\", second: 2 }, Pair { first: \"c\", second: 3 }]"
    );
    assert_eq!(val("m = {\"a\": 1}\nm.values()"), list(vec![num(1.0)]));
    assert_eq!(err_msg("m = {}\nm.get(float(\"NaN\"))"), "cannot use NaN as a map key");
    assert_eq!(err_msg("m = {}\nm.pop(float(\"NaN\"), 1)"), "cannot use NaN as a map key");
    assert_eq!(err_msg("m = {}\nm.set(float(\"NaN\"), 1)"), "cannot use NaN as a map key");
    assert_eq!(err_msg("m = {}\nm.contains([float(\"NaN\")])"), "cannot use NaN as a map key");
}


#[test]
fn large_map_indexed_operations_end_to_end() {
    // Index get/contains (`in`, contains/has methods) at 256
    // entries; float 255.0 is a distinct runtime key and stays absent.
    assert_eq!(
        val("m = {}\nfor i in range(256) { m[i] = i * 2 }\ns = 0\nfor i in range(256) { s += m[i] }\n[s, m[255], 255 in m, 999 in m, m.contains(128), m.has(999), 255.0 in m]"),
        list(vec![
            num(65280.0),
            num(510.0),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(true),
            Value::Bool(false),
            Value::Bool(false),
        ])
    );
    assert!(err_msg("m = {}\nfor i in range(256) { m[i] = i * 2 }\nm[255.0]").contains("key not found"));
    // Index set (existing keeps position, new appends), pop and
    // remove return the value, pop default covers a miss, and
    // survivors keep their order.
    assert_eq!(
        val("m = {}\nfor i in range(64) { m[i] = i }\nm[63] = 630\nm[64] = 64\na = m.pop(0)\nb = m.remove(64)\nc = m.pop(999, 7)\n[a, b, c, length(m), m[1], m.keys()[0], m.keys()[62]]"),
        list(vec![num(0.0), num(64.0), num(7.0), num(63.0), num(1.0), num(1.0), num(63.0)])
    );
    // Dot get/set at scale (128 literal string keys): existing
    // dot-set keeps length, new dot-set appends in order.
    let mut src = String::from("m = {");
    for i in 0..128 {
        if i > 0 {
            src.push_str(", ");
        }
        src.push_str(&format!("\"k{i}\": {i}"));
    }
    src.push_str("}\nfirst = [m.k0, m.k127, \"k64\" in m]\nm.k127 = 999\nm.newkey = 5\n[first, m.k127, m.newkey, length(m), m.keys()[128]]");
    assert_eq!(
        val(&src),
        list(vec![
            list(vec![num(0.0), num(127.0), Value::Bool(true)]),
            num(999.0),
            num(5.0),
            num(129.0),
            s("newkey"),
        ])
    );
    // Nested place descent through a large inner map resolves
    // the indexed segment before COW.
    assert_eq!(
        val("inner = {}\nfor i in range(64) { inner[i] = i }\nm = {\"inner\": inner}\nm.inner[63] = 630\n[m.inner[63], m.inner[0], length(m.inner)]"),
        list(vec![num(630.0), num(0.0), num(64.0)])
    );
    // COW alias isolation at scale: mutating the alias (set,
    // append, pop) never disturbs the base.
    assert_eq!(
        val("base = {}\nfor i in range(128) { base[i] = i }\nalias = base\nalias[127] = 999\nalias[1000] = 1\nalias.pop(0)\n[base[127], length(base), 1000 in base, base[0], alias[127], length(alias)]"),
        list(vec![num(127.0), num(128.0), Value::Bool(false), num(0.0), num(999.0), num(128.0)])
    );
    // clear() then recreate on the same binding.
    assert_eq!(
        val("m = {}\nfor i in range(64) { m[i] = i }\nm.clear()\nm[\"fresh\"] = 1\n[m[\"fresh\"], length(m)]"),
        list(vec![num(1.0), num(1.0)])
    );
    // Exact diagnostics are unchanged at scale.
    assert_eq!(
        err_msg("m = {}\nfor i in range(64) { m[i] = i }\nm[float(\"NaN\")]"),
        "cannot use NaN as a map key"
    );
    assert_eq!(
        err_msg("m = {}\nfor i in range(64) { m[i] = i }\nm.nope"),
        "key not found: \"nope\""
    );
    assert_eq!(
        err_msg("m = {}\nfor i in range(64) { m[i] = i }\nm.pop(999)"),
        "key not found: 999"
    );
}


#[test]
fn string_method_semantics_and_errors() {
    assert_eq!(
        val(r#"
            s = "  Hello World  ";
            [s.strip(), s.trim(), s.lstrip(), s.rstrip(), s.upper(), s.lower(), s.length()]
        "#),
        list(vec![
            s("Hello World"), s("Hello World"), s("Hello World  "), s("  Hello World"),
            s("  HELLO WORLD  "), s("  hello world  "), num(15.0),
        ])
    );
    assert_eq!(val("\"a  b c\".split()"), list(vec![s("a"), s("b"), s("c")]));
    assert_eq!(val("\"a,,b\".split(\",\")"), list(vec![s("a"), s(""), s("b")]));
    assert_eq!(val("\"-\".join([1, true, none])"), s("1-true-none"));
    assert_eq!(val("\"aaa\".replace(\"a\", \"b\")"), s("bbb"));
    assert_eq!(val("\"ab\".replace(\"\", \"-\")"), s("-a-b-"));
    assert_eq!(
        val("[\"hello\".contains(\"ell\"), \"hello\".starts_with(\"he\"), \"hello\".ends_with(\"lo\"), \"hello\".find(\"l\"), \"hello\".find(\"z\")]"),
        list(vec![Value::Bool(true), Value::Bool(true), Value::Bool(true), num(2.0), num(-1.0)])
    );
    assert_eq!(err_msg("\"x\".split(1)"), "split() separator must be a string, got int");
    assert_eq!(err_msg("\"x\".split(\"\")"), "split() separator must not be empty");
    assert_eq!(err_msg("\"x\".join(\"ab\")"), "join() expects a list, got string");
    assert_eq!(err_msg("\"x\".replace(1, \"y\")"), "replace() first argument must be a string, got int");
    assert_eq!(err_msg("\"x\".replace(\"y\", 1)"), "replace() second argument must be a string, got int");
    assert_eq!(err_msg("\"x\".contains(1)"), "contains() argument must be a string, got int");
    assert_eq!(err_msg("\"x\".starts_with(1)"), "starts_with() argument must be a string, got int");
    assert_eq!(err_msg("\"x\".ends_with(1)"), "ends_with() argument must be a string, got int");
    assert_eq!(err_msg("\"x\".find(1)"), "find() argument must be a string, got int");
}


#[test]
fn sort_on_builtin_only_root_is_undefined_variable() {
    assert_eq!(err_msg("print.sort()"), "undefined variable 'print'");
    assert_eq!(err_msg("nope.sort()"), "undefined variable 'nope'");
    assert_eq!(err_msg("print.pop()"), "undefined variable 'print'");
    assert_eq!(err_msg("print.clear()"), "undefined variable 'print'");
}


#[test]
fn mutating_method_receiver_uses_attribute_read_semantics() {
    assert_eq!(err_msg("xs = [1]\nxs.foo.append(1)"), "list has no attribute 'foo' (methods must be called)");
    assert_eq!(err_msg("xs = [1]\nxs.foo.pop()"), "list has no attribute 'foo' (methods must be called)");
    assert_eq!(err_msg("m = {\"xs\": [1]}\nm.xs.foo.append(1)"), "list has no attribute 'foo' (methods must be called)");
    assert_eq!(err_msg("s = \"abc\"\ns[0].append(1)"), "string has no method 'append'");
    assert_eq!(err_msg("m = {}\nm.foo.append(1)"), "key not found: \"foo\"");
    assert_eq!(err_msg("n = 5\nn[0].append(1)"), "cannot index 5 (type int)");
    assert_eq!(
        val("m = {\"xs\": [1]}\nm.xs.append(2)\nm"),
        map_of(vec![(s("xs"), list(vec![num(1.0), num(2.0)]))])
    );
}


#[test]
fn parenthesized_receiver_is_a_temporary() {
    assert_eq!(
        val("xs = [1]\nr = (xs).append(2)\n[r, xs]"),
        list(vec![Value::None, list(vec![num(1.0)])])
    );
    assert_eq!(
        val("xs = [[1]]\n(xs[0]).append(2)\nxs"),
        list(vec![list(vec![num(1.0)])])
    );
    assert_eq!(val("xs = [10, 20]\n(xs).length()"), num(2.0));
    assert_eq!(
        val("xs = [1, 2]\nr = (xs).pop()\n[r, xs]"),
        list(vec![num(2.0), list(vec![num(1.0), num(2.0)])])
    );
    assert_eq!(
        val("xs = [2, 1]\n(xs).sort()\nxs"),
        list(vec![num(2.0), num(1.0)])
    );
    assert_eq!(val("m = {\"f\": (x) => x + 1}\n(m.f)(41)"), num(42.0));
    assert_eq!(val("function f(x) { return x + 1 }\n(f)(41)"), num(42.0));
    assert!(err_msg("xs = [1]\n(xs) = [9]").contains("invalid assignment target"));
}


#[test]
fn bytes_methods_use_place_dispatch() {
    // Local/global places mutate in place with COW alias isolation.
    assert_eq!(
        val(r#"b = b"hi"
c = b
b.append(33)
[b, c]"#),
        list(vec![Value::bytes(vec![104, 105, 33]), Value::bytes(vec![104, 105])])
    );
    assert_eq!(
        val(r#"m = {"b": b"a"}
m.b.extend(b"bc")
m"#),
        map_of(vec![(s("b"), Value::bytes(vec![97, 98, 99]))])
    );
    assert_eq!(
        val("g = b\"ab\"\nfunction f() { g.reverse() }\nf()\ng"),
        Value::bytes(vec![98, 97])
    );
    // Read-only bytes methods work on captured bindings; copy() works.
    assert_eq!(
        val(r#"function make() {
            b = b"hi"
            return () => [b.length(), b.get(0), b.hex(), b.copy()]
        }
        make()()"#),
        list(vec![num(2.0), num(104.0), s("6869"), Value::bytes(vec![104, 105])])
    );
    assert_eq!(val(r#"b"hi".copy()"#), Value::bytes(vec![104, 105]));
    // Captured bytes mutating methods are rejected.
    assert_eq!(
        err_msg(r#"function make() { b = b"hi"; return () => b.append(33) }
make()()"#),
        "cannot mutate captured binding 'b' (captured by value; use a cell)"
    );
    // Temporary and parenthesized receivers discard mutation, keep returns.
    assert_eq!(val(r#"b"hi".pop()"#), num(105.0));
    assert_eq!(
        val(r#"b = b"hi"
r = (b).append(33)
[r, b]"#),
        list(vec![Value::None, Value::bytes(vec![104, 105])])
    );
    assert_eq!(
        val(r#"b = b"hi"
r = (b).pop()
[r, b]"#),
        list(vec![num(105.0), Value::bytes(vec![104, 105])])
    );
    // Unknown-method and builtin-only-root errors for bytes names.
    assert_eq!(err_msg(r#"b"hi".foo()"#), "bytes has no method 'foo'");
    assert_eq!(err_msg("print.reverse()"), "undefined variable 'print'");
    assert_eq!(err_msg("b = b\"hi\"\nb[0].append(33)"), "int has no method 'append'");
    // sort() with bytes keys (items themselves and via a key function).
    assert_eq!(
        val("xs = [b\"b\", b\"a\"]\nxs.sort()\nxs"),
        list(vec![Value::bytes(vec![97]), Value::bytes(vec![98])])
    );
    assert_eq!(
        val(r#"function key(x) { if x == 1 { return b"b" } return b"a" }
xs = [1, 2]
xs.sort(key)
xs"#),
        list(vec![num(2.0), num(1.0)])
    );
}


#[test]
fn method_keyword_arguments_are_rejected_before_arity() {
    assert_eq!(err_msg("xs = []\nxs.append(x=1)"), "append() does not accept keyword arguments");
    assert_eq!(err_msg("[1].copy(x=1)"), "copy() does not accept keyword arguments");
    assert_eq!(err_msg("xs = [2, 1]\nxs.sort(1, key=2)"), "sort() does not accept keyword arguments");
    assert_eq!(err_msg("[10, 20].get(index=0)"), "get() does not accept keyword arguments");
    assert_eq!(err_msg("m = {}\nm.get(key=\"a\")"), "get() does not accept keyword arguments");
    assert_eq!(err_msg(r#"b = b"hi"
b.get(index=0)"#), "get() does not accept keyword arguments");
    assert_eq!(err_msg("\"x\".upper(y=1)"), "upper() does not accept keyword arguments");
    assert_eq!(err_msg("xs = [1]\n(xs).append(x=2)"), "append() does not accept keyword arguments");
    assert_eq!(err_msg("xs = [2, 1]\n(xs).sort(key=1)"), "sort() does not accept keyword arguments");
    assert_eq!(err_msg("print(x=1)"), "print() does not accept keyword arguments");
    assert_eq!(err_msg("length(x=[1])"), "length() does not accept keyword arguments");
    // Keyword rejection carries kind "arity" and is catchable.
    assert_eq!(
        val(r#"r = "none"
try { xs = []
xs.append(x=1) } catch e { r = [e.kind, e.message] }
r"#),
        list(vec![s("arity"), s("append() does not accept keyword arguments")])
    );
    // Keyword values evaluate (in source order) before the receiver.
    assert_eq!(
        val(r#"log = []
function mark(v) { log.append(v); return v }
function getlist() { log.append("recv"); return [1] }
r = "none"
try { getlist().append(x=mark(1)) } catch e { r = e.message }
[r, log]"#),
        list(vec![s("append() does not accept keyword arguments"), list(vec![num(1.0), s("recv")])])
    );
    // User-function keyword arguments and defaults still work.
    assert_eq!(
        val("function f(a, b=2) { return [a, b] }\n[f(1, b=5), f(a=9), f(3)]"),
        list(vec![list(vec![num(1.0), num(5.0)]), list(vec![num(9.0), num(2.0)]), list(vec![num(3.0), num(2.0)])])
    );
}
