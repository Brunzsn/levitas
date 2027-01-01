//! Focused LIR lowering and verifier tests.

use super::*;
use crate::core_isa::CoreOp;
use levitas_ir::{ModuleContext, RootOptions};
use levitas_ir::hir::HirFunction;
use levitas_ir::passes::normalize_function;
use levitas_ir::ssa::{
    Block, CFunction, Inst, InstKind, SwitchCase, Terminator, build_function,
    verify_function as verify_ssa,
};
use levitas_core::value::Value;
use levitas_syntax::ast::Stmt;
use levitas_syntax::parse_source;

fn module_context(stmts: &[Stmt]) -> ModuleContext {
    let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(stmts)
        .into_iter()
        .collect();
    names.sort();
    let globals = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name, index as u32))
        .collect();
    ModuleContext {
        globals,
        ..Default::default()
    }
}

fn ssa_functions(source: &str) -> Vec<CFunction> {
    let stmts = parse_source(source).expect("parse");
    let module = module_context(&stmts);
    let mut hir = levitas_ir::hir::from_ast::lower_program(
        &stmts,
        &module,
        RootOptions::default(),
    )
    .expect("AST -> HIR");
    normalize_function(&mut hir);
    let mut out = Vec::new();
    fn build_tree(hir: &HirFunction, out: &mut Vec<CFunction>) {
        let function = build_function(hir)
            .unwrap_or_else(|error| panic!("HIR -> SSA failed for '{}': {error:?}", hir.name));
        verify_ssa(&function)
            .unwrap_or_else(|errors| panic!("SSA verify failed for '{}': {errors:?}", hir.name));
        out.push(function);
        for child in &hir.children {
            build_tree(child, out);
        }
    }
    build_tree(&hir, &mut out);
    out
}

fn lir_functions(source: &str) -> Vec<LFunction> {
    let ssa = ssa_functions(source);
    let lir = lower_functions(&ssa).unwrap_or_else(|error| panic!("SSA -> LIR failed: {error}"));
    for function in &lir {
        verify_lir_function(function).unwrap_or_else(|errors| {
            panic!("LIR verify failed for '{}': {errors:?}", function.name)
        });
    }
    lir
}

fn function_named<'a>(functions: &'a [LFunction], name: &str) -> &'a LFunction {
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

fn insts_with_op(function: &LFunction, op: CoreOp) -> Vec<&LirInst> {
    function.insts.iter().filter(|inst| inst.op == op).collect()
}

fn hand_function(function: &mut CFunction) {
    verify_ssa(function)
        .unwrap_or_else(|errors| panic!("hand-built SSA failed verification: {errors:?}"));
}

fn lower_hand(function: &CFunction) -> Result<LFunction, LowerError> {
    let lir = lower_function(function)?;
    verify_lir_function(&lir).expect("lowered hand-built LIR must verify");
    Ok(lir)
}

// ---- end-to-end pipeline tests ---------------------------------------------

#[test]
fn pipeline_functions_captures_calls_and_closures() {
    let functions = lir_functions(
        "function outer(a) {\n  inner = (b) => b + a\n  return inner(2)\n}\nresult = outer(1)\n",
    );
    let outer = function_named(&functions, "outer");
    let inner = function_named(&functions, "<function>");
    assert_eq!(outer.capture_names, Vec::<String>::new());
    assert_eq!(inner.capture_names, vec!["a".to_string()]);
    assert_eq!(outer.self_slot, Some(LocalId(0)));
    assert_eq!(inner.self_slot, None);
    assert_eq!(outer.params[0].local, LocalId(1));
    assert!(outer.params[0].local.index() < outer.local_count as usize);
    assert!(
        functions
            .iter()
            .flat_map(|f| f.insts.iter())
            .any(|inst| inst.op == CoreOp::Call)
    );
    assert!(
        functions
            .iter()
            .flat_map(|f| f.insts.iter())
            .any(|inst| inst.op == CoreOp::MakeClosure)
    );
    assert!(
        functions
            .iter()
            .flat_map(|f| f.insts.iter())
            .any(|inst| inst.op == CoreOp::LoadCapture)
    );
    assert!(outer.calls.len() + inner.calls.len() > 0);
    let add = inner
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::Add)
        .expect("inner add");
    assert_eq!(add.line, Line::new(2));
}

#[test]
fn pipeline_control_flow_loops_range_enumerate() {
    let functions = lir_functions(
        "function loops(xs, n) {\n  total = 0\n  if n > 0 {\n    while n > 0 {\n      n = n - 1\n      if n == 1 { continue }\n      total += n\n    }\n  } else {\n    total = 1\n  }\n  for x in xs {\n    if x == 0 { break }\n    total = total + x\n  }\n  for i in range(3) { total = total + i }\n  for i in range(n) { total = total + i }\n  for [i, v] in enumerate(xs) { total = total + i + v }\n  for pair in enumerate(xs) { total = total + 1 }\n  return total\n}\n",
    );
    let f = function_named(&functions, "loops");
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::JumpIfFalse));
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::LoopJump));
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::ForPrepare));
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::ForNext));
    let mut desc_kinds = Vec::new();
    for desc in &f.for_descs {
        desc_kinds.push(match desc {
            ForDesc::PrepareIter => "prepare-iter",
            ForDesc::PrepareRange { .. } => "prepare-range",
            ForDesc::ValidateEnumerate { .. } => "validate-enumerate",
            ForDesc::IterNext { .. } => "iter-next",
            ForDesc::RangeNext { .. } => "range-next",
        });
    }
    assert!(desc_kinds.contains(&"prepare-iter"));
    assert!(desc_kinds.contains(&"prepare-range"));
    assert!(desc_kinds.contains(&"validate-enumerate"));
    assert!(desc_kinds.contains(&"iter-next"));
    assert!(desc_kinds.contains(&"range-next"));
    let prepare_range = f
        .insts
        .iter()
        .find(|inst| matches!(inst.b, LirOperand::ForDesc(i) if matches!(f.for_descs[i as usize], ForDesc::PrepareRange { .. })))
        .expect("range prepare");
    assert!(prepare_range.line == Line::new(16) || prepare_range.line == Line::new(17));
    let validate_enum = f
        .insts
        .iter()
        .find(|inst| matches!(inst.b, LirOperand::ForDesc(i) if matches!(f.for_descs[i as usize], ForDesc::ValidateEnumerate { .. })))
        .expect("enumerate validation");
    assert!(validate_enum.line == Line::new(18) || validate_enum.line == Line::new(19));
}

#[test]
fn pipeline_match_patterns_constructs_and_descriptors() {
    let functions = lir_functions(
        "record Point { x, y }\nenum Shape { Circle { r }, Point, Rect { w, h } }\nfunction describe(v, n) {\n  label = match v {\n    Shape.Circle { r } if r > 0 => f\"big {n}\"\n    Shape.Circle => \"circle\"\n    Shape.Point => \"point\"\n    Shape.Rect { w, h } => \"rect\"\n    _ => \"other\"\n  }\n  p = Point { x: n, y: length(label) }\n  c = Shape.Circle { r: p.x }\n  return [label, p, c]\n}\nfunction method(xs) {\n  xs.append(2)\n  return xs.length()\n}\nfunction slice(xs) {\n  return [xs[0], xs[1:3], \"a{}b\"]\n}\nfunction fmt(n) {\n  return f\"v{n}\"\n}\n",
    );
    let describe = function_named(&functions, "describe");
    assert!(
        describe
            .insts
            .iter()
            .any(|inst| inst.op == CoreOp::Construct)
    );
    assert!(
        describe
            .insts
            .iter()
            .any(|inst| inst.op == CoreOp::TestPattern)
    );
    assert!(
        describe
            .insts
            .iter()
            .any(|inst| inst.op == CoreOp::ResolveVariantHead)
    );
    assert!(!describe.patterns.is_empty());
    assert!(!describe.constructs.is_empty());
    let method = function_named(&functions, "method");
    assert!(!method.methods.is_empty());
    assert!(
        method
            .insts
            .iter()
            .any(|inst| inst.op == CoreOp::MethodCall)
    );
    let slice = function_named(&functions, "slice");
    assert!(slice.insts.iter().any(|inst| inst.op == CoreOp::Slice));
    assert!(slice.insts.iter().any(|inst| inst.op == CoreOp::GetIndex));
    assert!(slice.insts.iter().any(|inst| inst.op == CoreOp::MakeList));
    let fmt = function_named(&functions, "fmt");
    assert!(fmt.insts.iter().any(|inst| inst.op == CoreOp::Format));
    assert!(!fmt.format_descs.is_empty());
}

#[test]
fn pipeline_try_catch_finally_and_await() {
    let functions = lir_functions(
        "async function work(x) {\n  total = 0\n  try {\n    value = await x\n    if value < 0 { throw \"neg\" }\n    total = value\n  } catch e {\n    total = 0\n    print(e)\n  } finally {\n    print(\"done\")\n  }\n  return total\n}\n",
    );
    let f = function_named(&functions, "work");
    assert!(f.is_async);
    assert!(!f.exception_table.is_empty());
    assert!(!f.try_states.is_empty());
    assert_eq!(f.awaits.len(), 1);
    let meta = &f.awaits[0];
    assert_eq!(meta.line, Line::new(4));
    let await_index = f.labels[meta.await_label.index()].target as usize;
    assert_eq!(f.insts[await_index].op, CoreOp::Await);
    assert_eq!(f.insts[await_index].line, Line::new(4));
    let resume_index = f.labels[meta.resume.index()].target as usize;
    assert!(resume_index > await_index);
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::BindCaught));
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::LoadNone));
    for handler in &f.exception_table {
        assert!(handler.start < handler.end);
        assert!(handler.end as usize <= f.insts.len());
        assert_eq!(handler.waterline, f.max_registers);
    }
    assert!(f.try_states.iter().any(|state| {
        let target = f.labels[state.handler.index()].target as usize;
        f.insts[target].op == CoreOp::BindCaught
    }));
    let await_handler = f
        .exception_table
        .iter()
        .find(|handler| handler.start as usize <= await_index && await_index < handler.end as usize)
        .expect("await error edge must be covered by the try handler");
    assert_eq!(Some(await_handler.try_id), meta.error_try_id);
    assert_eq!(Some(await_handler.target), meta.error_handler);
}

#[test]
fn pipeline_try_finally_expands_clones_and_keeps_error_handlers() {
    let functions = lir_functions(
        "function fin(x) {\n  try {\n    x()\n  } finally {\n    print(\"cleanup\")\n  }\n}\n",
    );
    let f = function_named(&functions, "fin");
    assert!(!f.exception_table.is_empty());
    assert!(!f.try_states.is_empty());
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::BindCaught));
    let cleanup_calls = f
        .insts
        .iter()
        .filter(|inst| inst.op == CoreOp::Call && inst.line == Line::new(5))
        .count();
    assert!(
        cleanup_calls >= 2,
        "normal and error finally clones both keep the finally line, found {cleanup_calls}"
    );
    for handler in &f.exception_table {
        assert!(handler.start < handler.end);
        assert!(handler.end as usize <= f.insts.len());
    }
}

#[test]
fn pipeline_await_spills_live_linear_value() {
    let functions = lir_functions("async function work(x) {\n  return [x, await x]\n}\n");
    let f = function_named(&functions, "work");
    assert_eq!(f.awaits.len(), 1);
    let meta = &f.awaits[0];
    assert_eq!(meta.line, Line::new(2));
    assert!(
        !meta.spilled_slots.is_empty(),
        "the first list element temp must be marked live across await"
    );
    let await_index = f.labels[meta.await_label.index()].target as usize;
    assert_eq!(f.insts[await_index].op, CoreOp::Await);
    // Resume is the immediate fallthrough after AWAIT; the redundant
    // jump-to-next was elided by LIR peepholes.
    assert_eq!(f.labels[meta.resume.index()].target as usize, await_index + 1);
}

#[test]
fn pipeline_defaults_and_assignments() {
    let functions = lir_functions(
        "function mutate(xs, obj, a = 1, dup = 2) {\n  xs[0] = a\n  xs.append(a)\n  xs[0].push(a)\n  obj.field += a\n  grid = [[1]]\n  grid[0].append(a)\n  return xs.length()\n}\nfunction dup(dup = 1) {\n  return dup\n}\n",
    );
    let f = function_named(&functions, "mutate");
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::JumpIfBound));
    assert!(!f.assigns.is_empty());
    assert!(!f.methods.is_empty());
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::AssignPlace));
    let dup = function_named(&functions, "dup");
    let bound = dup
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::JumpIfBound)
        .expect("default bound branch");
    assert_eq!(bound.a, LirOperand::Param(0));
    assert_eq!(bound.line, Line::new(10));
}

#[test]
fn pipeline_raise_undefined_and_map_key_validation() {
    let functions =
        lir_functions("function bad(k) {\n  y = {k: 1}\n  x = missing\n  return x\n}\n");
    let f = function_named(&functions, "bad");
    assert!(f.insts.iter().any(|inst| inst.op == CoreOp::ValidateMapKey));
    assert!(
        f.insts
            .iter()
            .any(|inst| inst.op == CoreOp::LoadUndefined && inst.line == Line::new(3))
    );

    // Raise descriptor side table preserves kind/message names and the line.
    let mut function = CFunction::new("raiser");
    function.entry = BlockId(0);
    function.names = vec!["type".into(), "bad value".into()];
    function.blocks = vec![Block::new(
        Vec::new(),
        vec![Inst::new(
            InstKind::Raise {
                kind: NameId(0),
                message: NameId(1),
            },
            Vec::new(),
            Line::new(6),
        )],
        Terminator::Unreachable,
    )];
    hand_function(&mut function);
    let lir = lower_hand(&function).expect("raise lowers");
    let raise_inst = lir
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::Raise)
        .expect("raise");
    assert_eq!(raise_inst.line, Line::new(6));
    let desc = match raise_inst.a {
        LirOperand::RaiseDesc(index) => &lir.raises[index as usize],
        other => panic!("unexpected raise operand {other:?}"),
    };
    assert_eq!(desc.kind, NameId(0));
    assert_eq!(desc.message, NameId(1));
}

// ---- lower-level lowering tests --------------------------------------------

#[test]
fn parallel_copy_swap_cycle_uses_temporary_and_preserves_mapping() {
    let mut function = CFunction::new("swap");
    function.entry = BlockId(0);
    function.constants = vec![Value::int(1), Value::int(2)];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.annotate_value(ValueId(2), ValueClass::Scalar);
    function.annotate_value(ValueId(3), ValueClass::Scalar);
    function.blocks = vec![
        Block::new(
            Vec::new(),
            vec![
                Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(1)),
                Inst::new(InstKind::Const(ConstId(1)), vec![ValueId(1)], Line::new(1)),
            ],
            Terminator::Jump(
                BlockId(1),
                vec![Operand::Value(ValueId(0)), Operand::Value(ValueId(1))],
            ),
        ),
        Block::new(
            vec![ValueId(2), ValueId(3)],
            vec![Inst::new(InstKind::Safepoint, Vec::new(), Line::new(2))],
            Terminator::Jump(
                BlockId(1),
                vec![Operand::Value(ValueId(3)), Operand::Value(ValueId(2))],
            ),
        ),
    ];
    hand_function(&mut function);
    let lir = lower_hand(&function).expect("lower swap");
    let p = lir.reg_for_value(ValueId(2)).expect("p reg");
    let q = lir.reg_for_value(ValueId(3)).expect("q reg");
    let header = lir
        .block_spans
        .iter()
        .find(|span| span.block == BlockId(1))
        .expect("header span");
    let block_insts = &lir.insts[header.start as usize..header.end as usize];
    assert_eq!(block_insts.last().expect("terminator").op, CoreOp::LoopJump);
    let copies = block_insts
        .iter()
        .filter(|inst| inst.op == CoreOp::MoveReg)
        .count();
    assert!(copies >= 3, "expected staged cycle copies, got {copies}");
    let mut regs: std::collections::HashMap<u16, String> = std::collections::HashMap::new();
    regs.insert(p, "old_p".into());
    regs.insert(q, "old_q".into());
    for inst in block_insts {
        match inst.op {
            CoreOp::MoveReg => {
                if let (LirOperand::Register(dst), LirOperand::Register(src)) = (inst.a, inst.b) {
                    let value = regs.remove(&src).expect("move source initialized");
                    regs.insert(dst, value);
                }
            }
            CoreOp::LoadNone => {
                if let LirOperand::Register(dst) = inst.a {
                    regs.remove(&dst);
                }
            }
            _ => {}
        }
    }
    assert_eq!(regs.get(&p).map(String::as_str), Some("old_q"));
    assert_eq!(regs.get(&q).map(String::as_str), Some("old_p"));
}

#[test]
fn duplicate_scalar_edge_copies_use_scratch_local() {
    let mut function = CFunction::new("dup");
    function.entry = BlockId(0);
    function.constants = vec![Value::int(7)];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.annotate_value(ValueId(2), ValueClass::Scalar);
    function.blocks = vec![
        Block::new(
            Vec::new(),
            vec![Inst::new(
                InstKind::Const(ConstId(0)),
                vec![ValueId(0)],
                Line::new(1),
            )],
            Terminator::Jump(
                BlockId(1),
                vec![Operand::Value(ValueId(0)), Operand::Value(ValueId(0))],
            ),
        ),
        Block::new(
            vec![ValueId(1), ValueId(2)],
            Vec::new(),
            Terminator::Return(None),
        ),
    ];
    hand_function(&mut function);
    let lir = lower_hand(&function).expect("lower duplicate edge");
    assert!(lir.copy_scratch_local.is_some());
    let entry = lir
        .block_spans
        .iter()
        .find(|span| span.block == BlockId(0))
        .expect("entry span");
    let block_insts = &lir.insts[entry.start as usize..entry.end as usize];
    assert!(block_insts.iter().any(|inst| inst.op == CoreOp::StoreLocal));
    assert!(
        block_insts
            .iter()
            .filter(|inst| inst.op == CoreOp::LoadLocal)
            .count()
            >= 2
    );
    let p = lir.reg_for_value(ValueId(1)).expect("p reg");
    let q = lir.reg_for_value(ValueId(2)).expect("q reg");
    let mut regs: std::collections::HashMap<u16, String> = std::collections::HashMap::new();
    let scratch = lir.copy_scratch_local.expect("scratch").0;
    for inst in block_insts {
        match inst.op {
            CoreOp::LoadConst => {
                if let LirOperand::Register(dst) = inst.a {
                    regs.insert(dst, format!("c{:?}", inst.b));
                }
            }
            CoreOp::StoreLocal => {
                if let (LirOperand::Local(local), LirOperand::Register(src)) = (inst.a, inst.b) {
                    assert_eq!(local.0, scratch);
                    let value = regs.get(&src).cloned().expect("store source");
                    regs.insert(local.0, value);
                }
            }
            CoreOp::LoadLocal => {
                if let (LirOperand::Register(dst), LirOperand::Local(local)) = (inst.a, inst.b) {
                    let value = regs.get(&local.0).cloned().expect("load source");
                    regs.insert(dst, value);
                }
            }
            CoreOp::MoveReg => {
                if let (LirOperand::Register(dst), LirOperand::Register(src)) = (inst.a, inst.b) {
                    let value = regs.remove(&src).expect("move source");
                    regs.insert(dst, value);
                }
            }
            CoreOp::LoadNone => {
                if let LirOperand::Register(dst) = inst.a {
                    regs.remove(&dst);
                }
            }
            _ => {}
        }
    }
    assert_eq!(regs.get(&p), regs.get(&q));
    assert!(regs.get(&p).is_some());
}

#[test]
fn owned_clone_and_drop_lower_in_order_with_lines() {
    let mut function = CFunction::new("owned");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.blocks = vec![Block::new(
        vec![ValueId(0)],
        vec![
            Inst::new(
                InstKind::Clone(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                Line::new(3),
            ),
            Inst::new(
                InstKind::Drop(Operand::Value(ValueId(1))),
                Vec::new(),
                Line::new(4),
            ),
            Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(5),
            ),
        ],
        Terminator::Return(None),
    )];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.annotate_value(ValueId(1), ValueClass::Owned);
    hand_function(&mut function);
    let lir = lower_hand(&function).expect("lower owned");
    assert!(lir.copy_scratch_local.is_some());
    let v0 = lir.reg_for_value(ValueId(0)).expect("v0 reg");
    let v1 = lir.reg_for_value(ValueId(1)).expect("v1 reg");
    let drop_v1_index = lir
        .insts
        .iter()
        .position(|inst| inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(v1))
        .expect("drop v1");
    let drop_v0_index = lir
        .insts
        .iter()
        .position(|inst| inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(v0))
        .expect("drop v0");
    assert!(drop_v1_index < drop_v0_index);
    assert_eq!(lir.insts[drop_v1_index].line, Line::new(4));
    assert_eq!(lir.insts[drop_v0_index].line, Line::new(5));
    let clone_store = lir
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::StoreLocal)
        .expect("clone scratch store");
    assert_eq!(clone_store.line, Line::new(3));
}

#[test]
fn cleanup_point_and_clear_range_lower_to_clear_temps_and_inline_range() {
    let mut function = CFunction::new("cleanup");
    function.entry = BlockId(0);
    function.locals = vec![LocalDecl { name: "x".into() }];
    function.cleanups = vec![CleanupPoint {
        line: Line::new(7),
        base: 1,
        end: 4,
    }];
    function.blocks = vec![Block::new(
        Vec::new(),
        vec![
            Inst::new(
                InstKind::CleanupPoint(CleanupId(0)),
                Vec::new(),
                Line::new(7),
            ),
            Inst::new(
                InstKind::ClearRange { base: 1, end: 4 },
                Vec::new(),
                Line::new(8),
            ),
        ],
        Terminator::Return(None),
    )];
    hand_function(&mut function);
    let lir = lower_hand(&function).expect("lower cleanup");
    let clears = insts_with_op(&lir, CoreOp::ClearTemps);
    assert_eq!(clears.len(), 2);
    for inst in &clears {
        // No temporary register is referenced by this function, so the
        // compaction pass maps the 1..4 watermark onto the empty 1..1 range.
        assert_eq!(inst.a, LirOperand::Register(1));
        assert_eq!(inst.b, LirOperand::Register(1));
    }
    assert_eq!(clears[0].line, Line::new(7));
    assert_eq!(clears[1].line, Line::new(8));
    assert!(lir.max_registers >= 1);
    assert_eq!(lir.cleanups.len(), 1);
    assert_eq!(lir.cleanups[0].base, 1);
    assert_eq!(lir.cleanups[0].end, 1);
    assert_eq!(lir.inline_ranges.len(), 1);
    let range = lir.inline_ranges[0];
    assert!(range.start < range.end);
    assert_eq!(range.cleanup, Some(CleanupId(0)));
    assert_eq!(range.clear, Watermark::new(1, 1));
}

#[test]
fn unsupported_operations_fail_explicitly() {
    let mut function = CFunction::new("guard");
    function.entry = BlockId(0);
    function.constants = vec![Value::Bool(true)];
    function.blocks = vec![Block::new(
        Vec::new(),
        vec![Inst::new(
            InstKind::Guard(Operand::Const(ConstId(0))),
            Vec::new(),
            Line::new(2),
        )],
        Terminator::Return(None),
    )];
    hand_function(&mut function);
    let err = lower_function(&function).expect_err("guard must fail");
    assert!(matches!(
        err,
        LowerError::UnsupportedOperation {
            op: "Guard",
            line
        } if line == Line::new(2)
    ));

    let mut function = CFunction::new("param_bound");
    function.entry = BlockId(0);
    function.param_decls = vec![ParamDecl {
        name: "x".into(),
        local: LocalId(0),
        has_default: true,
        default: None,
    }];
    function.locals = vec![LocalDecl { name: "x".into() }];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![Block::new(
        Vec::new(),
        vec![Inst::new(
            InstKind::ParamBound(0),
            vec![ValueId(0)],
            Line::new(3),
        )],
        Terminator::Return(Some(Operand::Value(ValueId(0)))),
    )];
    hand_function(&mut function);
    let err = lower_function(&function).expect_err("param bound value use must fail");
    assert!(matches!(
        err,
        LowerError::UnsupportedParamBoundUse {
            value: ValueId(0),
            ..
        }
    ));

    let mut function = CFunction::new("safepoint");
    function.entry = BlockId(0);
    function.constants = vec![Value::Bool(true)];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![Block::new(
        Vec::new(),
        vec![
            Inst::new(InstKind::Safepoint, Vec::new(), Line::new(4)),
            Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(4)),
        ],
        Terminator::Return(None),
    )];
    hand_function(&mut function);
    let err = lower_function(&function).expect_err("standalone safepoint must fail");
    assert!(matches!(
        err,
        LowerError::UnsupportedSafepointPlacement {
            block: BlockId(0),
            ..
        }
    ));
}

#[test]
fn switch_terminator_lowers_to_symbolic_equality_branches() {
    let mut function = CFunction::new("switch");
    function.entry = BlockId(0);
    function.constants = vec![Value::int(1), Value::int(2), Value::int(3)];
    function.blocks = vec![
        Block::new(
            Vec::new(),
            Vec::new(),
            Terminator::Switch {
                scrutinee: Operand::Const(ConstId(0)),
                cases: vec![SwitchCase {
                    value: Operand::Const(ConstId(1)),
                    target: BlockId(1),
                    args: Vec::new(),
                }],
                default: (BlockId(2), Vec::new()),
            },
        ),
        Block::new(Vec::new(), Vec::new(), Terminator::Return(None)),
        Block::new(Vec::new(), Vec::new(), Terminator::Return(None)),
    ];
    hand_function(&mut function);
    let lir = lower_hand(&function).expect("lower switch");
    assert!(lir.insts.iter().any(|inst| inst.op == CoreOp::Eq));
    assert!(lir.insts.iter().any(|inst| inst.op == CoreOp::JumpIfFalse));
    let eq = lir
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::Eq)
        .expect("eq");
    assert_eq!(eq.line, Line::INTERNAL);
}

// ---- verifier negative tests -----------------------------------------------

fn minimal_lir() -> LFunction {
    let mut function = CFunction::new("min");
    function.entry = BlockId(0);
    function.constants = vec![Value::int(1)];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![Block::new(
        Vec::new(),
        vec![Inst::new(
            InstKind::Const(ConstId(0)),
            vec![ValueId(0)],
            Line::new(1),
        )],
        Terminator::Return(Some(Operand::Value(ValueId(0)))),
    )];
    hand_function(&mut function);
    lower_hand(&function).expect("minimal")
}

#[test]
fn verifier_rejects_invalid_register_label_exception_and_clear_temps() {
    let base = minimal_lir();
    verify_lir_function(&base).expect("baseline valid");

    let mut bad = base.clone();
    bad.insts[0].a = LirOperand::Register(bad.max_registers + 5);
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad register")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidRegister { .. }))
    );

    let mut bad = base.clone();
    bad.labels.pop();
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad label table")
            .iter()
            .any(|error| matches!(
                error,
                LirVerifyError::LabelIdMismatch { .. }
                    | LirVerifyError::InvalidEntryLabel { .. }
                    | LirVerifyError::InvalidLabel { .. }
            ))
    );

    let mut bad = base.clone();
    bad.exception_table.push(LirExceptionHandler {
        start: 0,
        end: 99,
        target: bad.entry,
        action: LirHandlerAction::Catch,
        try_id: LirTryId(0),
        waterline: bad.max_registers,
    });
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad exception range")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidExceptionRange { .. }))
    );

    let mut bad = base.clone();
    let first_inst = &mut bad.insts[0];
    first_inst.op = CoreOp::ClearTemps;
    first_inst.a = LirOperand::Register(3);
    first_inst.b = LirOperand::Register(1);
    first_inst.c = LirOperand::None;
    first_inst.target = None;
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad clear temps")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidClearTemps { .. }))
    );
}

#[test]
fn verifier_checks_function_return_type_test_descriptor() {
    let base = minimal_lir();
    let mut good = base.clone();
    good.return_type_test = Some(levitas_ir::TypeTestDesc::Int);
    verify_lir_function(&good).expect("valid return type descriptor");

    let mut bad = base.clone();
    bad.return_type_test = Some(levitas_ir::TypeTestDesc::Host(levitas_ir::NameId(7)));
    assert!(
        verify_lir_function(&bad)
            .expect_err("out-of-range return type descriptor name")
            .iter()
            .any(|error| matches!(
                error,
                LirVerifyError::InvalidName {
                    context: "LFunction.return_type_test",
                    ..
                }
            ))
    );
}

#[test]
fn verifier_checks_finally_dispatch_metadata() {
    let mut base = minimal_lir();
    base.try_states.push(TryStateMeta {
        id: LirTryId(0),
        handler: base.entry,
        landing: base.entry,
        catch_register: 0,
        waterline: base.max_registers,
    });
    base.finally_descs.push(FinallyDesc {
        try_id: LirTryId(0),
        after: base.entry,
        outer: None,
        outer_jump: None,
        break_target: None,
        continue_target: None,
    });
    verify_lir_function(&base).expect("valid finally dispatch metadata");

    let mut bad = base.clone();
    bad.finally_descs[0].after = LabelId(99);
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad finally target")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidFinallyDesc { .. }))
    );

    let mut bad = base;
    bad.finally_descs[0].try_id = LirTryId(9);
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad finally try id")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidFinallyDesc { .. }))
    );
}

#[test]
fn verifier_rejects_bad_await_metadata_and_wrong_line() {
    let functions = lir_functions("async function work(x) {\n  return [x, await x]\n}\n");
    let base = function_named(&functions, "work").clone();
    verify_lir_function(&base).expect("valid await");

    let mut bad = base.clone();
    bad.awaits[0].spilled_slots = vec![bad.max_registers];
    assert!(
        verify_lir_function(&bad)
            .expect_err("bad spill slot")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidAwaitMeta { .. }))
    );

    let mut bad = base.clone();
    bad.awaits[0].line = Line::new(999);
    assert!(
        verify_lir_function(&bad)
            .expect_err("mismatched line")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidAwaitMeta { .. }))
    );

    let mut bad = base.clone();
    let await_index = bad.labels[bad.awaits[0].await_label.index()].target as usize;
    bad.insts[await_index].line = Line::new(55);
    assert!(
        verify_lir_function(&bad)
            .expect_err("line mismatch on AWAIT")
            .iter()
            .any(|error| matches!(error, LirVerifyError::InvalidAwaitMeta { .. }))
    );
}

// ---- peephole rule_0f CFG-aware clobber tests ------------------------------

fn peephole_lir(
    name: &str,
    local_count: Register,
    max_registers: Register,
    scratch: Option<LocalId>,
    constants: Vec<Value>,
    labels: Vec<LirLabel>,
    insts: Vec<LirInst>,
) -> LFunction {
    let locals = (0..local_count)
        .map(|index| LocalDecl {
            name: if scratch == Some(LocalId(index)) {
                "<copy>".to_string()
            } else {
                format!("l{index}")
            },
        })
        .collect();
    LFunction {
        name: name.to_string(),
        is_function: true,
        is_async: false,
        return_type_test: None,
        flow_line_zero: false,
        repl_result: false,
        params: Vec::new(),
        self_slot: None,
        locals,
        capture_sources: Vec::new(),
        capture_names: Vec::new(),
        local_count,
        temp_base: local_count,
        max_registers,
        copy_scratch_local: scratch,
        constants,
        names: Vec::new(),
        cleanups: Vec::new(),
        value_registers: std::collections::HashMap::new(),
        insts,
        labels,
        entry: LabelId(0),
        block_spans: Vec::new(),
        list_descs: Vec::new(),
        map_descs: Vec::new(),
        attr_descs: Vec::new(),
        index_descs: Vec::new(),
        slice_descs: Vec::new(),
        format_descs: Vec::new(),
        calls: Vec::new(),
        methods: Vec::new(),
        assigns: Vec::new(),
        patterns: Vec::new(),
        constructs: Vec::new(),
        variant_heads: Vec::new(),
        raises: Vec::new(),
        binding_targets: Vec::new(),
        for_descs: Vec::new(),
        finally_descs: Vec::new(),
        exception_table: Vec::new(),
        try_states: Vec::new(),
        awaits: Vec::new(),
        inline_ranges: Vec::new(),
    }
}

fn peephole_labels(targets: &[u32]) -> Vec<LirLabel> {
    targets
        .iter()
        .enumerate()
        .map(|(index, &target)| LirLabel {
            id: LabelId(index as u32),
            target,
        })
        .collect()
}

fn peephole_inst(
    op: CoreOp,
    a: LirOperand,
    b: LirOperand,
    c: LirOperand,
    target: Option<LabelId>,
) -> LirInst {
    LirInst::new(op, a, b, c, target, Line::new(1))
}

fn peephole_facts() -> crate::opt::PeepholeFacts {
    crate::opt::PeepholeFacts {
        value_classes: std::collections::HashMap::new(),
        captured_locals: Vec::new(),
        scalar_locals: std::collections::HashSet::new(),
        forwardable_loads: Vec::new(),
    }
}

fn optimize_hand_lir(function: &mut LFunction) {
    verify_lir_function(function).expect("hand-built peephole fixture must verify");
    let facts = peephole_facts();
    crate::opt::optimize(function, &facts);
    verify_lir_function(function).expect("optimized peephole fixture must verify");
}

fn has_clone_scratch_copy(function: &LFunction, src: Register, scratch: LocalId) -> bool {
    function.insts.windows(2).any(|pair| {
        pair[0].op == CoreOp::StoreLocal
            && pair[0].a == LirOperand::Local(scratch)
            && pair[0].b == LirOperand::Register(src)
            && pair[1].op == CoreOp::LoadLocal
            && pair[1].b == LirOperand::Local(scratch)
    })
}

fn has_load_from_local(function: &LFunction, dst: Register, local: LocalId) -> bool {
    function.insts.iter().any(|inst| {
        inst.op == CoreOp::LoadLocal
            && inst.a == LirOperand::Register(dst)
            && inst.b == LirOperand::Local(local)
    })
}

fn references_local_operand(function: &LFunction, local: LocalId) -> bool {
    function
        .insts
        .iter()
        .any(|inst| [inst.a, inst.b, inst.c].contains(&LirOperand::Local(local)))
}

#[test]
fn rule_0f_rewrites_straight_line_clone_of_local_load() {
    let mut function = peephole_lir(
        "straight_clone",
        2,
        6,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(2),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(2),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(5),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(5),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        !references_local_operand(&function, LocalId(1)),
        "straight-line safe clone should be rewritten away from the scratch local: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_clobber_in_else_block_laid_out_after_clone() {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "else_clobber",
        2,
        6,
        Some(LocalId(1)),
        vec![Value::int(99)],
        peephole_labels(&[0, 7, 3]),
        vec![
            // producer: src = local L
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadFalse,
                LirOperand::Register(3),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::JumpIfFalse,
                LirOperand::Register(3),
                LirOperand::None,
                LirOperand::None,
                Some(LabelId(1)),
            ),
            // clone site in the merge block, laid out before the else block
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            // else block: clobbers L, then jumps back to the merge clone
            peephole_inst(
                CoreOp::LoadConst,
                LirOperand::Register(4),
                LirOperand::Const(ConstId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(0)),
                LirOperand::Register(4),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Jump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(LabelId(2)),
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "rule_0f must not read L at the clone site when the else path clobbers it: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when the else path clobbers L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_clobber_after_clone_on_loop_backedge_to_clone() {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "loop_clobber",
        2,
        6,
        Some(LocalId(1)),
        vec![Value::int(99)],
        peephole_labels(&[0, 1]),
        vec![
            // producer outside the loop
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            // loop header clone; the body after it clobbers L and loops back
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadConst,
                LirOperand::Register(4),
                LirOperand::Const(ConstId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(0)),
                LirOperand::Register(4),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoopJump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(LabelId(1)),
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "rule_0f must not rewrite the clone when a loop back-edge reaches it after clobbering L: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain across the loop back-edge clobber: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_clobber_in_exception_handler_reaching_clone() {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "handler_clobber",
        2,
        8,
        Some(LocalId(1)),
        vec![Value::int(99)],
        peephole_labels(&[0, 6, 2]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            // Protected instruction (range 1..2): may transfer to the handler.
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(4),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            // Handler laid out after the clone: clobber L, then jump to clone.
            peephole_inst(
                CoreOp::LoadConst,
                LirOperand::Register(4),
                LirOperand::Const(ConstId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(0)),
                LirOperand::Register(4),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Jump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(LabelId(2)),
            ),
        ],
    );
    function.try_states.push(TryStateMeta {
        id: LirTryId(0),
        handler: LabelId(1),
        landing: LabelId(2),
        catch_register: 4,
        waterline: 8,
    });
    function.exception_table.push(LirExceptionHandler {
        start: 1,
        end: 2,
        target: LabelId(1),
        action: LirHandlerAction::Catch,
        try_id: LirTryId(0),
        waterline: 8,
    });
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "rule_0f must account for handler paths that clobber L before rejoining the clone: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when an exception path clobbers L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_for_next_item_local_clobber() {
    let dst = 8;
    let src = 2;
    let mut function = peephole_lir(
        "for_next_clobber",
        2,
        10,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0, 6]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::ForNext,
                LirOperand::Register(4),
                LirOperand::ForDesc(0),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::ReturnNone,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function.for_descs.push(ForDesc::IterNext {
        item: 0,
        done: LabelId(1),
        backedge_safepoint: false,
        clear: None,
    });
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "FOR_NEXT writing the item into local L must count as a clobber: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when FOR_NEXT clobbers L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rewrites_when_loop_backedge_reloads_producer() {
    // The producer is the loop header, so every iteration reloads L into
    // src before the clone. A body clobber after the clone is harmless.
    let mut function = peephole_lir(
        "loop_reload",
        3,
        8,
        Some(LocalId(2)),
        vec![Value::int(99)],
        peephole_labels(&[0, 0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(3),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(2)),
                LirOperand::Register(3),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(6),
                LirOperand::Local(LocalId(2)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(2),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(6),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadConst,
                LirOperand::Register(5),
                LirOperand::Const(ConstId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(0)),
                LirOperand::Register(5),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoopJump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(LabelId(1)),
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        !references_local_operand(&function, LocalId(2)),
        "a loop back-edge that reloads the producer should still allow the clone rewrite: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_store_global_source_local_clobber() {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "store_global_clobber",
        2,
        6,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreGlobal,
                LirOperand::Global(GlobalSlot(0)),
                LirOperand::Register(0),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "STORE_GLOBAL consumes/clears its source register; rule_0f must not read L after it: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when STORE_GLOBAL consumes local L: {:#?}",
        function.insts
    );
}

fn handler_clear_fixture(
    name: &str,
    handler_waterline: Register,
    inline_range: Option<InlineCleanupRange>,
) -> LFunction {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        name,
        2,
        8,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0, 6, 2]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            // Protected instruction (range 1..2) that may transfer to the handler.
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(4),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            // Handler only jumps back to the clone; clearing comes from the
            // exception transfer itself, not from a handler instruction.
            peephole_inst(
                CoreOp::Jump,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                Some(LabelId(2)),
            ),
        ],
    );
    function.try_states.push(TryStateMeta {
        id: LirTryId(0),
        handler: LabelId(1),
        landing: LabelId(2),
        catch_register: 4,
        waterline: handler_waterline,
    });
    function.exception_table.push(LirExceptionHandler {
        start: 1,
        end: 2,
        target: LabelId(1),
        action: LirHandlerAction::Catch,
        try_id: LirTryId(0),
        waterline: handler_waterline,
    });
    if let Some(range) = inline_range {
        function.inline_ranges.push(range);
    }
    function
}

#[test]
fn rule_0f_rejects_handler_waterline_local_clear() {
    let mut function = handler_clear_fixture("handler_waterline_clear", 0, None);
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, 5, LocalId(0)),
        "entering a handler with a low waterline clears local L before the clone rejoins: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, 2, LocalId(1)),
        "the scratch clone must remain when handler waterline clears L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_inline_range_clear_on_error_edge() {
    let mut function = handler_clear_fixture(
        "inline_clear_range",
        8,
        Some(InlineCleanupRange {
            start: 1,
            end: 2,
            clear: Watermark::new(0, 0),
            result_register: None,
            cleanup: None,
        }),
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, 5, LocalId(0)),
        "an active inline range clearing L before handler dispatch must block rule_0f: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, 2, LocalId(1)),
        "the scratch clone must remain when an inline range clears L on error: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_inline_range_result_register_clear_on_error_edge() {
    let mut function = handler_clear_fixture(
        "inline_result_register",
        8,
        Some(InlineCleanupRange {
            start: 1,
            end: 2,
            clear: Watermark::new(4, 4),
            result_register: Some(0),
            cleanup: None,
        }),
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, 5, LocalId(0)),
        "an inline range clearing local L via result_register must block rule_0f: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, 2, LocalId(1)),
        "the scratch clone must remain when result_register clears L on error: {:#?}",
        function.insts
    );
}

fn optimize_hand_lir_with_facts(
    function: &mut LFunction,
    facts: &crate::opt::PeepholeFacts,
) {
    verify_lir_function(function).expect("hand-built peephole fixture must verify");
    crate::opt::optimize(function, facts);
    verify_lir_function(function).expect("optimized peephole fixture must verify");
}

#[test]
fn rule_0f_rejects_test_pattern_variant_binding_local_clobber() {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "test_pattern_local_clobber",
        2,
        6,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            // A valid enum-variant pattern whose field binds the tracked local
            // on a successful match (the bind-only pattern is covered by the
            // temp-binding test below).
            peephole_inst(
                CoreOp::TestPattern,
                LirOperand::PatternDesc(0),
                LirOperand::Register(4),
                LirOperand::Register(3),
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function.names = vec![
        "Shape".to_string(),
        "Circle".to_string(),
        "radius".to_string(),
    ];
    function.patterns.push(PatternDesc::Variant {
        root: PatternHeadRoot::Undefined(NameId(0)),
        head: Vec::new(),
        variant: NameId(1),
        fields: vec![(
            NameId(2),
            PatternDesc::Bind(LirBindingTarget::Register(0)),
        )],
        resolved_head: None,
    });
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "TEST_PATTERN binding local L on match must count as a clobber: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when TEST_PATTERN clobbers L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_construct_prepare_head_variant_selected_local_clobber() {
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "prepare_head_local_clobber",
        2,
        6,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Construct,
                LirOperand::Register(3),
                LirOperand::ConstructDesc(0),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function.names = vec!["Marker".to_string()];
    function.constructs.push(ConstructDesc::PrepareHead {
        head: LirValue::Reg(4),
        name: NameId(0),
        variant_selected: 0,
    });
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "CONSTRUCT PrepareHead writing variant_selected into local L must count as a clobber: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when PrepareHead writes L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_clear_temps_range_local_clobber() {
    let dst = 6;
    let src = 3;
    let mut function = peephole_lir(
        "clear_temps_range_local_clobber",
        3,
        8,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(2)),
                LirOperand::None,
                None,
            ),
            // Clears 0..3, which includes local 2 without naming it as base.
            peephole_inst(
                CoreOp::ClearTemps,
                LirOperand::Register(0),
                LirOperand::Register(3),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(2)),
        "CLEAR_TEMPS clearing local L inside its range must count as a clobber: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when CLEAR_TEMPS clears L: {:#?}",
        function.insts
    );
}

fn for_next_clobber_fixture(name: &str, desc: ForDesc) -> LFunction {
    let mut function = peephole_lir(
        name,
        2,
        12,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0, 6]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(2),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::ForNext,
                LirOperand::Register(4),
                LirOperand::ForDesc(0),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(2),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(9),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(9),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::ReturnNone,
                LirOperand::None,
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function.for_descs.push(desc);
    function
}

#[test]
fn rule_0f_rejects_for_next_next_state_local_clobber() {
    let mut function = for_next_clobber_fixture(
        "for_next_next_state_clobber",
        ForDesc::RangeNext {
            item: 8,
            next_state: 0,
            done: LabelId(1),
            backedge_safepoint: false,
            clear: None,
        },
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, 9, LocalId(0)),
        "FOR_NEXT writing next_state into local L must count as a clobber: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, 2, LocalId(1)),
        "the scratch clone must remain when FOR_NEXT writes next_state into L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_for_next_clear_watermark_local_clobber() {
    let mut function = for_next_clobber_fixture(
        "for_next_clear_watermark_clobber",
        ForDesc::IterNext {
            item: 8,
            done: LabelId(1),
            backedge_safepoint: false,
            clear: Some(Watermark::new(0, 2)),
        },
    );
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, 9, LocalId(0)),
        "FOR_NEXT clear watermark covering local L must count as a clobber: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, 2, LocalId(1)),
        "the scratch clone must remain when the FOR_NEXT clear watermark covers L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0f_rejects_test_pattern_binding_temp_source_clobber() {
    // A descriptor binding can target a temporary register too. TEST_PATTERN
    // overwriting the tracked source temp after its LOAD_LOCAL producer means
    // the clone must keep reading the temp instead of reloading the local.
    let dst = 5;
    let src = 2;
    let mut function = peephole_lir(
        "test_pattern_temp_source_clobber",
        2,
        6,
        Some(LocalId(1)),
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(src),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::TestPattern,
                LirOperand::PatternDesc(0),
                LirOperand::Register(3),
                LirOperand::Register(4),
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(1)),
                LirOperand::Register(src),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(dst),
                LirOperand::Local(LocalId(1)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::LoadNone,
                LirOperand::Register(1),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(dst),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function
        .patterns
        .push(PatternDesc::Bind(LirBindingTarget::Register(src)));
    optimize_hand_lir(&mut function);
    assert!(
        !has_load_from_local(&function, dst, LocalId(0)),
        "TEST_PATTERN binding the tracked source temp must block rule_0f: {:#?}",
        function.insts
    );
    assert!(
        has_clone_scratch_copy(&function, src, LocalId(1)),
        "the scratch clone must remain when TEST_PATTERN overwrites the source temp: {:#?}",
        function.insts
    );
}

#[test]
fn rule_1_rejects_test_pattern_local_clobber() {
    let mut function = peephole_lir(
        "rule_1_test_pattern_clobber",
        2,
        6,
        None,
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(2),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::TestPattern,
                LirOperand::PatternDesc(0),
                LirOperand::Register(3),
                LirOperand::Register(4),
                None,
            ),
            peephole_inst(
                CoreOp::Add,
                LirOperand::Register(5),
                LirOperand::Register(2),
                LirOperand::Register(4),
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(5),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function
        .patterns
        .push(PatternDesc::Bind(LirBindingTarget::Register(0)));
    let mut facts = peephole_facts();
    facts.forwardable_loads = vec![0];
    optimize_hand_lir_with_facts(&mut function, &facts);
    assert!(
        has_load_from_local(&function, 2, LocalId(0)),
        "rule_1 must not forward a load of L across a TEST_PATTERN that binds L: {:#?}",
        function.insts
    );
    let add = function
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::Add)
        .expect("add");
    assert_eq!(
        add.b,
        LirOperand::Register(2),
        "rule_1 must keep reading the loaded temp instead of the rebound local: {:#?}",
        function.insts
    );
}

#[test]
fn rule_2_rejects_test_pattern_local_clobber() {
    let mut function = peephole_lir(
        "rule_2_test_pattern_clobber",
        2,
        7,
        None,
        vec![Value::int(7)],
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadConst,
                LirOperand::Register(2),
                LirOperand::Const(ConstId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::StoreLocal,
                LirOperand::Local(LocalId(0)),
                LirOperand::Register(2),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::TestPattern,
                LirOperand::PatternDesc(0),
                LirOperand::Register(3),
                LirOperand::Register(4),
                None,
            ),
            peephole_inst(
                CoreOp::Add,
                LirOperand::Register(5),
                LirOperand::Register(2),
                LirOperand::Register(4),
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(5),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function.value_registers.insert(ValueId(0), 2);
    function
        .patterns
        .push(PatternDesc::Bind(LirBindingTarget::Register(0)));
    let mut facts = peephole_facts();
    facts.value_classes.insert(ValueId(0), ValueClass::Scalar);
    optimize_hand_lir_with_facts(&mut function, &facts);
    assert_eq!(
        function.insts[0].a,
        LirOperand::Register(2),
        "rule_2 must not fold the producer into L when TEST_PATTERN can overwrite it: {:#?}",
        function.insts
    );
    let add = function
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::Add)
        .expect("add");
    assert_eq!(
        add.b,
        LirOperand::Register(2),
        "rule_2 must keep reading the folded temp rather than the rebound local: {:#?}",
        function.insts
    );
}

#[test]
fn rule_m2_rejects_test_pattern_local_clobber() {
    let mut function = peephole_lir(
        "rule_m2_test_pattern_clobber",
        2,
        6,
        None,
        vec![Value::int(7)],
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadConst,
                LirOperand::Register(2),
                LirOperand::Const(ConstId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::TestPattern,
                LirOperand::PatternDesc(0),
                LirOperand::Register(3),
                LirOperand::Register(4),
                None,
            ),
            peephole_inst(
                CoreOp::MoveReg,
                LirOperand::Register(0),
                LirOperand::Register(2),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(0),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    function
        .patterns
        .push(PatternDesc::Bind(LirBindingTarget::Register(0)));
    optimize_hand_lir(&mut function);
    assert_eq!(
        function.insts[0].a,
        LirOperand::Register(2),
        "rule_m2 must not retarget the producer into L across a TEST_PATTERN binding L: {:#?}",
        function.insts
    );
    assert!(
        function.insts.iter().any(|inst| {
            inst.op == CoreOp::MoveReg
                && inst.a == LirOperand::Register(0)
                && inst.b == LirOperand::Register(2)
        }),
        "the MOVE_REG into L must remain when TEST_PATTERN clobbers L: {:#?}",
        function.insts
    );
}

#[test]
fn rule_0g_rejects_clear_temps_range_temp_clobber() {
    let mut function = peephole_lir(
        "rule_0g_clear_temps_temp_clobber",
        2,
        6,
        None,
        Vec::new(),
        peephole_labels(&[0]),
        vec![
            peephole_inst(
                CoreOp::LoadLocal,
                LirOperand::Register(2),
                LirOperand::Local(LocalId(0)),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::ClearTemps,
                LirOperand::Register(2),
                LirOperand::Register(3),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::MoveReg,
                LirOperand::Register(4),
                LirOperand::Register(2),
                LirOperand::None,
                None,
            ),
            peephole_inst(
                CoreOp::Return,
                LirOperand::Register(4),
                LirOperand::None,
                LirOperand::None,
                None,
            ),
        ],
    );
    optimize_hand_lir(&mut function);
    assert!(
        function.insts.iter().any(|inst| {
            inst.op == CoreOp::ClearTemps
                && inst.a == LirOperand::Register(2)
                && inst.b == LirOperand::Register(3)
        }),
        "rule_0g must not rewrite a CLEAR_TEMPS range operand that clears the temp: {:#?}",
        function.insts
    );
    assert!(
        function.insts.iter().any(|inst| {
            inst.op == CoreOp::LoadLocal
                && inst.a == LirOperand::Register(2)
                && inst.b == LirOperand::Local(LocalId(0))
        }),
        "the LOAD_LOCAL producer must remain when CLEAR_TEMPS clears its temp: {:#?}",
        function.insts
    );
}

