#![forbid(unsafe_code)]

//! Regression tests for issue #184: immutable module imports and frozen
//! module exports resolve through dense slots / statically linked targets
//! while preserving exact fallback diagnostics, module reset/REPL
//! invalidation, native-module exports, first-class module values, and
//! transfer snapshot slot layouts.

use levitas_core::host::{Arity, HostContext, NativeModule, NativeResult};
use levitas_core::Value;
use levitas_executor::{FreshInterpreterTransfer, Interpreter};
use levitas_syntax::{lexer, parser};

pub mod common;
use common::TempProject;

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = lexer::lex(src).expect("lex");
    parser::parse(tokens).expect("parse")
}

fn eval(interp: &mut Interpreter, src: &str) -> Value {
    interp
        .run_repl(&parse(src))
        .expect("script should run")
        .expect("expected trailing value")
}

fn run_ok(interp: &mut Interpreter, src: &str) {
    interp.run_repl(&parse(src)).expect("script should run");
}

fn entry_result(name: &str, files: &[(&str, &str)]) -> (TempProject, Interpreter, Value) {
    let project = TempProject::new(name);
    for (rel, contents) in files {
        project.write(rel, contents);
    }
    let mut interp = Interpreter::new();
    interp.run_entry_file(&project.entry()).expect("entry should run");
    let value = eval(&mut interp, "result");
    (project, interp, value)
}

fn entry_error(name: &str, files: &[(&str, &str)]) -> (TempProject, levitas_core::RuntimeError) {
    let project = TempProject::new(name);
    for (rel, contents) in files {
        project.write(rel, contents);
    }
    let mut interp = Interpreter::new();
    let err = interp.run_entry_file(&project.entry()).expect_err("entry should fail");
    (project, err)
}

fn mul3_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    Ok(Value::int(args[0].as_i64()? * 3))
}

fn native_calc_module() -> NativeModule {
    NativeModule::new("myapp.calc")
        .constant("factor", Value::int(7))
        .function("mul3", Arity::Exact(1), mul3_fn)
}

#[test]
fn namespace_attrs_chains_and_calls_use_dense_slots_with_exact_values() {
    let (_project, mut interp, value) = entry_result(
        "slots-attrs",
        &[
            (
                "a.lv",
                "factor = 3\nrecord Pair { left, right }\nitems = [1, 2]\npair = Pair { left: 4, right: 5 }\nfunction triple(x) { return x * factor }\nfunction named(first, add = 10) { return first + add }\nfunction mutate_items(v) { items.append(v) return items }\n",
            ),
            (
                "pkg/ops.lv",
                "from a import factor, triple\nvalue = factor + triple(2)\n",
            ),
            (
                "main.lv",
                "import a\nimport a as alias\nimport pkg.ops\nfrom a import factor, triple\nfound = 0\nfor i in range(5) { found += factor + triple(i) }\nfunction use_all(n) { return [a.factor, alias.triple(n), factor, triple(n), a.pair.left, a.pair.right, a.items[1], ops.value] }\nresult = [a.factor, alias.factor, factor, a.triple(4), triple(4), a.named(1), a.named(1, add = 5), a.pair.left, a.pair.right, a.items[0], ops.value, found, use_all(2)]\n",
            ),
        ],
    );
    assert_eq!(
        value.repr(),
        "[3, 3, 3, 12, 12, 11, 6, 4, 5, 1, 9, 45, [3, 6, 3, 6, 4, 5, 2, 9]]"
    );

    // Mutation through a namespace export is still read-only.
    let err = eval_error(&mut interp, "a.pair.left = 9").expect("module read-only error");
    assert_eq!(err.kind(), "immutable");
    assert!(err.msg().contains("module 'a' is read-only"), "{}", err.msg());

    // Frozen export snapshot stays distinct from later module state.
    assert_eq!(
        eval(&mut interp, "a.mutate_items(3)").repr(),
        "[1, 2, 3]"
    );
    assert_eq!(eval(&mut interp, "[a.items, a.items == [1, 2]]").repr(), "[[1, 2], true]");
}

fn eval_error(interp: &mut Interpreter, src: &str) -> Option<levitas_core::RuntimeError> {
    interp.run_repl(&parse(src)).err()
}

#[test]
fn destructuring_global_rhs_and_value_sources_use_import_slots() {
    let (_project, mut interp, value) = entry_result(
        "slots-values",
        &[
            ("a.lv", "x = 11\nfunction bump(v) { return v + x }\n"),
            (
                "main.lv",
                "import a\nfrom a import x, bump\ng = 0\ng += x\ntop = x * 2\nfunction local() { s = x\ns += x\nreturn s + bump(s) }\nresult = [g, top, local()]\n",
            ),
        ],
    );
    assert_eq!(value.repr(), "[11, 22, 55]");
    assert_eq!(eval(&mut interp, "g += x\ng").repr(), "22");
    assert_eq!(eval(&mut interp, "bump(g)").repr(), "33");
}

#[test]
fn first_class_module_values_and_dynamic_attribute_paths_fallback_exactly() {
    let (_project, mut interp, value) = entry_result(
        "slots-dynamic",
        &[
            ("a.lv", "x = 2\nfunction getx() { return x }\n"),
            (
                "main.lv",
                "import a\nfunction identity(m) { return m }\nm = identity(a)\ncopy = a.copy()\nresult = [m.x, m.getx(), m == a, copy == a, copy.x]\n",
            ),
        ],
    );
    assert_eq!(value.repr(), "[2, 2, true, true, 2]");
    let err = eval_error(&mut interp, "m.missing").expect("missing dynamic export");
    assert_eq!(err.kind(), "key");
    assert_eq!(err.msg(), "module 'a' has no exported name 'missing'");
    let err = eval_error(&mut interp, "m._secret").expect("private dynamic export");
    assert_eq!(err.kind(), "value");
    assert_eq!(err.msg(), "name '_secret' in module 'a' is private");
}

#[test]
fn missing_private_and_method_call_diagnostics_keep_kind_message_and_line() {
    let (_p, err) = entry_error(
        "slots-missing-attr",
        &[("a.lv", "x = 1\n"), ("main.lv", "import a\nresult = a.missing\n")],
    );
    assert_eq!((err.kind(), err.msg(), err.line()), ("key", "module 'a' has no exported name 'missing'", 2));

    let (_p, err) = entry_error(
        "slots-private-attr",
        &[("a.lv", "_secret = 1\nx = 2\n"), ("main.lv", "import a\nresult = a._secret\n")],
    );
    assert_eq!((err.kind(), err.msg(), err.line()), ("value", "name '_secret' in module 'a' is private", 2));

    let (_p, err) = entry_error(
        "slots-missing-call",
        &[("a.lv", "x = 1\n"), ("main.lv", "import a\nresult = a.missing()\n")],
    );
    assert_eq!(
        (err.kind(), err.msg(), err.line()),
        (
            "key",
            "module 'a' has no exported name 'missing': module has no method 'missing'",
            2
        )
    );

    let (_p, err) = entry_error(
        "slots-private-call",
        &[("a.lv", "_secret = 1\nx = 2\n"), ("main.lv", "import a\nresult = a._secret()\n")],
    );
    assert_eq!(
        (err.kind(), err.msg(), err.line()),
        ("value", "name '_secret' in module 'a' is private", 2)
    );

    let (_p, err) = entry_error(
        "slots-from-missing",
        &[("a.lv", "x = 1\n"), ("main.lv", "from a import nope\nresult = 1\n")],
    );
    assert_eq!((err.kind(), err.msg()), ("key", "module 'a' has no exported name 'nope'"));

    let (_p, err) = entry_error(
        "slots-from-private",
        &[("a.lv", "_secret = 1\nx = 2\n"), ("main.lv", "from a import _secret\nresult = 1\n")],
    );
    assert_eq!((err.kind(), err.msg()), ("value", "name '_secret' in module 'a' is private"));

    let (_p, err) = entry_error(
        "slots-chain-missing",
        &[("a.lv", "x = 1\n"), ("main.lv", "import a\nresult = a.x.nope\n")],
    );
    assert_eq!(err.line(), 2, "{}", err);
}

#[test]
fn native_module_imports_and_exports_use_dense_slots() {
    let project = TempProject::new("slots-native");
    project.write(
        "main.lv",
        "import myapp.calc\nfrom myapp.calc import factor, mul3\nfunction run() { return calc.factor + factor + calc.mul3(2) + mul3(3) }\nresult = [run(), calc.mul3(4), mul3(5)]\n",
    );
    let mut interp = Interpreter::new();
    interp.register_native_module(native_calc_module()).expect("register native");
    interp.run_entry_file(&project.entry()).expect("entry should run");
    assert_eq!(eval(&mut interp, "result").repr(), "[29, 12, 15]");
    let err = eval_error(&mut interp, "calc.nope").expect("native missing export");
    assert_eq!(err.kind(), "key");
    assert!(err.msg().contains("module 'myapp.calc' has no exported name 'nope'"), "{}", err.msg());
}

#[test]
fn repl_repeated_inputs_keep_import_slots_stable_and_duplicate_checks_exact() {
    let project = TempProject::new("slots-repl");
    project.write("util.lv", "factor = 3\nfunction triple(x) { return x * factor }\n");
    let mut interp = Interpreter::new();
    interp.set_project_root(project.dir.clone());

    run_ok(&mut interp, "import util\nfunction old() { return util.factor }");
    run_ok(&mut interp, "from util import factor, triple");
    assert_eq!(
        eval(
            &mut interp,
            "s = 0\nfor i in range(4) { s += old() + factor + util.factor + triple(i) }\ns\n"
        )
        .repr(),
        "54"
    );
    assert_eq!(eval(&mut interp, "old() + factor + util.triple(2)").repr(), "12");

    let err = eval_error(&mut interp, "import util").expect("duplicate import");
    assert_eq!(err.kind(), "value");
    assert_eq!(err.msg(), "duplicate import binding 'util'");
    assert_eq!(eval(&mut interp, "util.factor + factor").repr(), "6");

    // A failing snippet does not invalidate already-bound import slots.
    let err = eval_error(&mut interp, "bad = missing_name + 1").expect("failing snippet");
    assert_eq!(err.kind(), "undefined");
    assert_eq!(eval(&mut interp, "util.factor + factor + old()").repr(), "9");

    // Repeating a definition in a later REPL input remains independent.
    run_ok(&mut interp, "function old2() { return util.triple(5) + factor }");
    assert_eq!(eval(&mut interp, "old2()").repr(), "18");
}

#[test]
fn entry_module_reset_clears_old_imports_and_rebinds_new_slots() {
    let p1 = TempProject::new("slots-reset-one");
    p1.write("util.lv", "factor = 3\n");
    p1.write("main.lv", "import util\nresult = util.factor\n");
    let mut interp = Interpreter::new();
    interp.run_entry_file(&p1.entry()).expect("first entry");
    assert_eq!(eval(&mut interp, "result").repr(), "3");

    let p2 = TempProject::new("slots-reset-two");
    p2.write("util.lv", "factor = 9\n");
    p2.write("main.lv", "import util\nfrom util import factor\nresult = util.factor + factor\n");
    interp.run_entry_file(&p2.entry()).expect("second entry");
    assert_eq!(eval(&mut interp, "result").repr(), "18");

    let p3 = TempProject::new("slots-reset-three");
    p3.write("main.lv", "result = util.factor\n");
    let err = interp.run_entry_file(&p3.entry()).expect_err("old import must be cleared");
    assert_eq!(err.kind(), "undefined");
    assert!(err.msg().contains("undefined variable 'util'"), "{}", err.msg());
}

#[test]
fn stale_compiled_import_and_export_slots_validate_after_module_reset() {
    let p1 = TempProject::new("slots-stale-one");
    p1.write("util.lv", "factor = 3\n");
    p1.write(
        "main.lv",
        "from util import factor\nfunction old_read() { return factor + 1 }\nfunction old_attr() { return util.factor }\nimport util\nresult = [old_read(), old_attr()]\n",
    );
    let mut interp = Interpreter::new();
    interp.run_entry_file(&p1.entry()).expect("first entry");
    assert_eq!(eval(&mut interp, "result").repr(), "[4, 3]");
    let old_read = interp.get_global("old_read").expect("old_read global");
    let old_attr = interp.get_global("old_attr").expect("old_attr global");
    assert_eq!(interp.call_function(&old_read, &[]).expect("old read"), Value::int(4));
    assert_eq!(interp.call_function(&old_attr, &[]).expect("old attr"), Value::int(3));

    // Reset the root module and reuse import slot 0 for a different binding;
    // the stale compiled proto must not read the new binding.
    let p2 = TempProject::new("slots-stale-two");
    p2.write("util2.lv", "other = 99\n");
    p2.write("main.lv", "import util2 as util\nresult = util.other\n");
    interp.run_entry_file(&p2.entry()).expect("second entry");
    assert_eq!(eval(&mut interp, "result").repr(), "99");

    let err = interp.call_function(&old_read, &[]).expect_err("stale import slot must not read 'other'");
    assert_eq!((err.kind(), err.message()), ("undefined", "undefined variable 'factor'"));

    // The old namespace proto re-resolves the rebound 'util' binding by
    // name, then validates its stale export slot against the new module's
    // export names, producing the standard missing-export diagnostic.
    let err = interp.call_function(&old_attr, &[]).expect_err("stale export slot must not hit unrelated export");
    assert_eq!(
        (err.kind(), err.message()),
        ("key", "module 'util2' has no exported name 'factor'")
    );
}

#[test]
fn stale_namespace_export_slot_validates_against_rebound_module() {
    let p1 = TempProject::new("slots-stale-export-one");
    p1.write("util.lv", "factor = 3\n");
    p1.write(
        "main.lv",
        "import util\nfunction old_attr() { return util.factor }\nresult = old_attr()\n",
    );
    let mut interp = Interpreter::new();
    interp.run_entry_file(&p1.entry()).expect("first entry");
    let old_attr = interp.get_global("old_attr").expect("old_attr global");
    assert_eq!(interp.call_function(&old_attr, &[]).expect("old attr"), Value::int(3));

    // Rebind the same namespace alias in the reset root to a different
    // module whose export slot 0 is a different name.
    let p2 = TempProject::new("slots-stale-export-two");
    p2.write("other.lv", "different = 7\n");
    p2.write("main.lv", "import other as util\nresult = util.different\n");
    interp.run_entry_file(&p2.entry()).expect("second entry");
    assert_eq!(eval(&mut interp, "result").repr(), "7");
    let err = interp.call_function(&old_attr, &[]).expect_err("stale export slot must not hit 'different'");
    assert_eq!(
        (err.kind(), err.message()),
        ("key", "module 'other' has no exported name 'factor'")
    );
}

#[test]
fn transfer_preserves_dense_import_and_export_slot_layouts() {
    let project = TempProject::new("slots-transfer");
    project.write(
        "a.lv",
        "x = 5\nfunction f(n) { return n + x }\n",
    );
    project.write(
        "b.lv",
        "import a as zeta\nfrom a import x, f\nfunction total(n) { return zeta.x + zeta.f(n) + x + f(n) }\nfunction attr() { return zeta.x + zeta.f(10) }\nfunction missing() { return zeta.nope }\n",
    );
    project.write(
        "main.lv",
        "import b\nresult = [b.total(2), b.attr()]\n",
    );
    let mut source = Interpreter::new();
    source.run_entry_file(&project.entry()).expect("source entry");
    assert_eq!(eval(&mut source, "result").repr(), "[24, 20]");

    let b_ns = source.load_module_by_name("b").expect("b namespace");
    let total = source.module_export(&b_ns, "total").expect("total");
    let attr = source.module_export(&b_ns, "attr").expect("attr");
    let missing = source.module_export(&b_ns, "missing").expect("missing");
    let mut fresh: FreshInterpreterTransfer = source
        .transfer_call_to_fresh_interpreter(&total, &[Value::int(2)], |_| {})
        .expect("transfer total");
    let callable = fresh.callable().clone();
    let result = fresh
        .interpreter()
        .call_function(&callable, &[Value::int(2)])
        .expect("call transferred total");
    assert_eq!(result, Value::int(24));

    let mut fresh_attr = source
        .transfer_call_to_fresh_interpreter(&attr, &[], |_| {})
        .expect("transfer attr");
    let attr_callable = fresh_attr.callable().clone();
    assert_eq!(
        fresh_attr
            .interpreter()
            .call_function(&attr_callable, &[])
            .expect("call attr"),
        Value::int(20)
    );

    let mut fresh_missing = source
        .transfer_call_to_fresh_interpreter(&missing, &[], |_| {})
        .expect("transfer missing");
    let missing_callable = fresh_missing.callable().clone();
    let err = fresh_missing
        .interpreter()
        .call_function(&missing_callable, &[])
        .expect_err("missing export in destination");
    assert!(err.message().contains("module 'a' has no exported name 'nope'"), "{}", err.message());
}
