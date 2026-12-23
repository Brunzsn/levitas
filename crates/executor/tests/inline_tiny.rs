#![forbid(unsafe_code)]

//! Regression tests for tiny single-assignment function inlining (#180):
//! structural inlining/fallback checks, semantic equivalence across
//! arithmetic/locals/conditionals/match patterns, argument evaluation and
//! exact diagnostics, reassignment/REPL/async/recursion/closure fallbacks,
//! COW parameter isolation, drop timing, cancellation safepoints, and
//! entry-module (non-dynamic) execution.

use levitas_analysis::bindings::collect_bindings;
use levitas_core::host::{HostContext, HostType, NativeModule, NativeResult};
use levitas_core::{RuntimeError, Value};
use levitas_executor::vm::bytecode::{
    Proto, OP_CALL, OP_CALL_STATIC, OP_CLEAR_INLINE_TEMPS, OP_CONSTRUCT, OP_INLINE_GUARD_GLOBAL,
    OP_MAKE_LIST_SRC, OP_MAKE_MAP_SRC, OP_MOVE_REG,
};
use levitas_executor::vm::compiler::{compile_program, ModuleContext, RootOptions};
use levitas_executor::vm::disasm::disassemble_protos;
use levitas_executor::Interpreter;
use levitas_syntax::ast::{Stmt, StmtKind};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

pub mod common;
use common::{serial_lock, TempProject};

fn parse(src: &str) -> Vec<levitas_syntax::ast::Stmt> {
    let tokens = levitas_syntax::lexer::lex(src).expect("lex");
    levitas_syntax::parser::parse(tokens).expect("parse")
}

fn entry_interp() -> Interpreter {
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    vm
}

fn entry_value(src: &str) -> Value {
    let mut vm = entry_interp();
    let stmts = parse(src);
    vm.run_parsed_source(&stmts, "inline-tiny-entry").expect("entry should run");
    vm.get_global("result").expect("result global")
}

fn entry_error(src: &str) -> RuntimeError {
    let mut vm = entry_interp();
    let stmts = parse(src);
    vm.run_parsed_source(&stmts, "inline-tiny-entry").expect_err("entry should fail")
}

fn entry_project_value(name: &str, files: &[(&str, &str)]) -> Value {
    let project = TempProject::new(name);
    for (rel, contents) in files {
        project.write(rel, contents);
    }
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    vm.run_entry_file(&project.entry()).expect("entry should run");
    let stmts = parse("result");
    vm.run_repl(&stmts).expect("read result").expect("result value")
}

fn collect_import_context(
    stmts: &[Stmt],
    imports: &mut HashSet<String>,
    import_slots: &mut HashMap<String, u16>,
    namespace_imports: &mut HashMap<String, usize>,
    module_export_slots: &mut HashMap<usize, HashMap<String, u16>>,
) {
    let mut next_slot: u16 = 0;
    let mut next_dep: usize = 1;
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Import { module, alias } => {
                let name = alias
                    .clone()
                    .or_else(|| module.last().cloned())
                    .expect("import name");
                imports.insert(name.clone());
                import_slots.insert(name.clone(), next_slot);
                next_slot += 1;
                namespace_imports.insert(name, next_dep);
                module_export_slots.entry(next_dep).or_default();
                next_dep += 1;
            }
            StmtKind::FromImport { items, .. } => {
                for (item, alias) in items {
                    let name = alias.clone().unwrap_or_else(|| item.clone());
                    imports.insert(name.clone());
                    import_slots.insert(name, next_slot);
                    next_slot += 1;
                }
            }
            _ => {}
        }
    }
}

fn compile_source_with_mutability(src: &str, mutable_globals: bool) -> Vec<Rc<Proto>> {
    let stmts = parse(src);
    let mut names: Vec<String> = collect_bindings(&stmts).into_iter().collect();
    names.sort();
    let globals: HashMap<String, u16> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i as u16))
        .collect();
    let mut imports = HashSet::new();
    let mut import_slots = HashMap::new();
    let mut namespace_imports = HashMap::new();
    let mut module_export_slots = HashMap::new();
    collect_import_context(
        &stmts,
        &mut imports,
        &mut import_slots,
        &mut namespace_imports,
        &mut module_export_slots,
    );
    let ctx = ModuleContext {
        globals,
        imports,
        import_slots,
        namespace_imports,
        module_export_slots,
        dynamic: false,
        mutable_globals,
    };
    compile_program(&stmts, &ctx, RootOptions::default(), 0).expect("compile")
}

fn compile_source(src: &str) -> Vec<Rc<Proto>> {
    compile_source_with_mutability(src, false)
}

fn compile_with_globals(src: &str, globals: &[(&str, u16)]) -> Vec<Rc<Proto>> {
    let stmts = parse(src);
    let ctx = ModuleContext {
        globals: globals.iter().map(|(n, s)| ((*n).to_string(), *s)).collect(),
        imports: HashSet::new(),
        dynamic: false,
        ..Default::default()
    };
    compile_program(&stmts, &ctx, RootOptions::default(), 0).expect("compile")
}

fn root_proto(protos: &[Rc<Proto>]) -> &Proto {
    protos[0].as_ref()
}

fn total_inline_ranges(protos: &[Rc<Proto>]) -> usize {
    protos.iter().map(|p| p.inline_ranges.len()).sum()
}

fn total_inline_guards(protos: &[Rc<Proto>]) -> usize {
    protos.iter().map(|p| p.inline_guards.len()).sum()
}

fn assert_source_inlines(src: &str) -> Vec<Rc<Proto>> {
    let protos = compile_source(src);
    assert!(
        total_inline_ranges(&protos) > 0,
        "expected at least one inlined call in source:\n{src}"
    );
    protos
}

fn proto_named<'a>(protos: &'a [std::rc::Rc<Proto>], name: &str) -> &'a Proto {
    protos
        .iter()
        .find(|p| p.name.as_deref() == Some(name))
        .map(|p| p.as_ref())
        .unwrap_or_else(|| panic!("missing proto {name}"))
}

/// Count compact opcode words in tiny test protos (no WIDE operands).
fn opcode_count(proto: &Proto, op: u8) -> usize {
    proto
        .code
        .iter()
        .filter(|w| (**w & 0xFF) as u8 == op)
        .count()
}

fn assert_inlined(proto: &Proto) {
    assert!(
        !proto.inline_ranges.is_empty(),
        "expected inline range metadata in {}",
        proto.name.as_deref().unwrap_or("<proto>")
    );
    assert_eq!(
        opcode_count(proto, OP_CALL) + opcode_count(proto, OP_CALL_STATIC),
        0,
        "expected no call opcodes in {}",
        proto.name.as_deref().unwrap_or("<proto>")
    );
    assert!(opcode_count(proto, OP_CLEAR_INLINE_TEMPS) > 0);
    assert!(opcode_count(proto, OP_MOVE_REG) > 0);
}

fn assert_has_inline_opcodes(proto: &Proto) {
    assert!(
        !proto.inline_ranges.is_empty()
            && opcode_count(proto, OP_CLEAR_INLINE_TEMPS) > 0
            && opcode_count(proto, OP_MOVE_REG) > 0,
        "expected inline markers in {}",
        proto.name.as_deref().unwrap_or("<proto>")
    );
}

fn assert_not_inlined(proto: &Proto) {
    assert!(
        proto.inline_ranges.is_empty(),
        "unexpected inline metadata in {}",
        proto.name.as_deref().unwrap_or("<proto>")
    );
    assert_eq!(
        opcode_count(proto, OP_CLEAR_INLINE_TEMPS),
        0,
        "unexpected inline cleanup in {}",
        proto.name.as_deref().unwrap_or("<proto>")
    );
    assert_eq!(opcode_count(proto, OP_MOVE_REG), 0);
    assert!(
        opcode_count(proto, OP_CALL) + opcode_count(proto, OP_CALL_STATIC) > 0,
        "expected a call opcode in {}",
        proto.name.as_deref().unwrap_or("<proto>")
    );
}

#[test]
fn tiny_single_assignment_function_is_inlined_at_direct_call() {
    let protos = compile_with_globals(
        "function inc(x) { return x + 1 }\nfunction run() { return inc(41) }\nresult = run()\n",
        &[("inc", 0), ("run", 1), ("result", 2)],
    );
    let run = proto_named(&protos, "run");
    assert_inlined(run);
    // The original callee proto still exists for function-value uses.
    let inc = proto_named(&protos, "inc");
    assert!(inc.is_function);
    assert_eq!(entry_value("function inc(x) { return x + 1 }\nfunction run() { return inc(41) }\nresult = run()\n"), Value::int(42));

    // Match-pattern helper with bound locals is inlined too.
    let protos = compile_with_globals(
        "enum Shape { Circle { radius }, Rect { width, height }, Empty }\nfunction area(shape) {\n  return match shape {\n    Shape.Circle { radius } => radius * radius * 3\n    Shape.Rect { width, height } => width * height\n    Shape.Empty => 0\n  }\n}\nfunction run(sh) { return area(sh) }\nresult = run(Shape.Empty)\n",
        &[("Shape", 0), ("area", 1), ("run", 2), ("result", 3)],
    );
    assert_inlined(proto_named(&protos, "run"));

    // A local function declaration is inlined after its declaration point.
    let protos = compile_with_globals(
        "function run() {\n  function inc(x) { return x + 1 }\n  return inc(41)\n}\nresult = run()\n",
        &[("run", 0), ("result", 1)],
    );
    assert_inlined(proto_named(&protos, "run"));
}

#[test]
fn unsafe_or_unproven_cases_fall_back_to_dynamic_calls() {
    let cases: &[(&str, &[(&str, u16)], &str)] = &[
        (
            "reassigned_binding",
            &[("f", 0), ("run", 1)],
            "function f(x) { return x + 1 }\nf = (x) => x + 9\nfunction run() { return f(1) }\n",
        ),
        (
            "default_parameter",
            &[("f", 0), ("run", 1)],
            "function f(a, b = 2) { return a + b }\nfunction run() { return f(1) }\n",
        ),
        (
            "async_callee",
            &[("f", 0), ("run", 1)],
            "async function f(x) { return x + 1 }\nfunction run() { return f(1) }\n",
        ),
        (
            "self_recursive",
            &[("fib", 0), ("run", 1)],
            "function fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) }\nfunction run() { return fib(6) }\n",
        ),
        (
            "mutual_recursion",
            &[("a", 0), ("b", 1), ("run", 2)],
            "function a(n) { if n == 0 { return 0 } return b(n - 1) }\nfunction b(n) { if n == 0 { return 1 } return a(n - 1) }\nfunction run() { return a(5) }\n",
        ),
        (
            "captured_binding",
            &[("outer", 0), ("run", 1)],
            "function outer() { k = 1\n function inner(x) { return x + k }\n return inner(1) }\nfunction run() { return outer() }\n",
        ),
        (
            "try_finally_body",
            &[("f", 0), ("run", 1)],
            "function f(x) { try { return x } finally { x = x + 1 } }\nfunction run() { return f(1) }\n",
        ),
        (
            "call_before_declaration",
            &[("run", 0), ("f", 1)],
            "function run() { return f(1) }\nfunction f(x) { return x + 1 }\n",
        ),
    ];
    for (name, globals, src) in cases {
        let protos = compile_with_globals(src, globals);
        let run = proto_named(&protos, "run");
        assert_not_inlined(run);
        let _ = name;
    }
    // Unsupported call-site shape: keyword or mismatched positional arity.
    let protos = compile_with_globals(
        "function f(a, b) { return a + b }\nfunction run() { return f(1, 2) }\nfunction kw() { return f(1, b=2) }\nfunction bad() { return f(1) }\n",
        &[("f", 0), ("run", 1), ("kw", 2), ("bad", 3)],
    );
    assert_inlined(proto_named(&protos, "run"));
    assert_not_inlined(proto_named(&protos, "kw"));
    assert_not_inlined(proto_named(&protos, "bad"));
}

#[test]
fn inlined_arithmetic_and_eval_a_match_original_results() {
    let src = r#"
function eval_a(i, j) {
  return 1.0 / ((i + j) * (i + j + 1) / 2 + i + 1)
}
function add4(a, b, c, d) {
  return a + b + c + d
}
function id(x) { return x }
function triple(x) { return x * 3 }
s = 0.0
for i in range(8) {
  for j in range(8) {
    s = s + eval_a(i, j)
  }
}
result = [s, add4(1, 2, 3, 4), id(7), triple(5)]
"#;
    let protos = assert_source_inlines(src);
    assert_inlined(root_proto(&protos));
    let v = entry_value(src);
    let expected_s = (0..8)
        .flat_map(|i| (0..8).map(move |j| (i, j)))
        .map(|(i, j)| {
            let i = i as f64;
            let j = j as f64;
            1.0 / ((i + j) * (i + j + 1.0) / 2.0 + i + 1.0)
        })
        .sum::<f64>();
    let Value::List(items) = v else { panic!("expected list") };
    let Value::Number(levitas_core::Number::Float(got_s)) = items[0] else {
        panic!("expected float sum, got {}", items[0].repr());
    };
    assert!((got_s - expected_s).abs() < 1e-12, "{got_s} vs {expected_s}");
    assert_eq!(items[1].repr(), "10");
    assert_eq!(items[2].repr(), "7");
    assert_eq!(items[3].repr(), "15");
}

#[test]
fn inlined_locals_conditionals_and_match_patterns_preserve_results() {
    let src = r#"
enum Shape { Circle { radius }, Rect { width, height }, Empty }
function area(shape) {
  return match shape {
    Shape.Circle { radius } => radius * radius * 3
    Shape.Rect { width, height } => width * height
    Shape.Empty => 0
  }
}
function clamp(x, lo, hi) {
  if x < lo { return lo }
  if x > hi { return hi }
  return x
}
function pair_sum(a, b) {
  t = a + b
  return t * 2
}
function swap(a, b) {
  t = a
  a = b
  b = t
  return [a, b]
}
shapes = [Shape.Circle { radius: 2 }, Shape.Rect { width: 3, height: 4 }, Shape.Empty]
areas = []
for sh in shapes { areas.append(area(sh)) }
x = 1
y = 2
r = swap(x, y)
result = [areas, clamp(5, 0, 3), clamp(-1, 0, 3), clamp(2, 0, 3), pair_sum(4, 6), r, x, y]
"#;
    let protos = assert_source_inlines(src);
    assert_inlined(root_proto(&protos));
    assert_eq!(
        entry_value(src).repr(),
        "[[12, 12, 0], 3, 0, 2, 20, [2, 1], 1, 2]"
    );
}

#[test]
fn argument_evaluation_order_and_exact_error_diagnostics_are_preserved() {
    let src = r#"
log = []
function mark(v) {
  log.append(v)
  return v
}
function first(a, b) {
  return a * 10 + b
}
result = first(mark(1), mark(2))
"#;
    let protos = assert_source_inlines(src);
    assert_inlined(root_proto(&protos));
    assert!(root_proto(&protos).inline_ranges.len() >= 3);
    let v = entry_value(&format!("{src}log_result = [result, log]\nresult = log_result\n"));
    assert_eq!(v.repr(), "[12, [1, 2]]");

    // Error inside the inlined body keeps the callee body line and message.
    let bad_div = "function bad(x) {\n  return x / 0\n}\nfunction run() {\n  return bad(1)\n}\nresult = run()\n";
    let protos = assert_source_inlines(bad_div);
    assert!(!proto_named(&protos, "run").inline_ranges.is_empty());
    let e = entry_error(bad_div);
    assert_eq!(e.kind(), "zero_division");
    assert_eq!(e.msg(), "division by zero");
    assert_eq!(e.line(), 2);

    let bad_type = "function bad(x) {\n  return x + true\n}\nfunction run() {\n  return bad(1)\n}\nresult = run()\n";
    let protos = assert_source_inlines(bad_type);
    assert!(!proto_named(&protos, "run").inline_ranges.is_empty());
    let e = entry_error(bad_type);
    assert_eq!(e.kind(), "type");
    assert_eq!(e.msg(), "cannot add number and bool");
    assert_eq!(e.line(), 2);

    // A local read before assignment disqualifies inlining and preserves the
    // exact uninitialized-local diagnostic.
    let bad_local = "function bad() {\n  if false { t = 1 }\n  return t + 1\n}\nfunction run() {\n  return bad()\n}\nresult = run()\n";
    let protos = compile_source(bad_local);
    let run = proto_named(&protos, "run");
    assert!(run.inline_ranges.is_empty());
    assert!(opcode_count(run, OP_CALL) + opcode_count(run, OP_CALL_STATIC) > 0);
    let e = entry_error(bad_local);
    assert_eq!(e.kind(), "undefined");
    assert_eq!(e.msg(), "local variable 't' is used before assignment");
    assert_eq!(e.line(), 3);

    // Deferred uninitialized local argument reports the argument line.
    let deferred_src = "function id(x) { return x }\nfunction run() {\n  if false { y = 1 }\n  return id(y)\n}\nresult = run()\n";
    let protos = compile_source(deferred_src);
    assert!(!proto_named(&protos, "run").inline_ranges.is_empty());
    let e = entry_error(deferred_src);
    assert_eq!(e.kind(), "undefined");
    assert_eq!(e.msg(), "local variable 'y' is used before assignment");
    assert_eq!(e.line(), 4);

    // Arity/keyword diagnostics stay on the fallback call path.
    let arity_src = "function f(a, b) { return a + b }\nfunction run() { return f(1) }\nresult = run()\n";
    let protos = compile_source(arity_src);
    assert_not_inlined(proto_named(&protos, "run"));
    let e = entry_error(arity_src);
    assert_eq!(e.kind(), "arity");
    assert_eq!(e.msg(), "function 'f' missing required argument(s): 'b'");
    assert_eq!(e.line(), 2);

    let e = entry_error("function f(a, b) { return a + b }\nfunction run() { return f(b=2) }\nresult = run()\n");
    assert_eq!(e.kind(), "arity");
    assert_eq!(e.msg(), "function 'f' missing required argument(s): 'a'");
    assert_eq!(e.line(), 2);

    // Keyword calls that bind successfully still execute through the
    // ordinary call path and produce the same result.
    let kw_src = "function f(a, b) { return a + b }\nfunction run() { return f(1, b=2) }\nresult = run()\n";
    let protos = compile_source(kw_src);
    assert_not_inlined(proto_named(&protos, "run"));
    let v = entry_value(kw_src);
    assert_eq!(v, Value::int(3));

    let too_many = "function id(x) { return x }\nfunction run() { return id(1, 2) }\nresult = run()\n";
    assert_not_inlined(proto_named(&compile_source(too_many), "run"));
    let e = entry_error(too_many);
    assert_eq!(e.kind(), "arity");
    assert_eq!(e.msg(), "function 'id' expects at most 1 argument(s), got 2");
    assert_eq!(e.line(), 2);

    let bad_kw = "function id(x) { return x }\nfunction run() { return id(y=1) }\nresult = run()\n";
    assert_not_inlined(proto_named(&compile_source(bad_kw), "run"));
    let e = entry_error(bad_kw);
    assert_eq!(e.kind(), "arity");
    assert_eq!(e.msg(), "function 'id' got an unexpected keyword argument 'y'");
    assert_eq!(e.line(), 2);
}

#[test]
fn reassignment_repl_async_recursion_and_closures_keep_semantics() {
    let src = r#"
function f(x) { return x + 1 }
function run() { return f(1) }
before = run()
f = (x) => x + 10
after = run()
result = [before, after]
"#;
    let protos = compile_source(src);
    assert_not_inlined(proto_named(&protos, "run"));
    assert_eq!(entry_value(src).repr(), "[2, 11]");

    // Recursive and mutual-recursive calls still work through the fallback.
    let recursion_src = "function fib(n) { if n < 2 { return n } return fib(n - 1) + fib(n - 2) }\nfunction is_even(n) { if n == 0 { return true } return is_odd(n - 1) }\nfunction is_odd(n) { if n == 0 { return false } return is_even(n - 1) }\nresult = [fib(18), is_even(100), is_odd(100), is_even(7)]\n";
    let protos = compile_source(recursion_src);
    assert_eq!(total_inline_ranges(&protos), 0);
    assert!(
        opcode_count(root_proto(&protos), OP_CALL)
            + opcode_count(root_proto(&protos), OP_CALL_STATIC)
            > 0
    );
    let v = entry_value(recursion_src);
    assert_eq!(v.repr(), "[2584, true, false, false]");

    // Closures capturing outer locals and async functions are not inlined.
    let closure_src = "function make_adder(n) { return (x) => x + n }\nadd = make_adder(1000)\nasync function af(x) { return x + 2 }\nt = af(40)\nresult = [add(5), await t]\n";
    let protos = compile_source(closure_src);
    assert_eq!(total_inline_ranges(&protos), 0);
    let v = entry_value(closure_src);
    assert_eq!(v.repr(), "[1005, 42]");

    // REPL chunks remain dynamic and see rebinding/recompilation across chunks.
    let mut vm = Interpreter::new();
    vm.run_repl(&parse("function f(x) { return x + 1 }")).expect("chunk 1");
    assert_eq!(
        vm.run_repl(&parse("f(1)")).expect("chunk 2").expect("value"),
        Value::int(2)
    );
    vm.run_repl(&parse("f = (x) => x + 10")).expect("chunk 3");
    assert_eq!(
        vm.run_repl(&parse("f(1)")).expect("chunk 4").expect("value"),
        Value::int(11)
    );

    // Local function declarations inline after initialization in their owner.
    let local_src = "function run() { function inc(x) { return x + 1 }\n s = 0\n for i in range(10) { s += inc(i) }\n return s }\nresult = run()\n";
    let protos = assert_source_inlines(local_src);
    assert!(!proto_named(&protos, "run").inline_ranges.is_empty());
    let v = entry_value(local_src);
    assert_eq!(v, Value::int(55));
}

#[test]
fn cow_parameter_isolation_and_aliasing_with_inlined_calls() {
    let src = r#"
function mutate(xs) {
  xs.append(99)
  return xs
}
a = [1, 2]
b = mutate(a)
result = [a, b]
"#;
    let protos = assert_source_inlines(src);
    assert_has_inline_opcodes(root_proto(&protos));
    assert_eq!(entry_value(src).repr(), "[[1, 2], [1, 2, 99]]");

    // A cell parameter is a shared handle, so mutation remains visible to
    // the caller, matching the non-inlined call behavior.
    let src = r#"
from std.cell import cell
function bump(c) {
  c.set(c.get() + 1)
  return c.get()
}
box = cell(5)
r = bump(box)
result = [box.get(), r]
"#;
    let protos = assert_source_inlines(src);
    assert_has_inline_opcodes(root_proto(&protos));
    assert_eq!(entry_value(src).repr(), "[6, 6]");
}

#[test]
fn try_finally_and_loop_callees_fall_back_with_exact_results() {
    let src = r#"
log = []
function guarded(x) {
  try {
    if x == 0 { return 1 }
    return 2
  } finally {
    log.append("fin")
  }
}
function loop_sum(n) {
  total = 0
  for i in range(n) {
    total += i
  }
  return total
}
result = [guarded(0), guarded(1), loop_sum(5), log]
"#;
    let protos = compile_source(src);
    assert_eq!(total_inline_ranges(&protos), 0);
    assert_not_inlined(root_proto(&protos));
    assert_eq!(entry_value(src).repr(), "[1, 2, 10, [\"fin\", \"fin\"]]");
}

static DROPS: AtomicUsize = AtomicUsize::new(0);

struct DropBox;

impl Drop for DropBox {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

fn make_dropbox_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    let desc = HostType::<DropBox>::new("inline_dropbox")
        .display(|_b: &DropBox| "<inline_dropbox>".to_string())
        .build()?;
    desc.wrap(DropBox)
}

fn drop_count_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    Ok(Value::int(DROPS.load(Ordering::SeqCst) as i64))
}

fn drop_module() -> NativeModule {
    NativeModule::new("myapp.inline_drop")
        .function("make_dropbox", levitas_core::Arity::Exact(0), make_dropbox_fn)
        .function("drop_count", levitas_core::Arity::Exact(0), drop_count_fn)
}

fn drop_entry_value(src: &str) -> Value {
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    vm.register_native_module(drop_module()).expect("drop module");
    vm.run_parsed_source(&parse(src), "inline-drop-entry").expect("entry should run");
    vm.get_global("result").expect("result global")
}

#[test]
fn drop_timing_for_inlined_parameters_locals_and_temporaries() {
    let _guard = serial_lock();
    DROPS.store(0, Ordering::SeqCst);
    let src = r#"
from myapp.inline_drop import make_dropbox, drop_count
function pass(x) { return 1 }
function make_local() {
  h = make_dropbox()
  return h
}
function use_local() {
  h = make_dropbox()
  return 0
}
function wrap(x) { return [x] }
a = pass(make_dropbox())
after_pass = drop_count()
b = make_local()
during_local = drop_count()
c = use_local()
after_use = drop_count()
d = wrap(make_dropbox())
during_wrap = drop_count()
d = none
after_release = drop_count()
b = none
result = [after_pass, during_local, after_use, during_wrap, after_release]
"#;
    let protos = compile_source(src);
    assert!(
        root_proto(&protos).inline_ranges.len() >= 4,
        "expected pass/make_local/use_local/wrap inline sites in root, got {}",
        root_proto(&protos).inline_ranges.len()
    );
    assert_eq!(drop_entry_value(src).repr(), "[1, 1, 2, 2, 3]");
}

#[test]
fn cancellation_safepoint_still_delivers_at_inlined_call_boundary() {
    let src = r#"
from std.task import cancel, spawn, yield_now
from std.cell import cell
holder = cell(none)
log = []
function helper(x) {
  log.append("ran")
  return x + 1
}
async function victim() {
  h = holder.get()
  out = []
  try {
    cancel(h)
    r = helper(1)
    out.append("after:" + string(r))
  } catch e {
    out.append(e.kind + ":" + e.message)
  }
  return out
}
async function main() {
  v = victim()
  holder.set(v)
  r = await v
  return [r, log]
}
result = await main()
"#;
    let protos = compile_source(src);
    assert!(
        !proto_named(&protos, "victim").inline_ranges.is_empty(),
        "expected helper inlined into victim"
    );
    let mut vm = entry_interp();
    vm.run_parsed_source(&parse(src), "inline-cancel-entry").expect("entry should run");
    let result = vm.get_global("result").expect("result global");
    assert_eq!(result.repr(), "[[\"cancelled:task cancelled\"], []]");
}

#[test]
fn module_exports_and_imports_keep_working_with_inlined_internal_helpers() {
    let v = entry_project_value(
        "inline-module",
        &[
            (
                "util.lv",
                "factor = 3\nfunction triple(x) { return x * factor }\nfunction compute() { return triple(7) }\n",
            ),
            ("main.lv", "import util\nresult = [util.compute(), util.triple(4)]\n"),
        ],
    );
    assert_eq!(v.repr(), "[21, 12]");
    let util_src = "factor = 3\nfunction triple(x) { return x * factor }\nfunction compute() { return triple(7) }\n";
    let protos = compile_source(util_src);
    assert!(!proto_named(&protos, "compute").inline_ranges.is_empty());
}

#[test]
fn short_circuit_definite_assignment_and_local_diagnostics() {
    let and_src = "function f(flag) {\n  flag and (match 1 { x => x })\n  return x\n}\nresult = f(false)\n";
    let protos = compile_source(and_src);
    assert_eq!(total_inline_ranges(&protos), 0);
    assert_not_inlined(root_proto(&protos));
    let e = entry_error(and_src);
    assert_eq!(e.kind(), "undefined");
    assert_eq!(e.msg(), "local variable 'x' is used before assignment");
    assert_eq!(e.line(), 3);

    let or_src = "function f(flag) {\n  flag or (match 1 { x => x })\n  return x\n}\nresult = f(true)\n";
    let protos = compile_source(or_src);
    assert_eq!(total_inline_ranges(&protos), 0);
    let e = entry_error(or_src);
    assert_eq!(e.kind(), "undefined");
    assert_eq!(e.msg(), "local variable 'x' is used before assignment");
    assert_eq!(e.line(), 3);

    // A local already assigned before the short-circuit expression remains
    // definitely assigned after it and the helper still inlines.
    let valid_src = "function f(flag) {\n  x = 7\n  flag and (match 1 { x => x })\n  return x\n}\nresult = f(false)\n";
    let protos = assert_source_inlines(valid_src);
    assert_has_inline_opcodes(root_proto(&protos));
    assert_eq!(entry_value(valid_src), Value::int(7));
}


#[test]
fn inlined_and_fallback_alias_results_match_differential() {
    let src = r#"
function compute(a, b, c) {
  if a <= 0 { return b + c }
  return a * b - c
}
alias = compute
pairs = []
for i in range(-2, 5) {
  a = compute(i, 3, 1)
  b = alias(i, 3, 1)
  pairs.append(a == b)
}
result = [pairs, compute(2, 3, 1), alias(2, 3, 1)]
"#;
    let protos = compile_source(src);
    let root = root_proto(&protos);
    assert!(!root.inline_ranges.is_empty());
    assert!(opcode_count(root, OP_CALL) + opcode_count(root, OP_CALL_STATIC) > 0);
    assert_eq!(
        entry_value(src).repr(),
        "[[true, true, true, true, true, true, true], 5, 5]"
    );
}

static DROP_ORDER: Mutex<Vec<i64>> = Mutex::new(Vec::new());

struct OrderedBox {
    id: i64,
}

impl Drop for OrderedBox {
    fn drop(&mut self) {
        DROP_ORDER.lock().unwrap_or_else(|e| e.into_inner()).push(self.id);
    }
}

fn make_ordered_box_fn(_ctx: &mut dyn HostContext, args: &[Value]) -> NativeResult {
    let id = if args.is_empty() { 0 } else { args[0].as_i64()? };
    let desc = HostType::<OrderedBox>::new("ordered_box")
        .display(|b: &OrderedBox| format!("<ordered_box {}>", b.id))
        .build()?;
    desc.wrap(OrderedBox { id })
}

fn drop_order_log_fn(_ctx: &mut dyn HostContext, _args: &[Value]) -> NativeResult {
    let log = DROP_ORDER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(Value::list(log.into_iter().map(Value::int).collect()))
}

fn drop_order_module() -> NativeModule {
    NativeModule::new("myapp.drop_order")
        .function("make_box", levitas_core::Arity::Exact(1), make_ordered_box_fn)
        .function("drop_log", levitas_core::Arity::Exact(0), drop_order_log_fn)
}

fn drop_order_interp() -> Interpreter {
    let mut vm = Interpreter::new();
    vm.register_bundled_modules().expect("bundled modules");
    vm.register_native_module(drop_order_module()).expect("drop order module");
    vm
}

#[test]
fn caught_error_unwind_preserves_callee_before_caller_drop_order() {
    let _guard = serial_lock();
    DROP_ORDER.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let src = r#"
from myapp.drop_order import make_box, drop_log
function inner(p) {
  local = make_box(2)
  return p + missing_value
}
function outer() {
  out = []
  try {
    x = inner(make_box(1))
  } catch e {
    out.append(drop_log())
  }
  return out
}
result = outer()
"#;
    let protos = compile_source(src);
    assert!(
        !proto_named(&protos, "outer").inline_ranges.is_empty(),
        "expected inner inlined into outer"
    );
    let mut vm = drop_order_interp();
    vm.run_parsed_source(&parse(src), "inline-drop-order-caught")
        .expect("entry should run");
    assert_eq!(vm.get_global("result").expect("result").repr(), "[[2, 1]]");
}

#[test]
fn uncaught_error_unwind_preserves_callee_before_caller_drop_order() {
    let _guard = serial_lock();
    DROP_ORDER.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let src = r#"
from myapp.drop_order import make_box
function inner(p) {
  local = make_box(2)
  return p + missing_value
}
function outer() {
  first = make_box(1)
  x = inner(first)
  return x
}
outer()
"#;
    let protos = compile_source(src);
    assert!(
        !proto_named(&protos, "outer").inline_ranges.is_empty(),
        "expected inner inlined into outer"
    );
    assert!(
        !root_proto(&protos).inline_ranges.is_empty(),
        "expected outer inlined at top-level call"
    );
    let mut vm = drop_order_interp();
    let err = vm
        .run_parsed_source(&parse(src), "inline-drop-order-uncaught")
        .expect_err("entry should fail");
    assert_eq!(err.kind(), "undefined");
    assert_eq!(err.line(), 5);
    drop(vm);
    assert_eq!(
        *DROP_ORDER.lock().unwrap_or_else(|e| e.into_inner()),
        vec![2, 1]
    );
}

#[test]
fn entry_module_repl_rebinding_uses_inlined_guard_fallback() {
    let src = "function f(x) { return x + 1 }\nfunction run() { return f(1) }\nresult = run()\n";
    let protos = compile_source_with_mutability(src, true);
    let run = proto_named(&protos, "run");
    assert!(!run.inline_ranges.is_empty());
    assert!(total_inline_guards(&protos) > 0);
    assert!(opcode_count(run, OP_INLINE_GUARD_GLOBAL) > 0);

    let mut vm = entry_interp();
    vm.run_parsed_source(&parse(src), "inline-entry-rebind")
        .expect("entry should run");
    assert_eq!(vm.get_global("result").expect("result"), Value::int(2));
    vm.run_repl(&parse("f = (x) => x + 10")).expect("rebind");
    let out = vm.run_repl(&parse("run()")).expect("run").expect("value");
    assert_eq!(out, Value::int(11));

    vm.run_repl(&parse("f = 5")).expect("rebind non-callable");
    let err = vm.run_repl(&parse("run()")).expect_err("non-callable call");
    assert_eq!(err.kind(), "type");
    assert_eq!(err.msg(), "cannot call value of type number (5)");
}

#[test]
fn alias_default_and_nested_cycles_fall_back_conservatively() {
    // Single root function declaration with an alias cycle (no second
    // function to bypass a root_names.len() shortcut).
    let single_alias_src = "function f(n) { if n <= 0 { return 0 }\n return h(n - 1) + 1 }\nh = f\nresult = f(3)\n";
    let protos = compile_source(single_alias_src);
    assert_eq!(total_inline_ranges(&protos), 0);
    assert_eq!(entry_value(single_alias_src), Value::int(3));

    let alias_src = "function f(n) { if n <= 0 { return 0 }\n return h(n - 1) + 1 }\nh = f\nfunction run() { return f(3) }\nresult = run()\n";
    let protos = compile_source(alias_src);
    assert_not_inlined(proto_named(&protos, "run"));
    assert_eq!(entry_value(alias_src), Value::int(3));

    let nested_expr_src = "function f(n) { if n <= 0 { return 0 }\n return h()(n - 1) }\nh = () => f\nfunction run() { return f(3) }\nresult = run()\n";
    let protos = compile_source(nested_expr_src);
    assert_not_inlined(proto_named(&protos, "run"));
    assert_eq!(entry_value(nested_expr_src), Value::int(0));

    let default_src = "function f(n) { if n <= 0 { return 0 }\n return g(n - 1) }\nfunction g(n, d = f(0)) { if n <= 0 { return d }\n return f(n - 1) }\nfunction run() { return f(3) }\nresult = run()\n";
    let protos = compile_source(default_src);
    assert_not_inlined(proto_named(&protos, "run"));
    assert_eq!(entry_value(default_src), Value::int(0));

    let nested_fn_src = "function f(n) { if n <= 0 { return 0 }\n return g(n - 1) }\nfunction g(n) { if n <= 0 { return 0 }\n helper = () => f(n - 1)\n return helper() }\nfunction run() { return f(3) }\nresult = run()\n";
    let protos = compile_source(nested_fn_src);
    assert_not_inlined(proto_named(&protos, "run"));
    assert_eq!(entry_value(nested_fn_src), Value::int(0));
}

#[test]
fn deep_and_site_heavy_inline_expansion_is_bounded_and_compiles() {
    // Deep transitive chain: bounded inline depth falls back to ordinary calls.
    let mut deep = String::new();
    deep.push_str("function f8(x) { return x }\n");
    for i in (0..8).rev() {
        deep.push_str(&format!("function f{i}(x) {{ return f{}(x) + 1 }}\n", i + 1));
    }
    deep.push_str("result = f0(0)\n");
    let protos = compile_source(&deep);
    assert!(total_inline_ranges(&protos) > 0);
    assert!(
        root_proto(&protos).inline_ranges.len() <= 4,
        "inline depth must be bounded, got {}",
        root_proto(&protos).inline_ranges.len()
    );
    assert_eq!(entry_value(&deep), Value::int(8));

    // Site-heavy expansion: budget falls back to normal calls while keeping
    // the early conditional branch valid and the result exact.
    let helper_terms: Vec<&str> = (0..6).map(|_| "a + b + c + d").collect();
    let mut heavy = format!(
        "function helper(a, b, c, d) {{ return {} }}\n",
        helper_terms.join(" + ")
    );
    heavy.push_str("function run(flag) {\n  total = 0\n  if flag {\n");
    for _ in 0..160 {
        heavy.push_str("    total = helper(total, 1, 2, 3)\n");
    }
    heavy.push_str("  } else {\n    total = 1\n  }\n  return total\n}\nresult = run(false)\n");
    let protos = compile_source(&heavy);
    let root = root_proto(&protos);
    let run = proto_named(&protos, "run");
    assert!(
        !run.inline_ranges.is_empty(),
        "expected some helper calls inlined before budget fallback"
    );
    assert!(
        run.inline_ranges.len() < 160,
        "expansion budget must fall back for later call sites"
    );
    assert!(
        run.code.len() < 60_000,
        "bounded expansion should keep run proto compact: {} words",
        run.code.len()
    );
    let _ = root;
    assert_eq!(entry_value(&heavy), Value::int(1));

    // Large proto that still has inline opportunity uses absolute conditional
    // branches (long_jumps) once base + expansion budget crosses the safe
    // relative-jump margin.
    let mut large = String::from(
        "function inc(x) { return x + 1 }\nfunction run(flag) {\n  if (match flag {\n    true => false\n    false => false\n  }) { return inc(1) }\n  x = 0\n",
    );
    for _ in 0..300 {
        large.push_str("  x = x + 1\n");
    }
    large.push_str("  return x\n}\nresult = run(false)\n");
    let protos = compile_source(&large);
    let run = proto_named(&protos, "run");
    assert!(
        !run.inline_ranges.is_empty(),
        "expected inc inlined in large run proto"
    );
    assert!(
        opcode_count(run, levitas_executor::vm::bytecode::OP_JUMP_IF_FALSE_ABS) > 0,
        "expected absolute conditional jump form for expanded large proto"
    );
    assert_eq!(entry_value(&large), Value::int(300));
}

#[test]
fn nested_argument_inline_depth_and_budget_are_reserved_before_args() {
    // Depth is reserved before compiling arg expressions: a 5-call nested
    // argument chain inlines at most MAX_INLINE_DEPTH (4) levels and falls
    // back to an ordinary call for the innermost one.
    let depth_src = "function f(x) { return x + 1 }\nresult = f(f(f(f(f(1)))))\n";
    let protos = compile_source(depth_src);
    let root = root_proto(&protos);
    assert_eq!(
        root.inline_ranges.len(),
        4,
        "depth-5 nested argument chain must inline at most 4 levels"
    );
    assert!(
        opcode_count(root, OP_CALL) + opcode_count(root, OP_CALL_STATIC) > 0,
        "innermost nested argument call must fall back"
    );
    assert_eq!(entry_value(depth_src), Value::int(6));

    // Expansion budget is also reserved before arg compilation. Three nested
    // calls to a 64-node helper cost 3 * 6336 > 16384, so the innermost must
    // fall back while the outer two inline and the compile still succeeds.
    let groups: Vec<&str> = (0..8).map(|_| "a + b + c + d").collect();
    let budget_src = format!(
        "function helper(a, b, c, d) {{ return {} }}\nresult = helper(helper(helper(1, 2, 3, 4), 2, 3, 4), 2, 3, 4)\n",
        groups.join(" + ")
    );
    let protos = compile_source(&budget_src);
    let root = root_proto(&protos);
    assert!(
        root.inline_ranges.len() < 3,
        "nested argument expansion must respect cost budget, got {} inline ranges",
        root.inline_ranges.len()
    );
    assert!(
        opcode_count(root, OP_CALL) + opcode_count(root, OP_CALL_STATIC) > 0,
        "budget-exhausted nested argument call must fall back"
    );
    assert_eq!(entry_value(&budget_src), Value::int(5768));
}

#[test]
fn conditional_root_function_declaration_cycles_fall_back() {
    let src = "function f(n) { if n <= 0 { return 0 }\n return g(n - 1) + 1 }\nif true { function g(n) { return f(n) } }\nresult = f(3)\n";
    let protos = compile_source(src);
    assert_eq!(total_inline_ranges(&protos), 0);
    assert_not_inlined(root_proto(&protos));
    assert_eq!(entry_value(src), Value::int(3));
}

#[test]
fn inlined_literals_use_operand_sources_and_preserve_results() {
    let src = "record Point { x, y }\nfunction build_list(a, b) { return [a, b + 1, 3] }\nfunction build_map(k, v) { return {k: v, \"z\": v + 1} }\nfunction build_rec(x) { return Point { x: x + 2, y: x } }\nfunction run(a, b, k, v) {\n  l = build_list(a, b)\n  m = build_map(k, v)\n  p = build_rec(a)\n  return [l, m, p.x, p.y]\n}\nfunction fallback(a, b, k, v) {\n  bl = build_list\n  bm = build_map\n  br = build_rec\n  l = bl(a, b)\n  m = bm(k, v)\n  p = br(a)\n  return [l, m, p.x, p.y]\n}\nresult = [run(10, 20, \"key\", 7), fallback(10, 20, \"key\", 7)]\n";
    let protos = compile_source(src);
    let run = proto_named(&protos, "run");
    assert_eq!(
        run.inline_ranges.len(),
        3,
        "expected list/map/construct helpers to inline"
    );
    assert!(
        opcode_count(run, OP_MAKE_LIST_SRC) > 0,
        "inlined list literal should keep operand-source lowering"
    );
    assert!(
        opcode_count(run, OP_MAKE_MAP_SRC) > 0,
        "inlined map literal should keep operand-source lowering"
    );
    assert!(
        opcode_count(run, OP_CONSTRUCT) > 0,
        "inlined record construct should stay lowered"
    );
    assert!(opcode_count(run, OP_CLEAR_INLINE_TEMPS) > 0);
    let Value::List(pair) = entry_value(src) else {
        panic!("expected result pair list");
    };
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0], pair[1], "inlined result must equal alias fallback result");

    let text = disassemble_protos(&protos, &[]);
    assert!(text.contains("CLEAR_INLINE_TEMPS"), "disasm must decode inline cleanup");
    assert!(text.contains("MOVE_REG"), "disasm must decode inline result move");
    assert!(text.contains("MAKE_LIST_SRC"), "disasm must keep #183 list sources");
    assert!(!text.contains("UNKNOWN"), "no colliding/unknown opcodes expected");
    let guarded = compile_source_with_mutability(src, true);
    let guarded_text = disassemble_protos(&guarded, &[]);
    assert!(
        guarded_text.contains("INLINE_GUARD_GLOBAL"),
        "disasm must decode mutable-global inline guard"
    );
}
