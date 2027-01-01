use super::super::test_support::*;
use super::*;
use crate::ssa::{BlockId, InstKind, Terminator, build_function, verify_function};
use crate::{ConstId, LocalDecl, LocalId, Operand, SlotRef, ValueClass, ValueId};
use levitas_core::value::Value;

#[test]
fn promotes_self_assignment_without_dangling_values() {
    // Repro from issue #232: `x = x` stores a LoadSlot result back into the
    // local, so the load replacement chain must be resolved transitively before
    // the defining LoadSlot instructions are removed.
    let source = "function _f() {\n  x = 5\n  x = x\n  return x\n}\n";
    let stmts: Vec<levitas_syntax::ast::Stmt> =
        levitas_syntax::parse_source(source).expect("parse");
    let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(&stmts)
        .into_iter()
        .collect();
    names.sort();
    let globals = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name, index as u16))
        .collect();
    let module = crate::ModuleContext {
        globals,
        ..Default::default()
    };
    let mut hir = crate::hir::from_ast::lower_program(
        &stmts,
        &module,
        crate::RootOptions::default(),
    )
    .expect("AST -> HIR");
    crate::passes::normalize_function(&mut hir);

    fn optimize_function_tree(hir: &crate::hir::HirFunction, optimized: &mut usize) {
        if hir.name == "_f" {
            let mut function = build_function(hir).expect("HIR -> SSA");
            assert_eq!(verify_function(&function), Ok(()));
            crate::ssa::opt::optimize_function(&mut function)
                .unwrap_or_else(|error| panic!("optimize failed for '_f': {error}"));
            assert_eq!(
                verify_function(&function),
                Ok(()),
                "optimized '_f' must verify"
            );
            assert!(function.blocks.iter().all(|block| block
                .insts
                .iter()
                .all(|inst| !matches!(
                    inst.kind,
                    InstKind::LoadSlot(SlotRef::Local(_))
                        | InstKind::StoreSlot {
                            slot: SlotRef::Local(_),
                            ..
                        }
                ))));
            *optimized += 1;
        }
        for child in &hir.children {
            optimize_function_tree(child, optimized);
        }
    }

    let mut optimized = 0;
    optimize_function_tree(&hir, &mut optimized);
    assert_eq!(optimized, 1, "expected to optimize '_f'");
}

#[test]
fn promotes_hidden_local_edge_args_with_resolved_values() {
    // The local is a compiler-hidden temporary so promotion across a
    // multi-predecessor join emits a block parameter and edge arguments. The
    // then-block stores a LoadSlot result of the same local (`x = x`), so the
    // raw end-value is a load result that promotion deletes; edge arguments must
    // be resolved through replacements before they are pushed.
    let mut f = test_function(vec![
        Value::Bool(true),
        Value::int(1),
        Value::int(2),
    ]);
    f.entry = BlockId(0);
    f.locals = vec![LocalDecl {
        name: "<temp>".into(),
    }];
    for value in 0..3 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![
        test_block(
            vec![],
            vec![test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1)],
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (BlockId(1), vec![]),
                else_target: (BlockId(2), vec![]),
            },
        ),
        test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Const(ConstId(1)),
                    },
                    vec![],
                    2,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(1)],
                    3,
                ),
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Value(ValueId(1)),
                    },
                    vec![],
                    4,
                ),
            ],
            Terminator::Jump(BlockId(3), vec![]),
        ),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(LocalId(0)),
                    value: Operand::Const(ConstId(2)),
                },
                vec![],
                5,
            )],
            Terminator::Jump(BlockId(3), vec![]),
        ),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                vec![ValueId(2)],
                6,
            )],
            Terminator::Return(Some(Operand::Value(ValueId(2)))),
        ),
    ];
    verify_ok(&f);

    let stats = optimize_scalars(&mut f);
    verify_ok(&f);
    assert_eq!(stats.locals_promoted, 1);
    assert_eq!(stats.block_params_added, 1);
    assert_eq!(
        f.blocks[1].term,
        Terminator::Jump(BlockId(3), vec![Operand::Const(ConstId(1))])
    );
    assert_eq!(
        f.blocks[2].term,
        Terminator::Jump(BlockId(3), vec![Operand::Const(ConstId(2))])
    );
}
