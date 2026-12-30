use super::*;
use levitas_core::value::Value;

fn func(name: &str) -> CFunction {
    let mut function = CFunction::new(name);
    function.constants = vec![Value::None, Value::Bool(true)];
    function.names = vec!["x".into(), "Point".into()];
    function
}

fn reachable_block(params: Vec<ValueId>, insts: Vec<Inst>, term: Terminator) -> Block {
    Block::new(params, insts, term)
}

fn verify_ok(function: &CFunction) {
    assert_eq!(verify_function(function), Ok(()));
}

fn verify_err(function: &CFunction) -> Vec<VerifyError> {
    verify_function(function).expect_err("expected verification failure")
}

#[test]
fn accepts_minimal_owned_function() {
    let mut function = func("minimal");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.blocks = vec![reachable_block(
        vec![ValueId(0)],
        vec![
            Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(1)], Line::new(1)),
            Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(1),
            ),
        ],
        Terminator::Return(Some(Operand::Value(ValueId(1)))),
    )];
    verify_ok(&function);
}

#[test]
fn accepts_block_parameters_at_joins() {
    let mut function = func("join");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.annotate_value(ValueId(2), ValueClass::Scalar);
    function.annotate_value(ValueId(3), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            vec![ValueId(0)],
            Vec::new(),
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (BlockId(1), vec![Operand::Value(ValueId(0))]),
                else_target: (BlockId(2), vec![Operand::Value(ValueId(0))]),
            },
        ),
        reachable_block(
            vec![ValueId(1)],
            Vec::new(),
            Terminator::Jump(BlockId(3), vec![Operand::Value(ValueId(1))]),
        ),
        reachable_block(
            vec![ValueId(2)],
            Vec::new(),
            Terminator::Jump(BlockId(3), vec![Operand::Value(ValueId(2))]),
        ),
        reachable_block(
            vec![ValueId(3)],
            Vec::new(),
            Terminator::Return(Some(Operand::Value(ValueId(3)))),
        ),
    ];
    verify_ok(&function);
}

#[test]
fn rejects_duplicate_definition() {
    let mut function = func("duplicate");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![reachable_block(
        Vec::new(),
        vec![
            Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(1)),
            Inst::new(
                InstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(0)],
                Line::new(1),
            ),
        ],
        Terminator::Return(None),
    )];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::DuplicateDefinition(ValueId(0))));
}

#[test]
fn rejects_use_not_dominated() {
    let mut function = func("dominance");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.annotate_value(ValueId(2), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Const(ConstId(1)),
                vec![ValueId(0)],
                Line::new(1),
            )],
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (BlockId(1), Vec::new()),
                else_target: (BlockId(2), Vec::new()),
            },
        ),
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                Line::new(2),
            )],
            Terminator::Jump(BlockId(3), Vec::new()),
        ),
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Truthy(Operand::Value(ValueId(1))),
                vec![ValueId(2)],
                Line::new(3),
            )],
            Terminator::Jump(BlockId(3), Vec::new()),
        ),
        reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
    ];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::UseNotDominated {
        value: ValueId(1),
        def_block: BlockId(1),
        use_block: BlockId(2),
    }));
}

#[test]
fn rejects_use_before_definition_in_same_block() {
    let mut function = func("order");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.blocks = vec![reachable_block(
        Vec::new(),
        vec![
            Inst::new(
                InstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                Line::new(1),
            ),
            Inst::new(InstKind::Const(ConstId(1)), vec![ValueId(0)], Line::new(1)),
        ],
        Terminator::Return(None),
    )];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::UseBeforeDefinition {
        value: ValueId(0),
        block: BlockId(0),
    }));
}

#[test]
fn rejects_block_param_arity_mismatch_and_invalid_target() {
    let mut function = func("arity");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            Vec::new(),
            Vec::new(),
            Terminator::Jump(BlockId(1), Vec::new()),
        ),
        reachable_block(
            vec![ValueId(0)],
            Vec::new(),
            Terminator::Jump(BlockId(9), Vec::new()),
        ),
    ];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::BlockParamArityMismatch {
        from: BlockId(0),
        target: BlockId(1),
        expected: 1,
        found: 0,
    }));
    assert!(errors.contains(&VerifyError::InvalidTerminatorTarget {
        block: BlockId(1),
        target: BlockId(9),
    }));
}

#[test]
fn rejects_unreachable_block() {
    let mut function = func("unreachable");
    function.entry = BlockId(0);
    function.blocks = vec![
        reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
        reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
    ];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::UnreachableBlock(BlockId(1))));
}

#[test]
fn rejects_owned_value_without_consumption() {
    let mut function = func("owned");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.blocks = vec![reachable_block(
        vec![ValueId(0)],
        Vec::new(),
        Terminator::Return(None),
    )];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::LinearValueUnconsumed {
        value: ValueId(0),
        block: BlockId(0),
    }));
}

#[test]
fn rejects_linear_use_after_drop() {
    let mut function = func("after_drop");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.annotate_value(ValueId(1), ValueClass::Owned);
    function.blocks = vec![reachable_block(
        vec![ValueId(0)],
        vec![
            Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(1),
            ),
            Inst::new(
                InstKind::Clone(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                Line::new(2),
            ),
            Inst::new(
                InstKind::Drop(Operand::Value(ValueId(1))),
                Vec::new(),
                Line::new(2),
            ),
        ],
        Terminator::Return(None),
    )];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::LinearUseAfterConsume {
        value: ValueId(0),
        block: BlockId(0),
    }));
}

#[test]
fn accepts_ownership_split_across_branches() {
    let mut function = func("branch_drop");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.blocks = vec![
        reachable_block(
            vec![ValueId(0)],
            Vec::new(),
            Terminator::Branch {
                cond: Operand::Const(ConstId(1)),
                then_target: (BlockId(1), Vec::new()),
                else_target: (BlockId(2), Vec::new()),
            },
        ),
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(2),
            )],
            Terminator::Return(None),
        ),
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(3),
            )],
            Terminator::Return(None),
        ),
    ];
    verify_ok(&function);
}

#[test]
fn rejects_missing_drop_on_one_branch() {
    let mut function = func("branch_missing");
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.blocks = vec![
        reachable_block(
            vec![ValueId(0)],
            Vec::new(),
            Terminator::Branch {
                cond: Operand::Const(ConstId(1)),
                then_target: (BlockId(1), Vec::new()),
                else_target: (BlockId(2), Vec::new()),
            },
        ),
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(2),
            )],
            Terminator::Return(None),
        ),
        reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
    ];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::LinearValueUnconsumed {
        value: ValueId(0),
        block: BlockId(2),
    }));
}

#[test]
fn accepts_await_resume_and_drop_after_suspension() {
    let mut function = func("await");
    function.is_async = true;
    function.entry = BlockId(0);
    function.params = vec![ValueId(0)];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            vec![ValueId(0)],
            Vec::new(),
            Terminator::Await {
                task: Operand::Value(ValueId(0)),
                resume: (BlockId(1), ValueId(1)),
                error_edge: None,
                line: Line::new(4),
            },
        ),
        reachable_block(
            vec![ValueId(1)],
            vec![Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(5),
            )],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        ),
    ];
    verify_ok(&function);
}

#[test]
fn rejects_await_resume_shape() {
    let mut function = func("await_bad");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            Vec::new(),
            Vec::new(),
            Terminator::Await {
                task: Operand::Const(ConstId(0)),
                resume: (BlockId(1), ValueId(5)),
                error_edge: None,
                line: Line::new(1),
            },
        ),
        reachable_block(vec![ValueId(0)], Vec::new(), Terminator::Return(None)),
    ];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::AwaitResumeParamMismatch {
        block: BlockId(0),
        expected: ValueId(0),
        found: ValueId(5),
    }));
}

#[test]
fn accepts_and_checks_error_edges() {
    let mut function = func("errors");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            Vec::new(),
            vec![
                Inst::new(
                    InstKind::Binary {
                        op: levitas_core::ops::BinaryOp::Add,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    vec![ValueId(0)],
                    Line::new(1),
                )
                .with_error_edge(BlockId(1)),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(0)))),
        ),
        reachable_block(vec![ValueId(1)], Vec::new(), Terminator::Return(None)),
    ];
    verify_ok(&function);

    // A non-throwing op may not carry an error edge.
    function.blocks[0].insts[0].kind = InstKind::Const(ConstId(0));
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::ErrorEdgeOnNonThrowingOp {
        block: BlockId(0),
        inst: 0,
    }));

    // A landing block must have one error parameter.
    function.blocks[0].insts[0].kind = InstKind::Truthy(Operand::Const(ConstId(0)));
    function.blocks[0].insts[0].results.clear();
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::WrongResultCount {
        block: BlockId(0),
        inst: 0,
        expected: 1,
        found: 0,
    }));
    assert!(errors.contains(&VerifyError::ErrorEdgeOnNonThrowingOp {
        block: BlockId(0),
        inst: 0,
    }));
}

#[test]
fn rejects_bad_store_target_and_table_refs() {
    let mut function = func("refs");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.locals.clear();
    function.captures.clear();
    function.cleanups.clear();
    function.patterns.clear();
    function.params = Vec::new();
    function.blocks = vec![reachable_block(
        Vec::new(),
        vec![
            Inst::new(InstKind::Const(ConstId(29)), vec![ValueId(0)], Line::new(1)),
            Inst::new(
                InstKind::StoreSlot {
                    slot: SlotRef::Import {
                        slot: ImportSlot(0),
                        name: NameId(9),
                    },
                    value: Operand::Value(ValueId(0)),
                },
                Vec::new(),
                Line::new(1),
            ),
            Inst::new(
                InstKind::CleanupPoint(CleanupId(4)),
                Vec::new(),
                Line::new(1),
            ),
            Inst::new(
                InstKind::ClearRange { base: 5, end: 2 },
                Vec::new(),
                Line::new(1),
            ),
            Inst::new(
                InstKind::GetAttr {
                    base: Operand::Value(ValueId(0)),
                    attr: NameId(8),
                    export: None,
                },
                vec![ValueId(0)],
                Line::new(1),
            ),
        ],
        Terminator::Return(None),
    )];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::ConstantOutOfRange(ConstId(29))));
    assert!(errors.contains(&VerifyError::NameOutOfRange(NameId(9))));
    assert!(errors.contains(&VerifyError::CleanupOutOfRange(CleanupId(4))));
    assert!(errors.contains(&VerifyError::InvalidClearRange {
        block: BlockId(0),
        inst: 3,
        base: 5,
        end: 2,
    }));
    assert!(errors.contains(&VerifyError::InvalidStoreTarget {
        block: BlockId(0),
        inst: 1,
        slot: SlotRef::Import {
            slot: ImportSlot(0),
            name: NameId(9),
        },
    }));
}

#[test]
fn rejects_drop_of_scalar_or_const() {
    let mut function = func("drop");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![reachable_block(
        Vec::new(),
        vec![
            Inst::new(InstKind::Const(ConstId(0)), vec![ValueId(0)], Line::new(1)),
            Inst::new(
                InstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(1),
            ),
            Inst::new(
                InstKind::Drop(Operand::Const(ConstId(0))),
                Vec::new(),
                Line::new(1),
            ),
        ],
        Terminator::Return(None),
    )];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::DropOfNonLinearValue {
        block: BlockId(0),
        inst: 1,
        value: ValueId(0),
        class: ValueClass::Scalar,
    }));
    assert!(errors.contains(&VerifyError::DropOfConstant {
        block: BlockId(0),
        inst: 2,
        value: ConstId(0),
    }));
}

#[test]
fn loop_backedge_requires_safepoint() {
    let mut function = func("loop");
    function.entry = BlockId(0);
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.blocks = vec![
        reachable_block(
            Vec::new(),
            vec![Inst::new(
                InstKind::Const(ConstId(1)),
                vec![ValueId(0)],
                Line::new(1),
            )],
            Terminator::Jump(BlockId(1), Vec::new()),
        ),
        reachable_block(
            Vec::new(),
            Vec::new(),
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (BlockId(2), Vec::new()),
                else_target: (BlockId(3), Vec::new()),
            },
        ),
        reachable_block(
            Vec::new(),
            Vec::new(),
            Terminator::Jump(BlockId(1), Vec::new()),
        ),
        reachable_block(Vec::new(), Vec::new(), Terminator::Return(None)),
    ];
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::MissingLoopSafepoint { block: BlockId(2) }));

    function.blocks[2]
        .insts
        .push(Inst::new(InstKind::Safepoint, Vec::new(), Line::new(3)));
    verify_ok(&function);
}

#[test]
fn checks_extended_operations_and_param_bound_indices() {
    let mut function = func("extended");
    function.param_decls = vec![ParamDecl {
        name: "x".into(),
        local: LocalId(0),
        has_default: true,
        default: None,
    }];
    function.locals = vec![crate::LocalDecl { name: "iter".into() }];
    function.entry = BlockId(0);
    let classes = [
        (0, ValueClass::Scalar),
        (1, ValueClass::Owned),
        (2, ValueClass::Scalar),
        (3, ValueClass::Scalar),
        (4, ValueClass::Scalar),
        (5, ValueClass::Scalar),
        (6, ValueClass::Scalar),
        (7, ValueClass::Scalar),
    ];
    for (id, class) in classes {
        function.annotate_value(ValueId(id), class);
    }
    function.blocks = vec![reachable_block(
        Vec::new(),
        vec![
            Inst::new(InstKind::ParamBound(0), vec![ValueId(0)], Line::new(1)),
            Inst::new(InstKind::ValidateMapKey(Operand::Const(ConstId(0))), Vec::new(), Line::new(2)),
            Inst::new(InstKind::ValidateEnumerate(Operand::Const(ConstId(0))), Vec::new(), Line::new(2)),
            Inst::new(InstKind::IterPrepare { iter: Operand::Const(ConstId(0)), slot: LocalId(0) }, Vec::new(), Line::new(3)),
            Inst::new(InstKind::IterNext { slot: LocalId(0) }, vec![ValueId(1), ValueId(2)], Line::new(3)),
            Inst::new(InstKind::Drop(Operand::Value(ValueId(1))), Vec::new(), Line::new(3)),
            Inst::new(InstKind::RangePrepare { start: Operand::Const(ConstId(0)), stop: Operand::Const(ConstId(0)), step: None }, vec![ValueId(3)], Line::new(4)),
            Inst::new(InstKind::RangeNext { state: Operand::Value(ValueId(3)) }, vec![ValueId(4), ValueId(5), ValueId(6)], Line::new(4)),
            Inst::new(InstKind::LoadUndefined(NameId(0)), vec![ValueId(7)], Line::new(5)),
            Inst::new(InstKind::Raise { kind: NameId(0), message: NameId(1) }, Vec::new(), Line::new(6)),
        ],
        Terminator::Return(None),
    )];
    verify_ok(&function);

    function.blocks[0].insts[0] = Inst::new(InstKind::ParamBound(9), vec![ValueId(0)], Line::new(1));
    function.blocks[0].insts[3] = Inst::new(InstKind::IterPrepare { iter: Operand::Const(ConstId(0)), slot: LocalId(4) }, Vec::new(), Line::new(3));
    function.names.push("extra".into());
    function.blocks[0].insts.push(Inst::new(
        InstKind::Construct {
            head: ConstructHead::Dotted {
                head: Operand::Const(ConstId(0)),
                variant_selected: Operand::Const(ConstId(0)),
                variant: NameId(9),
            },
            fields: vec![(NameId(8), Operand::Const(ConstId(0)))],
        },
        vec![ValueId(0)],
        Line::new(7),
    ));
    let errors = verify_err(&function);
    assert!(errors.contains(&VerifyError::ParamIndexOutOfRange {
        block: BlockId(0),
        inst: 0,
        index: 9,
        params: 1,
    }));
    assert!(errors.contains(&VerifyError::LocalOutOfRange(LocalId(4))));
    assert!(errors.contains(&VerifyError::NameOutOfRange(NameId(9))));
    assert!(errors.contains(&VerifyError::DuplicateDefinition(ValueId(0))));
}
