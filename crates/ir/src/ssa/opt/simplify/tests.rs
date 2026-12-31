use super::super::test_support::*;
use super::*;
use crate::ssa::{BlockId, InstKind, Terminator};
use crate::{
    CleanupId, CleanupPoint, ConstId, Line, LocalDecl, Operand, SlotRef, ValueClass, ValueId,
};
use levitas_core::ops::BinaryOp;
use levitas_core::value::Value;

#[test]
fn folds_and_propagates_scalar_constants_preserving_lines() {
    // constants: 1, 2, 0
    let mut f = test_function(vec![Value::int(1), Value::int(2), Value::int(0)]);
    f.entry = BlockId(0);
    for value in 0..4 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![test_block(
        vec![],
        vec![
            test_inst(
                InstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Const(ConstId(0)),
                    rhs: Operand::Const(ConstId(1)),
                },
                vec![ValueId(0)],
                10,
            ),
            test_inst(
                InstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                11,
            ),
            test_inst(
                InstKind::Binary {
                    op: BinaryOp::Div,
                    lhs: Operand::Const(ConstId(0)),
                    rhs: Operand::Const(ConstId(2)),
                },
                vec![ValueId(2)],
                12,
            ),
            test_inst(
                InstKind::Binary {
                    op: BinaryOp::Sub,
                    lhs: Operand::Const(ConstId(1)),
                    rhs: Operand::Const(ConstId(0)),
                },
                vec![ValueId(3)],
                13,
            ),
        ],
        Terminator::Return(Some(Operand::Value(ValueId(0)))),
    )];
    verify_ok(&f);

    let (folded, propagated) = fold_and_propagate_scalars(&mut f);
    verify_ok(&f);
    assert_eq!(folded, 3);
    assert!(propagated >= 1);

    // Add folded to Const at its original line, preserving the result id
    // and ownership class.
    let add = &f.blocks[0].insts[0];
    let InstKind::Const(add_const) = add.kind else {
        panic!("expected folded Add constant");
    };
    assert_eq!(add.results, vec![ValueId(0)]);
    assert_eq!(add.line, Line::new(10));
    assert_eq!(f.constants[add_const.index()], Value::int(3));
    assert_eq!(f.value_class(ValueId(0)), Some(ValueClass::Scalar));

    let truthy = &f.blocks[0].insts[1];
    let InstKind::Const(truthy_const) = truthy.kind else {
        panic!("expected folded Truthy constant");
    };
    assert_eq!(truthy.line, Line::new(11));
    assert_eq!(f.constants[truthy_const.index()], Value::Bool(true));

    // 1 / 0 remains a runtime Binary with its original line.
    let div = &f.blocks[0].insts[2];
    assert!(matches!(
        div.kind,
        InstKind::Binary {
            op: BinaryOp::Div,
            ..
        }
    ));
    assert_eq!(div.line, Line::new(12));

    let sub = &f.blocks[0].insts[3];
    let InstKind::Const(sub_const) = sub.kind else {
        panic!("expected folded Sub constant");
    };
    assert_eq!(f.constants[sub_const.index()], Value::int(1));
    assert_eq!(sub.line, Line::new(13));
    // Propagation forwards the folded constant into the Return while
    // keeping the folded definition alive for any remaining uses.
    assert_eq!(
        f.blocks[0].term,
        Terminator::Return(Some(Operand::Const(add_const)))
    );
}

#[test]
fn simplify_propagates_scalar_block_params_and_removes_dead_pure_ops() {
    let mut f = test_function(vec![Value::int(7)]);
    f.entry = BlockId(0);
    for value in 0..3 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![
        test_block(
            vec![],
            vec![test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1)],
            Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
        ),
        test_block(
            vec![ValueId(1)],
            vec![test_inst(
                InstKind::Truthy(Operand::Value(ValueId(1))),
                vec![ValueId(2)],
                2,
            )],
            Terminator::Return(Some(Operand::Value(ValueId(2)))),
        ),
    ];
    verify_ok(&f);

    let stats = simplify_function(&mut f);
    verify_ok(&f);
    assert_eq!(stats.scalar_params_forwarded, 1);
    assert_eq!(stats.constants_folded, 1);
    assert_eq!(stats.dead_insts_removed, 2);

    assert!(f.blocks[0].insts.is_empty());
    assert!(f.blocks[1].insts.is_empty());
    assert_eq!(f.blocks[1].params, Vec::new());
    assert_eq!(f.blocks[0].term, Terminator::Jump(BlockId(1), Vec::new()));
    let Terminator::Return(Some(Operand::Const(const_id))) = f.blocks[1].term else {
        panic!("expected folded truthy constant return");
    };
    assert_eq!(f.constants[const_id.index()], Value::Bool(true));
    // Constant table only grows; original constant is preserved.
    assert_eq!(f.constants[0], Value::int(7));
}

#[test]
fn never_propagates_owned_or_shared_values() {
    // Owned block parameter is not forwarded by scalar copy propagation.
    let mut owned = test_function(vec![]);
    owned.entry = BlockId(0);
    owned.params = vec![ValueId(0)];
    owned.annotate_value(ValueId(0), ValueClass::Owned);
    owned.annotate_value(ValueId(1), ValueClass::Owned);
    owned.blocks = vec![
        test_block(
            vec![ValueId(0)],
            vec![],
            Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
        ),
        test_block(
            vec![ValueId(1)],
            vec![test_inst(
                InstKind::Drop(Operand::Value(ValueId(1))),
                vec![],
                2,
            )],
            Terminator::Return(None),
        ),
    ];
    verify_ok(&owned);
    let stats = simplify_function(&mut owned);
    verify_ok(&owned);
    assert_eq!(stats.scalar_params_forwarded, 0);
    assert_eq!(owned.blocks[1].params, vec![ValueId(1)]);
    assert_eq!(
        owned.blocks[0].term,
        Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))])
    );
    assert!(matches!(
        owned.blocks[1].insts[0].kind,
        InstKind::Drop(Operand::Value(ValueId(1)))
    ));

    // SharedHandle block parameter is also never forwarded.
    let mut shared = test_function(vec![]);
    shared.entry = BlockId(0);
    shared.params = vec![ValueId(0)];
    shared.annotate_value(ValueId(0), ValueClass::SharedHandle);
    shared.annotate_value(ValueId(1), ValueClass::SharedHandle);
    shared.blocks = vec![
        test_block(
            vec![ValueId(0)],
            vec![],
            Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
        ),
        test_block(
            vec![ValueId(1)],
            vec![test_inst(
                InstKind::Drop(Operand::Value(ValueId(1))),
                vec![],
                2,
            )],
            Terminator::Return(None),
        ),
    ];
    verify_ok(&shared);
    let stats = simplify_function(&mut shared);
    verify_ok(&shared);
    assert_eq!(stats.scalar_params_forwarded, 0);
    assert_eq!(shared.blocks[1].params, vec![ValueId(1)]);
    assert!(matches!(
        shared.blocks[1].insts[0].kind,
        InstKind::Drop(Operand::Value(ValueId(1)))
    ));

    // An Owned constant result is not propagated into its uses.
    let mut owned_const = test_function(vec![Value::str("owned")]);
    owned_const.entry = BlockId(0);
    owned_const.annotate_value(ValueId(0), ValueClass::Owned);
    owned_const.annotate_value(ValueId(1), ValueClass::Owned);
    owned_const.blocks = vec![test_block(
        vec![],
        vec![
            test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1),
            test_inst(
                InstKind::Clone(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                2,
            ),
            test_inst(InstKind::Drop(Operand::Value(ValueId(1))), vec![], 2),
        ],
        Terminator::Return(Some(Operand::Value(ValueId(0)))),
    )];
    verify_ok(&owned_const);
    let stats = simplify_function(&mut owned_const);
    verify_ok(&owned_const);
    assert_eq!(stats.constant_uses_propagated, 0);
    assert_eq!(stats.dead_insts_removed, 0);
    assert_eq!(
        owned_const.blocks[0].term,
        Terminator::Return(Some(Operand::Value(ValueId(0))))
    );
    assert!(matches!(
        owned_const.blocks[0].insts[1].kind,
        InstKind::Clone(Operand::Value(ValueId(0)))
    ));
}

#[test]
fn dead_code_elimination_preserves_drops_cleanups_effects_and_clones() {
    let mut f = test_function(vec![Value::int(1), Value::int(2), Value::int(0)]);
    f.entry = BlockId(0);
    f.params = vec![ValueId(0)];
    f.cleanups = vec![CleanupPoint {
        line: Line::new(3),
        base: 0,
        end: 4,
    }];
    f.locals = vec![LocalDecl { name: "x".into() }];
    f.annotate_value(ValueId(0), ValueClass::Owned);
    for value in 1..=5 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![test_block(
        vec![ValueId(0)],
        vec![
            // Dead pure scalar constant and dead Truthy of a scalar load.
            test_inst(InstKind::Const(ConstId(0)), vec![ValueId(1)], 1),
            test_inst(
                InstKind::LoadSlot(SlotRef::Local(crate::LocalId(
                    0,
                ))),
                vec![ValueId(4)],
                1,
            ),
            test_inst(
                InstKind::Truthy(Operand::Value(ValueId(4))),
                vec![ValueId(2)],
                2,
            ),
            // Markers and ownership/effecting/erroring ops must survive.
            test_inst(InstKind::CleanupPoint(CleanupId(0)), vec![], 3),
            test_inst(InstKind::ClearRange { base: 0, end: 4 }, vec![], 3),
            test_inst(InstKind::Safepoint, vec![], 4),
            test_inst(InstKind::Clone(Operand::Const(ConstId(0))), vec![ValueId(3)], 4),
            test_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(crate::LocalId(0)),
                    value: Operand::Const(ConstId(1)),
                },
                vec![],
                5,
            ),
            test_inst(
                InstKind::Binary {
                    op: BinaryOp::Div,
                    lhs: Operand::Const(ConstId(0)),
                    rhs: Operand::Const(ConstId(2)),
                },
                vec![ValueId(5)],
                6,
            ),
            test_inst(InstKind::Drop(Operand::Value(ValueId(0))), vec![], 7),
        ],
        Terminator::Return(None),
    )];
    verify_ok(&f);

    let stats = simplify_function(&mut f);
    verify_ok(&f);
    assert_eq!(stats.dead_insts_removed, 2);
    assert_eq!(stats.constants_folded, 0);

    let insts = &f.blocks[0].insts;
    assert!(!insts.iter().any(|inst| inst.results.contains(&ValueId(1))));
    assert!(!insts.iter().any(|inst| inst.results.contains(&ValueId(2))));
    assert!(insts
        .iter()
        .any(|inst| matches!(inst.kind, InstKind::CleanupPoint(CleanupId(0)))));
    assert!(insts
        .iter()
        .any(|inst| matches!(inst.kind, InstKind::ClearRange { base: 0, end: 4 })));
    assert!(insts.iter().any(|inst| matches!(inst.kind, InstKind::Safepoint)));
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::Clone(Operand::Const(ConstId(0)))
    )));
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::LoadSlot(SlotRef::Local(crate::LocalId(0)))
    )));
    assert!(insts
        .iter()
        .any(|inst| matches!(inst.kind, InstKind::StoreSlot { .. })));
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::Binary {
            op: BinaryOp::Div,
            ..
        }
    )));
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::Drop(Operand::Value(ValueId(0)))
    )));
}

#[test]
fn adjacent_store_load_forwarding_only_elides_hidden_temp_locals() {
    let build = |local_name: &str| {
        let mut f = test_function(vec![Value::int(1)]);
        f.locals = vec![LocalDecl {
            name: local_name.into(),
        }];
        f.annotate_value(ValueId(0), ValueClass::Scalar);
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(crate::LocalId(0)),
                        value: Operand::Const(ConstId(0)),
                    },
                    vec![],
                    1,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(crate::LocalId(0))),
                    vec![ValueId(0)],
                    2,
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(0)))),
        )];
        f
    };

    // A source local's store must survive: its binding stays live for
    // the whole scope even when this is the only load, so drop/GC
    // timing remains observable.
    let mut source_local = build("x");
    assert_eq!(forward_adjacent_local_store_loads(&mut source_local), 0);
    assert_eq!(source_local.blocks[0].insts.len(), 2);
    assert_eq!(
        source_local.blocks[0].term,
        Terminator::Return(Some(Operand::Value(ValueId(0))))
    );

    // Compiler-generated `<...>` temps may be folded away.
    let mut hidden_temp = build("<temp:0:test>");
    assert_eq!(forward_adjacent_local_store_loads(&mut hidden_temp), 2);
    assert!(hidden_temp.blocks[0].insts.is_empty());
    assert_eq!(
        hidden_temp.blocks[0].term,
        Terminator::Return(Some(Operand::Const(ConstId(0))))
    );
}

#[test]
fn branch_simplification_selects_constant_target_and_prunes_unreachable() {
    let mut f = test_function(vec![Value::Bool(true), Value::int(5)]);
    f.entry = BlockId(0);
    f.annotate_value(ValueId(0), ValueClass::Scalar);
    f.blocks = vec![
        test_block(
            vec![],
            vec![test_inst(
                InstKind::Truthy(Operand::Const(ConstId(0))),
                vec![ValueId(0)],
                1,
            )],
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (BlockId(1), vec![]),
                else_target: (BlockId(2), vec![]),
            },
        ),
        test_block(
            vec![],
            vec![],
            Terminator::Return(Some(Operand::Const(ConstId(1)))),
        ),
        test_block(
            vec![],
            vec![],
            Terminator::Return(Some(Operand::Const(ConstId(1)))),
        ),
    ];
    verify_ok(&f);

    let stats = simplify_function(&mut f);
    verify_ok(&f);
    assert!(stats.branches_simplified >= 1);
    assert!(stats.unreachable_blocks_removed >= 1);
    assert!(stats.constants_folded >= 1);
    assert_eq!(f.blocks.len(), 2);
    assert_eq!(f.blocks[0].term, Terminator::Jump(BlockId(1), vec![]));
    assert_eq!(
        f.blocks[1].term,
        Terminator::Return(Some(Operand::Const(ConstId(1))))
    );
    assert_eq!(f.constants[1], Value::int(5));
}

#[test]
fn branch_simplification_preserves_linear_arguments() {
    let mut f = test_function(vec![Value::Bool(true)]);
    f.entry = BlockId(0);
    f.params = vec![ValueId(0)];
    f.annotate_value(ValueId(0), ValueClass::Owned);
    f.annotate_value(ValueId(1), ValueClass::Owned);
    f.blocks = vec![
        test_block(
            vec![ValueId(0)],
            vec![],
            Terminator::Branch {
                cond: Operand::Const(ConstId(0)),
                then_target: (BlockId(1), vec![Operand::Value(ValueId(0))]),
                else_target: (BlockId(2), vec![]),
            },
        ),
        test_block(
            vec![ValueId(1)],
            vec![test_inst(
                InstKind::Drop(Operand::Value(ValueId(1))),
                vec![],
                2,
            )],
            Terminator::Return(None),
        ),
        test_block(vec![], vec![], Terminator::Return(None)),
    ];
    verify_ok(&f);

    let stats = simplify_function(&mut f);
    verify_ok(&f);
    assert_eq!(stats.branches_simplified, 0);
    assert!(matches!(f.blocks[0].term, Terminator::Branch { .. }));
    assert_eq!(f.blocks.len(), 3);
}

#[test]
fn does_not_fold_time_dependent_now_builtin() {
    let mut f = test_function(vec![
        Value::BuiltinRef("now"),
        Value::BuiltinRef("abs"),
        Value::int(-3),
    ]);
    f.entry = BlockId(0);
    for value in 0..2 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![test_block(
        vec![],
        vec![
            test_inst(
                InstKind::Call {
                    callee: Operand::Const(ConstId(0)),
                    args: vec![],
                    kwargs: vec![],
                },
                vec![ValueId(0)],
                31,
            ),
            test_inst(
                InstKind::Call {
                    callee: Operand::Const(ConstId(1)),
                    args: vec![Operand::Const(ConstId(2))],
                    kwargs: vec![],
                },
                vec![ValueId(1)],
                32,
            ),
        ],
        Terminator::Return(Some(Operand::Value(ValueId(1)))),
    )];
    verify_ok(&f);
    let (folded, _) = fold_and_propagate_scalars(&mut f);
    verify_ok(&f);
    assert_eq!(folded, 1);
    assert!(matches!(f.blocks[0].insts[0].kind, InstKind::Call { .. }));
    assert_eq!(f.blocks[0].insts[0].line, Line::new(31));
    let InstKind::Const(const_id) = f.blocks[0].insts[1].kind else {
        panic!("expected folded abs constant");
    };
    assert_eq!(f.constants[const_id.index()], Value::int(3));
}
