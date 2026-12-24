//! End-to-end VM IR pipeline tests: parse -> AST/HIR -> normalize ->
//! block-parameter SSA CFG -> verify. No runtime wiring is exercised here.

use super::hir::HirFunction;
use super::passes::normalize_function;
use super::ssa::{build_function, verify_function, CFunction};
use super::{ConstructHead, MethodReceiver, Pattern};
use crate::interpreter::vm::compiler::{ModuleContext, RootOptions};
use levitas_core::Number;
use levitas_syntax::ast::{ExprKind, Stmt, StmtKind};
use levitas_syntax::parse_source;

fn context_for(stmts: &[Stmt]) -> ModuleContext {
    let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(stmts)
        .into_iter()
        .collect();
    names.sort();
    let globals = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name, index as u16))
        .collect();
    ModuleContext {
        globals,
        ..Default::default()
    }
}

fn compile_with(source: &str, module: ModuleContext) -> Vec<CFunction> {
    let stmts = parse_source(source).expect("parse");
    let mut hir =
        super::hir::from_ast::lower_program(&stmts, &module, RootOptions::default())
            .expect("AST -> HIR");
    normalize_function(&mut hir);
    let mut out = Vec::new();
    fn build_tree(hir: &HirFunction, out: &mut Vec<CFunction>) {
        let function = build_function(hir)
            .unwrap_or_else(|error| panic!("HIR -> SSA failed for '{}': {error:?}", hir.name));
        verify_function(&function)
            .unwrap_or_else(|errors| panic!("SSA verify failed for '{}': {errors:?}", hir.name));
        out.push(function);
        for child in &hir.children {
            build_tree(child, out);
        }
    }
    build_tree(&hir, &mut out);
    out
}

fn compile(source: &str) -> Vec<CFunction> {
    let stmts = parse_source(source).expect("parse");
    let module = context_for(&stmts);
    compile_with(source, module)
}

fn function_named<'a>(functions: &'a [CFunction], name: &str) -> &'a CFunction {
    functions
        .iter()
        .find(|function| function.name == name)
        .unwrap_or_else(|| {
            panic!(
                "no function '{name}' in {:?}",
                functions.iter().map(|f| &f.name).collect::<Vec<_>>()
            )
        })
}

fn all_insts<'a>(functions: &'a [CFunction]) -> impl Iterator<Item = &'a super::ssa::Inst> {
    functions
        .iter()
        .flat_map(|f| f.blocks.iter().flat_map(|b| b.insts.iter()))
}

#[test]
fn pipeline_functions_captures_and_closure_calls() {
    let functions = compile(
        "function outer(a) {\n  inner = (b) => b + a\n  return inner\n}\nresult = outer(1)\n",
    );
    let outer = function_named(&functions, "outer");
    assert_eq!(outer.capture_names, Vec::<String>::new());
    assert_eq!(outer.captures.len(), 0);
    let inner = function_named(&functions, "<function>");
    assert_eq!(inner.capture_names, vec!["a".to_string()]);
    assert_eq!(inner.captures.len(), 1);
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::MakeClosure(_))));
    assert!(all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::LoadSlot(super::SlotRef::Capture(_))
    )));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::Call { .. })));
}

#[test]
fn pipeline_control_flow_loops_range_and_enumerate() {
    let functions = compile(
        "function loops(xs, n) {\n  total = 0\n  if n > 0 {\n    while n > 0 {\n      n = n - 1\n      if n == 1 { continue }\n      total += n\n    }\n  } else {\n    total = 1\n  }\n  for x in xs {\n    if x == 0 { break }\n    total = total + x\n  }\n  for i in range(3) { total = total + i }\n  for i in range(n) { total = total + i }\n  for [i, v] in enumerate(xs) { total = total + i + v }\n  for pair in enumerate(xs) { total = total + 1 }\n  return total\n}\n",
    );
    let f = function_named(&functions, "loops");
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::RangePrepare { .. })));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::RangeNext { .. })));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::IterPrepare { .. })));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::IterNext { .. })));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::ValidateEnumerate(_))));
    assert!(f.blocks.iter().any(|block| block
        .insts
        .iter()
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::Safepoint))));
}

#[test]
fn pipeline_match_guards_results_and_patterns() {
    let functions = compile(
        "enum Shape { Circle { r }, Point, Rect { w, h } }\nfunction describe(v, n) {\n  label = match v {\n    Shape.Circle { r } if r > 0 => f\"big {n}\"\n    Shape.Circle => \"circle\"\n    Shape.Point => \"point\"\n    Shape.Rect { w, h } => \"rect\"\n    _ => \"other\"\n  }\n  return label\n}\nfunction partial(v) {\n  return match v {\n    Shape.Point => \"point\"\n  }\n}\n",
    );
    let mut partial_no_match_line = None;
    for func in &functions {
        if func.name == "partial" {
            for block in &func.blocks {
                for inst in &block.insts {
                    if matches!(inst.kind, super::ssa::InstKind::NoMatch(_)) {
                        partial_no_match_line = Some(inst.line);
                    }
                }
            }
        }
    }
    assert_eq!(partial_no_match_line, Some(super::Line::new(13)));
    let f = function_named(&functions, "describe");
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::ResolveVariantHead { .. })));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::TestPattern { .. })));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::BindPattern { .. })));
    assert!(all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::Binary {
            op: levitas_core::ops::BinaryOp::Gt,
            ..
        }
    ) || all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::Binary {
            op: levitas_core::ops::BinaryOp::Add,
            ..
        }
    ))));
    let pattern = f
        .patterns
        .iter()
        .find_map(|pattern| match pattern {
            Pattern::Variant {
                root,
                resolved_head,
                fields,
                ..
            } if !fields.is_empty() => Some((*root, resolved_head.clone())),
            _ => None,
        })
        .expect("resolved variant head");
    assert!(matches!(pattern.0, super::PatternHeadRoot::Slot(super::SlotRef::Global(_))));
    assert!(pattern.1.is_some());
    let guard_bin = f
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .find(|inst| matches!(inst.kind, super::ssa::InstKind::Binary { op: levitas_core::ops::BinaryOp::Gt, .. }))
        .expect("guard comparison");
    assert_eq!(guard_bin.line, super::Line::new(4));
    assert!(f.blocks.iter().any(|block| block
        .insts
        .iter()
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::StoreSlot { .. }))));
}

#[test]
fn pipeline_try_catch_finally_throw_and_await() {
    let functions = compile(
        "async function work(x) {\n  total = 0\n  try {\n    value = await x\n    if value < 0 { throw \"neg\" }\n    total = value\n  } catch e {\n    total = 0\n    print(e)\n  } finally {\n    print(\"done\")\n  }\n  return total\n}\n",
    );
    let f = function_named(&functions, "work");
    assert!(f.is_async);
    assert!(f
        .blocks
        .iter()
        .any(|block| matches!(block.term, super::ssa::Terminator::Await { .. })));
    assert!(f
        .blocks
        .iter()
        .any(|block| matches!(block.term, super::ssa::Terminator::Throw { .. })));
    assert!(f
        .blocks
        .iter()
        .any(|block| block.insts.iter().any(|inst| inst.error_edge.is_some())));
}

#[test]
fn pipeline_assignments_places_mutating_methods_and_defaults() {
    let functions = compile(
        "function mutate(xs, obj, a = 1, dup = 2) {\n  xs[0] = a\n  xs.append(a)\n  xs[0].push(a)\n  obj.field += a\n  grid = [[1]]\n  grid[0].append(a)\n  return xs.length()\n}\nfunction dup(dup = 1) {\n  return dup\n}\n",
    );
    let f = function_named(&functions, "mutate");
    assert!(f.blocks.iter().any(|block| block.insts.iter().any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::ParamBound(_)
    ))));
    assert!(all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::MethodCall {
            receiver: MethodReceiver::Place(super::Place { ref segments, .. }),
            ..
        } if !segments.is_empty()
    )));
    assert!(all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::MethodCall {
            method_id: levitas_core::ops::MethodId::Append,
            ..
        }
    )));
    assert!(all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::AssignPlace { .. }
    )));
    let dup = function_named(&functions, "dup");
    assert!(dup.blocks.iter().any(|block| block
        .insts
        .iter()
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::ParamBound(0)))));
}

#[test]
fn pipeline_constructs_dotted_heads_maps_and_patterns() {
    let functions = compile(
        "record Point { x, y }\nenum Color { Red, Blue { x } }\np = Point { x: 1, y: 2 }\nc = Color.Blue { x: 3 }\nns = Color\nv = ns.Blue { x: 4 }\nfunction keys(k, xs) {\n  m = {k: xs, \"ok\": k}\n  [a, b] = xs\n  return m\n}\n",
    );
    let root = function_named(&functions, "<module>");
    assert!(root.blocks.iter().any(|block| block.insts.iter().any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::Construct {
            head: ConstructHead::Value(_),
            ..
        }
    ))));
    assert!(root.blocks.iter().any(|block| block.insts.iter().any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::Construct {
            head: ConstructHead::Dotted { .. },
            ..
        }
    ))));
    assert!(root.blocks.iter().any(|block| block.insts.iter().any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::PrepareConstructHead { .. }
    ))));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::CheckConstructHead(_))));
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::ValidateMapKey(_))));
    let keys = function_named(&functions, "keys");
    let insts: Vec<_> = keys.blocks.iter().flat_map(|b| b.insts.iter()).collect();
    let validate = insts
        .iter()
        .position(|inst| matches!(inst.kind, super::ssa::InstKind::ValidateMapKey(_)))
        .expect("dynamic key validation");
    let value_load = insts
        .iter()
        .position(|inst| matches!(
            inst.kind,
            super::ssa::InstKind::LoadSlot(super::SlotRef::Local(super::LocalId(2)))
        ))
        .expect("map value expression load");
    let make_map = insts
        .iter()
        .position(|inst| matches!(inst.kind, super::ssa::InstKind::MakeMap(_)))
        .expect("map construction");
    assert!(validate < value_load && value_load < make_map);
    assert!(all_insts(&functions)
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::BindPattern { .. })));
}


#[test]
fn pipeline_iteration_diagnostic_lines() {
    let functions = compile(
        "function iter_lines(xs, n) {\n  for i in range(n) {\n    print(i)\n  }\n  for j in enumerate(xs) {\n    print(j)\n  }\n}\n",
    );
    let f = function_named(&functions, "iter_lines");
    let range_prepare = f
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .find(|inst| matches!(inst.kind, super::ssa::InstKind::RangePrepare { .. }))
        .expect("range prepare");
    assert_eq!(range_prepare.line, super::Line::new(2));
    let enumerate = f
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .find(|inst| matches!(inst.kind, super::ssa::InstKind::ValidateEnumerate(_)))
        .expect("enumerate validation");
    assert_eq!(enumerate.line, super::Line::new(5));
    let iter_prepare = f
        .blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .find(|inst| matches!(inst.kind, super::ssa::InstKind::IterPrepare { .. }))
        .expect("enumeration iteration prepare");
    assert_eq!(iter_prepare.line, super::Line::new(5));
    assert!(f.blocks.iter().all(|block| block.insts.iter().all(|inst| {
        !matches!(inst.kind, super::ssa::InstKind::IterNext { .. })
            || inst.line == super::Line::new(5)
    })));
}

#[test]
fn pipeline_raise_and_undefined_diagnostics() {
    let functions = compile("function bad(k) {\n  y = {k: 1}\n  x = missing\n  return x\n}\n");
    assert!(all_insts(&functions).any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::LoadUndefined(_)
    ) && inst.line == super::Line::new(3)));
    let bad = function_named(&functions, "bad");
    assert!(bad.blocks.iter().any(|block| block
        .insts
        .iter()
        .any(|inst| matches!(inst.kind, super::ssa::InstKind::ValidateMapKey(_)))));

    // Parse a representative map literal, then exercise the statically
    // invalid constant-key path (NaN key) through the same pipeline.
    let mut stmts = parse_source("bad = {0.0: 1}\n").expect("parse map literal");
    let StmtKind::Assign { value, .. } = &mut stmts[0].kind else {
        panic!("expected assignment");
    };
    let ExprKind::Map(pairs) = &mut value.kind else {
        panic!("expected map literal");
    };
    pairs[0].0.kind = ExprKind::NumberLit(Number::Float(f64::NAN));
    let module = context_for(&stmts);
    let mut hir = super::hir::from_ast::lower_program(&stmts, &module, RootOptions::default())
        .expect("lower invalid constant map key");
    normalize_function(&mut hir);
    let function = build_function(&hir).expect("build raise path");
    verify_function(&function).expect("verify raise path");
    assert!(function.blocks.iter().any(|block| block.insts.iter().any(|inst| matches!(
        inst.kind,
        super::ssa::InstKind::Raise { .. }
    ) && inst.line == super::Line::new(1))));
}
