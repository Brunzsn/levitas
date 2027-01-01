use super::*;
use crate::hir::HirMatchArm;
use levitas_core::value::Value;

fn ann(hir: &mut HirFunction, pairs: &[(u32, ValueClass)]) {
    for &(id, class) in pairs {
        hir.annotate_value(ValueId(id), class);
    }
}

fn stmt(kind: HirInstKind, results: &[ValueId], line: u32) -> HirStmt {
    HirStmt::Inst(HirInst::new(kind, results.to_vec(), Line::new(line)))
}

fn inst(kind: HirInstKind, results: &[ValueId], line: u32) -> HirInst {
    HirInst::new(kind, results.to_vec(), Line::new(line))
}

fn build_and_verify(hir: &HirFunction) -> CFunction {
    let function = build_function(hir).expect("build should succeed");
    assert_eq!(verify_function(&function), Ok(()));
    function
}

fn build_err(hir: &HirFunction) -> Result<(), BuildError> {
    match build_function(hir) {
        Ok(_) => panic!("expected build error"),
        Err(error) => Err(error),
    }
}

fn const_kind() -> HirInstKind {
    HirInstKind::Const(ConstId(0))
}

fn local_decls(count: usize) -> Vec<LocalDecl> {
    (0..count)
        .map(|index| LocalDecl {
            name: format!("l{index}"),
        })
        .collect()
}

fn find_inst_with_result(function: &CFunction, result: ValueId) -> (BlockId, usize) {
    for (block_index, block) in function.blocks.iter().enumerate() {
        for (inst_index, inst) in block.insts.iter().enumerate() {
            if inst.results.contains(&result) {
                return (BlockId(block_index as u32), inst_index);
            }
        }
    }
    panic!("no instruction defines {result:?}");
}

#[test]
fn carries_metadata_and_entry_parameters() {
    let mut hir = HirFunction::new("demo");
    hir.is_function = true;
    hir.is_async = false;
    hir.local_decls = local_decls(2);
    hir.params = vec![ParamDecl { default: None,
        name: "l0".into(),
        local: LocalId(0),
        has_default: false,
    }];
    hir.capture_sources = vec![CaptureSource::ParentLocal(LocalId(0))];
    hir.constants = vec![Value::None];
    hir.names = vec!["field".into()];
    hir.patterns = vec![Pattern::Wildcard];
    hir.cleanups = vec![CleanupPoint {
        line: Line::new(9),
        base: 0,
        end: 3,
    }];
    ann(
        &mut hir,
        &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
    );

    hir.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 2),
        HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
            value_insts: vec![inst(const_kind(), &[ValueId(1)], 3)],
        },
        HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL },
    ]);

    let function = build_and_verify(&hir);
    assert_eq!(function.name, "demo");
    assert!(function.is_function);
    assert!(!function.is_async);
    assert_eq!(function.locals, hir.local_decls);
    assert_eq!(function.captures, hir.capture_sources);
    assert_eq!(function.constants, hir.constants);
    assert_eq!(function.names, hir.names);
    assert_eq!(function.patterns, hir.patterns);
    assert_eq!(function.cleanups, hir.cleanups);
    assert_eq!(function.entry, BlockId(0));
    assert_eq!(function.params.len(), 1);
    assert_eq!(function.blocks[0].params, function.params);
    assert_eq!(
        function.value_class(function.params[0]),
        Some(ValueClass::Owned)
    );

    let entry = &function.blocks[0];
    assert!(matches!(
        &entry.insts[0].kind,
        InstKind::StoreSlot {
            slot: SlotRef::Local(LocalId(0)),
            value: Operand::Value(value),
        } if *value == function.params[0]
    ));
    assert_eq!(entry.insts[0].line, Line::INTERNAL);

    let (block, index) = find_inst_with_result(&function, ValueId(0));
    assert_eq!(block, BlockId(0));
    assert_eq!(function.blocks[0].insts[index].line, Line::new(2));
    assert_eq!(
        function.blocks[0].insts[index].kind,
        InstKind::Const(ConstId(0))
    );

    let (_, index) = find_inst_with_result(&function, ValueId(1));
    assert_eq!(function.blocks[0].insts[index].line, Line::new(3));

    assert!(entry.insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::StoreSlot {
            slot: SlotRef::Local(LocalId(1)),
            value: Operand::Value(ValueId(1)),
        } if inst.line == Line::new(3)
    )));
    assert_eq!(
        entry.term,
        Terminator::Return(Some(Operand::Value(ValueId(0))))
    );
}

#[test]
fn lowers_if_else_join_with_branch() {
    let mut hir = HirFunction::new("branchy");
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[
            (0, ValueClass::Scalar),
            (1, ValueClass::Scalar),
            (2, ValueClass::Scalar),
            (3, ValueClass::Scalar),
        ],
    );
    hir.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::If { line: Line::INTERNAL,
            cond: Operand::Value(ValueId(0)),
            then_region: Region::new(vec![stmt(
                HirInstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Const(ConstId(0)),
                    rhs: Operand::Const(ConstId(0)),
                },
                &[ValueId(1)],
                3,
            )]),
            else_region: Region::new(vec![stmt(
                HirInstKind::Unary {
                    op: UnaryOp::Neg,
                    value: Operand::Value(ValueId(0)),
                },
                &[ValueId(2)],
                4,
            )]),
        },
        stmt(const_kind(), &[ValueId(3)], 6),
    ]);

    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    let (then_block, else_block) = match &entry.term {
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            assert_eq!(*cond, Operand::Value(ValueId(0)));
            assert!(then_target.1.is_empty());
            assert!(else_target.1.is_empty());
            (then_target.0, else_target.0)
        }
        other => panic!("expected Branch, got {other:?}"),
    };
    let then_join = match &function.blocks[then_block.index()].term {
        Terminator::Jump(join, args) => {
            assert!(args.is_empty());
            *join
        }
        other => panic!("expected then Jump, got {other:?}"),
    };
    let else_join = match &function.blocks[else_block.index()].term {
        Terminator::Jump(join, args) => {
            assert!(args.is_empty());
            *join
        }
        other => panic!("expected else Jump, got {other:?}"),
    };
    assert_eq!(then_join, else_join);
    let join = &function.blocks[then_join.index()];
    assert!(join.params.is_empty());
    assert_eq!(join.insts.len(), 1);
    assert_eq!(join.insts[0].results, vec![ValueId(3)]);
    assert_eq!(join.insts[0].line, Line::new(6));
    assert_eq!(join.term, Terminator::Return(None));

    let then_inst = &function.blocks[then_block.index()].insts[0];
    assert_eq!(then_inst.line, Line::new(3));
    assert_eq!(then_inst.results, vec![ValueId(1)]);
    let else_inst = &function.blocks[else_block.index()].insts[0];
    assert_eq!(else_inst.line, Line::new(4));
    assert_eq!(else_inst.results, vec![ValueId(2)]);
}

#[test]
fn lowers_while_with_block_parameter_and_backedge_safepoint() {
    let mut hir = HirFunction::new("looper");
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
    );
    hir.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::While { line: Line::INTERNAL,
            cond: Operand::Value(ValueId(0)),
            body: Region::new(vec![stmt(const_kind(), &[ValueId(1)], 4)]),
        },
    ]);

    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    let header_id = match &entry.term {
        Terminator::Jump(header, args) => {
            assert_eq!(*args, vec![Operand::Value(ValueId(0))]);
            *header
        }
        other => panic!("expected Jump to header, got {other:?}"),
    };
    let header = &function.blocks[header_id.index()];
    assert_eq!(header.params.len(), 1);
    let cond_param = header.params[0];
    assert_eq!(function.value_class(cond_param), Some(ValueClass::Scalar));
    let (body_id, exit_id) = match &header.term {
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            assert_eq!(*cond, Operand::Value(cond_param));
            (then_target.0, else_target.0)
        }
        other => panic!("expected header Branch, got {other:?}"),
    };
    let body = &function.blocks[body_id.index()];
    assert!(
        body.insts
            .iter()
            .any(|inst| inst.kind == InstKind::Safepoint)
    );
    match &body.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*target, header_id, "body must jump back to header");
            assert_eq!(*args, vec![Operand::Value(cond_param)]);
        }
        other => panic!("expected loop backedge, got {other:?}"),
    }
    assert_eq!(
        function.blocks[exit_id.index()].term,
        Terminator::Return(None)
    );
}

#[test]
fn lowers_break_and_continue_targets() {
    let mut hir = HirFunction::new("break_continue");
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[(0, ValueClass::Scalar), (9, ValueClass::Scalar)],
    );
    hir.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::While { line: Line::INTERNAL,
            cond: Operand::Value(ValueId(0)),
            body: Region::new(vec![
                HirStmt::If { line: Line::INTERNAL,
                    cond: Operand::Value(ValueId(0)),
                    then_region: Region::new(vec![HirStmt::Break { line: Line::INTERNAL }]),
                    else_region: Region::default(),
                },
                HirStmt::Continue { line: Line::INTERNAL },
                // Dead statement after Continue must not be lowered.
                stmt(const_kind(), &[ValueId(9)], 9),
            ]),
        },
    ]);

    let function = build_and_verify(&hir);
    assert!(function.blocks.iter().all(|block| {
        block
            .insts
            .iter()
            .all(|inst| !inst.results.contains(&ValueId(9)))
    }));

    let header_id = match &function.blocks[0].term {
        Terminator::Jump(header, _) => *header,
        other => panic!("expected header jump, got {other:?}"),
    };
    let header = &function.blocks[header_id.index()];
    let (body_id, exit_id) = match &header.term {
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => (then_target.0, else_target.0),
        other => panic!("expected header branch, got {other:?}"),
    };
    let body = &function.blocks[body_id.index()];
    let (then_id, else_id) = match &body.term {
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => (then_target.0, else_target.0),
        other => panic!("expected body branch, got {other:?}"),
    };
    match &function.blocks[then_id.index()].term {
        Terminator::Jump(target, args) => {
            assert_eq!(*target, exit_id);
            assert!(args.is_empty());
        }
        other => panic!("expected break Jump to exit, got {other:?}"),
    }
    let join_id = match &function.blocks[else_id.index()].term {
        Terminator::Jump(target, args) => {
            assert!(args.is_empty());
            *target
        }
        other => panic!("expected else Jump to join, got {other:?}"),
    };
    let join = &function.blocks[join_id.index()];
    assert!(
        join.insts
            .iter()
            .any(|inst| inst.kind == InstKind::Safepoint)
    );
    match &join.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*target, header_id);
            assert_eq!(args.len(), 1);
            assert_eq!(args[0], Operand::Value(header.params[0]));
        }
        other => panic!("expected continue Jump to header, got {other:?}"),
    }
}

#[test]
fn lowers_return_and_throw() {
    let mut hir = HirFunction::new("returns");
    hir.is_function = true;
    hir.constants = vec![Value::Bool(true)];
    ann(&mut hir, &[(0, ValueClass::Scalar)]);
    hir.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 4),
        HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL },
    ]);
    let function = build_and_verify(&hir);
    assert_eq!(
        function.blocks[0].term,
        Terminator::Return(Some(Operand::Value(ValueId(0))))
    );

    let mut thrown = HirFunction::new("throws");
    thrown.constants = vec![Value::None];
    ann(&mut thrown, &[(0, ValueClass::Scalar)]);
    thrown.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 2),
        stmt(HirInstKind::Throw(Operand::Value(ValueId(0))), &[], 5),
    ]);
    let thrown_fn = build_and_verify(&thrown);
    assert_eq!(
        thrown_fn.blocks[0].term,
        Terminator::Throw {
            value: Operand::Value(ValueId(0)),
            line: Line::new(5),
        }
    );

    let mut throw_stmt = HirFunction::new("throw_stmt");
    throw_stmt.constants = vec![Value::None];
    ann(&mut throw_stmt, &[(0, ValueClass::Scalar)]);
    throw_stmt.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::Throw{ value: Operand::Value(ValueId(0)), line: Line::INTERNAL },
    ]);
    let throw_stmt_fn = build_and_verify(&throw_stmt);
    assert_eq!(
        throw_stmt_fn.blocks[0].term,
        Terminator::Throw {
            value: Operand::Value(ValueId(0)),
            line: Line::INTERNAL,
        }
    );
}

#[test]
fn lowers_try_catch_with_error_edge_and_binding() {
    let mut hir = HirFunction::new("try_catch");
    hir.local_decls = local_decls(1);
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[
            (0, ValueClass::Scalar),
            (1, ValueClass::Owned),
            (2, ValueClass::Scalar),
            (3, ValueClass::Scalar),
        ],
    );
    let try_region = Region::new(vec![
        stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(0)], 2),
        stmt(
            HirInstKind::Call {
                callee: Operand::Value(ValueId(0)),
                args: Vec::new(),
                kwargs: Vec::new(),
            },
            &[ValueId(1)],
            3,
        ),
        stmt(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Value(ValueId(1)),
            },
            &[],
            4,
        ),
    ]);
    hir.body = Region::new(vec![
        HirStmt::Try { line: Line::INTERNAL,
            try_region,
            catch_binding: Some(BindTarget::Slot(ValueTarget::Local(LocalId(0)))),
            catch_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(2)], 6)])),
            finally_region: None,
        },
        stmt(const_kind(), &[ValueId(3)], 8),
    ]);

    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    let call_inst = entry
        .insts
        .iter()
        .find(|inst| matches!(&inst.kind, InstKind::Call { .. }))
        .expect("call instruction");
    let landing_id = call_inst.error_edge.expect("call error edge");
    let load = entry
        .insts
        .iter()
        .find(|inst| matches!(&inst.kind, InstKind::LoadSlot(SlotRef::Local(LocalId(0)))))
        .expect("local load");
    assert_eq!(load.error_edge, Some(landing_id));

    let landing = &function.blocks[landing_id.index()];
    assert_eq!(landing.params.len(), 1);
    let error_param = landing.params[0];
    assert!(matches!(
        &landing.insts[0].kind,
        InstKind::StoreSlot {
            slot: SlotRef::Local(LocalId(0)),
            value: Operand::Value(value),
        } if *value == error_param
    ));
    let catch_const = landing
        .insts
        .iter()
        .find(|inst| inst.results == vec![ValueId(2)])
        .expect("catch body instruction");
    assert_eq!(catch_const.line, Line::new(6));

    let join_id = match &entry.term {
        Terminator::Jump(join, args) => {
            assert!(args.is_empty());
            *join
        }
        other => panic!("expected try fallthrough Jump, got {other:?}"),
    };
    match &landing.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*target, join_id);
            assert!(args.is_empty());
        }
        other => panic!("expected catch Jump to join, got {other:?}"),
    }
    assert!(
        function.blocks[join_id.index()]
            .insts
            .iter()
            .any(|inst| inst.results == vec![ValueId(3)] && inst.line == Line::new(8))
    );
    assert_eq!(
        function.blocks[join_id.index()].term,
        Terminator::Return(None)
    );
}

#[test]
fn try_catch_without_binding_drops_error_and_routes_throw() {
    let mut hir = HirFunction::new("throw_to_catch");
    hir.is_function = true;
    hir.constants = vec![Value::None];
    hir.body = Region::new(vec![HirStmt::Try { line: Line::INTERNAL,
        try_region: Region::new(vec![stmt(
            HirInstKind::Throw(Operand::Const(ConstId(0))),
            &[],
            3,
        )]),
        catch_binding: None,
        catch_region: Some(Region::default()),
        finally_region: None,
    }]);
    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    assert_eq!(entry.term, Terminator::Unreachable);
    let throw_inst = entry
        .insts
        .iter()
        .find(|inst| matches!(inst.kind, InstKind::Throw(_)))
        .expect("throw instruction");
    let landing_id = throw_inst.error_edge.expect("throw error edge");
    let landing = &function.blocks[landing_id.index()];
    assert_eq!(landing.params.len(), 1);
    assert_eq!(
        landing.insts[0].kind,
        InstKind::Drop(Operand::Value(landing.params[0]))
    );
    assert!(
        function
            .blocks
            .iter()
            .all(|block| !matches!(block.term, Terminator::Throw { .. }))
    );
}

#[test]
fn lowers_try_finally_on_normal_and_return_paths() {
    let mut normal = HirFunction::new("finally_normal");
    normal.local_decls = local_decls(1);
    normal.constants = vec![Value::Bool(true)];
    ann(
        &mut normal,
        &[
            (0, ValueClass::Scalar),
            (1, ValueClass::Scalar),
            (2, ValueClass::Scalar),
        ],
    );
    normal.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![stmt(
                HirInstKind::StoreLocal {
                    local: LocalId(0),
                    value: Operand::Value(ValueId(0)),
                },
                &[],
                2,
            )]),
            catch_binding: None,
            catch_region: None,
            finally_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(1)], 5)])),
        },
        stmt(const_kind(), &[ValueId(2)], 7),
    ]);
    let normal_fn = build_and_verify(&normal);
    let finally_defs: Vec<_> = normal_fn
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .filter(|inst| inst.line == Line::new(5))
        .collect();
    assert_eq!(finally_defs.len(), 1);
    assert!(normal_fn.blocks.iter().any(|block| {
        block
            .insts
            .iter()
            .any(|inst| inst.kind == InstKind::Const(ConstId(0)) && inst.line == Line::new(7))
    }));

    let mut ret = HirFunction::new("finally_return");
    ret.is_function = true;
    ret.constants = vec![Value::Bool(true)];
    ret.cleanups = vec![CleanupPoint {
        line: Line::new(6),
        base: 0,
        end: 2,
    }];
    ann(&mut ret, &[(0, ValueClass::Owned), (1, ValueClass::Scalar)]);
    ret.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 2),
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL }]),
            catch_binding: None,
            catch_region: None,
            finally_region: Some(Region::new(vec![
                HirStmt::Cleanup(CleanupId(0)),
                stmt(const_kind(), &[ValueId(1)], 6),
            ])),
        },
    ]);
    let ret_fn = build_and_verify(&ret);
    let entry = &ret_fn.blocks[0];
    let clone_id = match &entry.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*args, vec![Operand::Value(ValueId(0))]);
            *target
        }
        other => panic!("expected Jump into finally clone, got {other:?}"),
    };
    let clone = &ret_fn.blocks[clone_id.index()];
    assert_eq!(clone.params.len(), 1);
    assert_eq!(ret_fn.value_class(clone.params[0]), Some(ValueClass::Owned));
    assert_eq!(clone.insts[0].kind, InstKind::CleanupPoint(CleanupId(0)));
    assert_eq!(clone.insts[0].line, Line::new(6));
    assert!(
        clone.insts.iter().any(|inst| inst.line == Line::new(6)
            && matches!(inst.kind, InstKind::Const(ConstId(0))))
    );
    assert_eq!(
        clone.term,
        Terminator::Return(Some(Operand::Value(clone.params[0])))
    );
    assert!(
        !ret_fn
            .blocks
            .iter()
            .flat_map(|block| block.insts.iter())
            .any(|inst| matches!(inst.kind, InstKind::Drop(_)))
    );
}

#[test]
fn finally_override_drops_pending_owned_value() {
    let mut hir = HirFunction::new("finally_override");
    hir.is_function = true;
    hir.constants = vec![Value::Bool(true), Value::Bool(false)];
    ann(
        &mut hir,
        &[
            (0, ValueClass::Owned),
            (1, ValueClass::Scalar),
            (2, ValueClass::Scalar),
        ],
    );
    hir.body = Region::new(vec![
        stmt(HirInstKind::Const(ConstId(0)), &[ValueId(0)], 1),
        stmt(HirInstKind::Const(ConstId(1)), &[ValueId(1)], 2),
        stmt(HirInstKind::Const(ConstId(0)), &[ValueId(2)], 3),
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![HirStmt::Return{ value: Some(Operand::Value(ValueId(0))), line: Line::INTERNAL }]),
            catch_binding: None,
            catch_region: None,
            finally_region: Some(Region::new(vec![HirStmt::If { line: Line::INTERNAL,
                cond: Operand::Value(ValueId(2)),
                then_region: Region::new(vec![HirStmt::Return{ value: Some(Operand::Value(ValueId(
                    1,
                ))), line: Line::INTERNAL }]),
                else_region: Region::default(),
            }])),
        },
    ]);

    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    let clone_id = match &entry.term {
        Terminator::Jump(target, args) => {
            assert_eq!(args.len(), 1);
            *target
        }
        other => panic!("expected Jump into finally clone, got {other:?}"),
    };
    let clone = &function.blocks[clone_id.index()];
    assert_eq!(clone.params.len(), 1);
    let pending = clone.params[0];
    let (then_target, _) = match &clone.term {
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => (then_target.0, else_target.0),
        other => panic!("expected Branch inside finally clone, got {other:?}"),
    };
    let then_block = &function.blocks[then_target.index()];
    assert!(
        then_block
            .insts
            .iter()
            .any(|inst| inst.kind == InstKind::Drop(Operand::Value(pending)))
    );
    assert_eq!(
        then_block.term,
        Terminator::Return(Some(Operand::Value(ValueId(1))))
    );
    let join_return = function
        .blocks
        .iter()
        .any(|block| block.term == Terminator::Return(Some(Operand::Value(pending))));
    assert!(join_return);
}

#[test]
fn try_finally_error_propagation_throws_after_finally() {
    let mut hir = HirFunction::new("finally_error");
    hir.local_decls = local_decls(1);
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[
            (0, ValueClass::Scalar),
            (1, ValueClass::Scalar),
            (2, ValueClass::Scalar),
            (3, ValueClass::Scalar),
        ],
    );
    hir.body = Region::new(vec![
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![
                stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(0)], 2),
                stmt(const_kind(), &[ValueId(1)], 3),
            ]),
            catch_binding: None,
            catch_region: None,
            finally_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(2)], 5)])),
        },
        stmt(const_kind(), &[ValueId(3)], 7),
    ]);
    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    let load = entry
        .insts
        .iter()
        .find(|inst| matches!(inst.kind, InstKind::LoadSlot(_)))
        .expect("load instruction");
    let error_exit_id = load.error_edge.expect("load error edge");
    let error_exit = &function.blocks[error_exit_id.index()];
    assert_eq!(error_exit.params.len(), 1);
    let clone_id = match &error_exit.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*args, vec![Operand::Value(error_exit.params[0])]);
            *target
        }
        other => panic!("expected Jump into finally clone, got {other:?}"),
    };
    let clone = &function.blocks[clone_id.index()];
    assert_eq!(clone.params.len(), 1);
    assert!(matches!(
        clone.term,
        Terminator::Throw { value: Operand::Value(value), .. } if value == clone.params[0]
    ));
    let finally_defs: Vec<_> = function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .filter(|inst| inst.line == Line::new(5))
        .collect();
    assert_eq!(finally_defs.len(), 2);
}

#[test]
fn break_and_continue_run_cloned_finally_with_fresh_values() {
    let mut hir = HirFunction::new("loop_finally");
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
    );
    hir.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::While { line: Line::INTERNAL,
            cond: Operand::Value(ValueId(0)),
            body: Region::new(vec![HirStmt::Try { line: Line::INTERNAL,
                try_region: Region::new(vec![HirStmt::If { line: Line::INTERNAL,
                    cond: Operand::Value(ValueId(0)),
                    then_region: Region::new(vec![HirStmt::Break { line: Line::INTERNAL }]),
                    else_region: Region::new(vec![HirStmt::Continue { line: Line::INTERNAL }]),
                }]),
                catch_binding: None,
                catch_region: None,
                finally_region: Some(Region::new(vec![stmt(const_kind(), &[ValueId(1)], 6)])),
            }]),
        },
    ]);

    let function = build_and_verify(&hir);
    let finally_consts: Vec<_> = function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .filter(|inst| inst.line == Line::new(6) && matches!(inst.kind, InstKind::Const(_)))
        .collect();
    assert_eq!(finally_consts.len(), 2, "finally should be cloned per exit");
    let first = finally_consts[0].results[0];
    let second = finally_consts[1].results[0];
    assert_ne!(first, second, "clone definitions must get fresh value ids");
    assert_ne!(first, ValueId(1));
    assert_ne!(second, ValueId(1));
    assert_eq!(function.value_class(first), Some(ValueClass::Scalar));
    assert_eq!(function.value_class(second), Some(ValueClass::Scalar));

    let header_id = match &function.blocks[0].term {
        Terminator::Jump(header, _) => *header,
        other => panic!("expected header Jump, got {other:?}"),
    };
    let header = &function.blocks[header_id.index()];
    let (body_id, exit_id) = match &header.term {
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => (then_target.0, else_target.0),
        other => panic!("expected header Branch, got {other:?}"),
    };
    let body = &function.blocks[body_id.index()];
    let (then_id, else_id) = match &body.term {
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => (then_target.0, else_target.0),
        other => panic!("expected try Branch, got {other:?}"),
    };
    let break_clone_id = match &function.blocks[then_id.index()].term {
        Terminator::Jump(target, _) => *target,
        other => panic!("expected Jump into break finally clone, got {other:?}"),
    };
    let break_clone = &function.blocks[break_clone_id.index()];
    match &break_clone.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*target, exit_id);
            assert!(args.is_empty());
        }
        other => panic!("expected break Jump to exit, got {other:?}"),
    }
    let continue_clone_id = match &function.blocks[else_id.index()].term {
        Terminator::Jump(target, _) => *target,
        other => panic!("expected Jump into continue finally clone, got {other:?}"),
    };
    let continue_clone = &function.blocks[continue_clone_id.index()];
    assert!(
        continue_clone
            .insts
            .iter()
            .any(|inst| inst.kind == InstKind::Safepoint)
    );
    match &continue_clone.term {
        Terminator::Jump(target, args) => {
            assert_eq!(*target, header_id);
            assert_eq!(args.len(), 1);
            assert_eq!(args[0], Operand::Value(header.params[0]));
        }
        other => panic!("expected continue Jump to header, got {other:?}"),
    }
}

#[test]
fn lowers_await_to_terminator_with_resume_param_and_error_edge() {
    let mut plain = HirFunction::new("await_plain");
    plain.is_function = true;
    plain.is_async = true;
    plain.constants = vec![Value::Bool(true)];
    ann(
        &mut plain,
        &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
    );
    plain.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        stmt(
            HirInstKind::Await(Operand::Value(ValueId(0))),
            &[ValueId(1)],
            2,
        ),
        HirStmt::Return{ value: Some(Operand::Value(ValueId(1))), line: Line::INTERNAL },
    ]);
    let function = build_and_verify(&plain);
    let entry = &function.blocks[0];
    let resume_id = match &entry.term {
        Terminator::Await {
            task,
            resume,
            error_edge,
            line,
        } => {
            assert_eq!(*task, Operand::Value(ValueId(0)));
            assert_eq!(error_edge, &None);
            assert_eq!(*line, Line::new(2));
            assert_eq!(resume.1, ValueId(1));
            resume.0
        }
        other => panic!("expected Await terminator, got {other:?}"),
    };
    let resume = &function.blocks[resume_id.index()];
    assert_eq!(resume.params, vec![ValueId(1)]);
    assert_eq!(
        resume.term,
        Terminator::Return(Some(Operand::Value(ValueId(1))))
    );

    let mut guarded = HirFunction::new("await_try");
    guarded.is_function = true;
    guarded.is_async = true;
    guarded.constants = vec![Value::Bool(true)];
    ann(
        &mut guarded,
        &[(0, ValueClass::Scalar), (1, ValueClass::Scalar)],
    );
    guarded.body = Region::new(vec![
        stmt(const_kind(), &[ValueId(0)], 1),
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![
                stmt(
                    HirInstKind::Await(Operand::Value(ValueId(0))),
                    &[ValueId(1)],
                    4,
                ),
                HirStmt::Return{ value: Some(Operand::Value(ValueId(1))), line: Line::INTERNAL },
            ]),
            catch_binding: None,
            catch_region: Some(Region::default()),
            finally_region: None,
        },
    ]);
    let guarded_fn = build_and_verify(&guarded);
    let entry = &guarded_fn.blocks[0];
    let (resume_id, landing_id) = match &entry.term {
        Terminator::Await {
            resume,
            error_edge,
            line,
            ..
        } => {
            assert_eq!(*line, Line::new(4));
            (resume.0, error_edge.expect("await error edge inside try"))
        }
        other => panic!("expected Await terminator, got {other:?}"),
    };
    let resume = &guarded_fn.blocks[resume_id.index()];
    assert_eq!(resume.params, vec![ValueId(1)]);
    assert_eq!(
        resume.term,
        Terminator::Return(Some(Operand::Value(ValueId(1))))
    );
    let landing = &guarded_fn.blocks[landing_id.index()];
    assert_eq!(landing.params.len(), 1);
    assert_eq!(
        landing.insts[0].kind,
        InstKind::Drop(Operand::Value(landing.params[0]))
    );
}

#[test]
fn lowers_binds_and_read_place_chains() {
    let mut hir = HirFunction::new("places");
    hir.local_decls = local_decls(2);
    hir.constants = vec![Value::None];
    hir.names = vec!["field".into()];
    hir.patterns = vec![Pattern::Bind(ValueTarget::Local(LocalId(1)))];
    ann(
        &mut hir,
        &[
            (0, ValueClass::Scalar),
            (1, ValueClass::Scalar),
            (4, ValueClass::Owned),
            (5, ValueClass::Owned),
            (6, ValueClass::Scalar),
        ],
    );
    hir.body = Region::new(vec![
        HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
            value_insts: vec![inst(const_kind(), &[ValueId(0)], 2)],
        },
        stmt(
            HirInstKind::ReadPlace(Place {
                root: SlotRef::Local(LocalId(0)),
                segments: vec![
                    PlaceSegment::Attr(NameId(0)),
                    PlaceSegment::Index(Operand::Const(ConstId(0))),
                ],
            }),
            &[ValueId(1)],
            4,
        ),
        HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Pattern(PatternId(0)),
            value_insts: vec![inst(const_kind(), &[ValueId(4)], 6)],
        },
        HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Import {
                slot: ImportSlot(0),
                name: NameId(0),
            }),
            value_insts: vec![inst(const_kind(), &[ValueId(5)], 7)],
        },
        HirStmt::Bind { line: Line::INTERNAL,
            target: BindTarget::Slot(ValueTarget::Global(GlobalSlot(0))),
            value_insts: vec![inst(const_kind(), &[ValueId(6)], 8)],
        },
    ]);

    let function = build_and_verify(&hir);
    assert_eq!(function.patterns.len(), 2);
    assert_eq!(
        function.patterns[1],
        Pattern::Bind(ValueTarget::Import {
            slot: ImportSlot(0),
            name: NameId(0),
        })
    );

    let entry = &function.blocks[0];
    assert!(entry.insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::StoreSlot {
            slot: SlotRef::Local(LocalId(0)),
            value: Operand::Value(ValueId(0)),
        } if inst.line == Line::new(2)
    )));
    let load = entry
        .insts
        .iter()
        .find(|inst| {
            matches!(
                &inst.kind,
                InstKind::LoadSlot(SlotRef::Local(LocalId(0)))
                    if inst.results.len() == 1 && inst.results[0] != ValueId(0)
            )
        })
        .expect("synthetic read-place root load");
    let root_value = load.results[0];
    assert_eq!(function.value_class(root_value), Some(ValueClass::Owned));
    let get_attr = entry
        .insts
        .iter()
        .find(|inst| {
            matches!(
                &inst.kind,
                InstKind::GetAttr { base: Operand::Value(value), attr: NameId(0), export: None }
                    if *value == root_value
            )
        })
        .expect("get attr segment");
    let attr_value = get_attr.results[0];
    assert_eq!(function.value_class(attr_value), Some(ValueClass::Owned));
    assert!(
        entry
            .insts
            .iter()
            .any(|inst| inst.kind == InstKind::Drop(Operand::Value(root_value)))
    );
    assert!(entry.insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::Index {
            base: Operand::Value(value),
            key: Operand::Const(ConstId(0)),
        } if *value == attr_value
    ) && inst.results == vec![ValueId(1)]
        && inst.line == Line::new(4)));
    assert!(entry.insts.iter().any(|inst| {
        inst.kind == InstKind::Drop(Operand::Value(attr_value)) && inst.line == Line::new(4)
    }));

    assert!(entry.insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::BindPattern {
            pattern: PatternId(0),
            value: Operand::Value(ValueId(4)),
        }
    )));
    assert!(entry.insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::BindPattern {
            pattern: PatternId(1),
            value: Operand::Value(ValueId(5)),
        }
    )));
    assert!(entry.insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::StoreSlot {
            slot: SlotRef::Global(GlobalSlot(0)),
            value: Operand::Value(ValueId(6)),
        } if inst.line == Line::new(8)
    )));

    let mut import_only = HirFunction::new("import_bind");
    import_only.constants = vec![Value::None];
    import_only.names = vec!["imp".into()];
    ann(&mut import_only, &[(0, ValueClass::Owned)]);
    import_only.body = Region::new(vec![HirStmt::Bind { line: Line::INTERNAL,
        target: BindTarget::Slot(ValueTarget::Import {
            slot: ImportSlot(1),
            name: NameId(0),
        }),
        value_insts: vec![inst(const_kind(), &[ValueId(0)], 3)],
    }]);
    let import_fn = build_and_verify(&import_only);
    assert_eq!(import_fn.patterns.len(), 1);
    assert!(import_fn.blocks[0].insts.iter().any(|inst| matches!(
        &inst.kind,
        InstKind::BindPattern {
            pattern: PatternId(0),
            value: Operand::Value(ValueId(0)),
        }
    )));
}

#[test]
fn lowers_cleanup_and_inline_region_markers() {
    let mut hir = HirFunction::new("markers");
    hir.names = vec!["inlined".into()];
    hir.constants = vec![Value::None];
    hir.cleanups = vec![
        CleanupPoint {
            line: Line::new(5),
            base: 2,
            end: 7,
        },
        CleanupPoint {
            line: Line::new(8),
            base: 1,
            end: 4,
        },
    ];
    ann(&mut hir, &[(0, ValueClass::Scalar)]);
    hir.body = Region::new(vec![
        HirStmt::Cleanup(CleanupId(0)),
        HirStmt::InlineRegion {
            callee: NameId(0),
            body: Region::new(vec![stmt(const_kind(), &[ValueId(0)], 6)]),
            cleanup: CleanupId(1),
        },
    ]);
    let function = build_and_verify(&hir);
    let entry = &function.blocks[0];
    assert_eq!(entry.insts.len(), 4);
    assert_eq!(entry.insts[0].kind, InstKind::CleanupPoint(CleanupId(0)));
    assert_eq!(entry.insts[0].line, Line::new(5));
    assert_eq!(entry.insts[1].kind, InstKind::CleanupPoint(CleanupId(1)));
    assert_eq!(entry.insts[1].line, Line::new(8));
    assert_eq!(entry.insts[2].results, vec![ValueId(0)]);
    assert_eq!(entry.insts[2].line, Line::new(6));
    assert_eq!(
        entry.insts[3].kind,
        InstKind::ClearRange { base: 1, end: 4 }
    );
    assert_eq!(entry.insts[3].line, Line::new(8));
}

#[test]
fn checks_new_ops_and_rejects_unnormalized_and_error_shapes() {
    let base = || {
        let mut hir = HirFunction::new("bad");
        hir.constants = vec![Value::None];
        hir
    };

    let mut range_fn = base();
    range_fn.body = Region::new(vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
        target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
        start: Operand::Const(ConstId(0)),
        stop: Operand::Const(ConstId(0)),
        step: None,
        body: Region::default(),
    }]);
    assert_eq!(
        build_err(&range_fn),
        Err(BuildError::UnnormalizedHirStmt { kind: "ForRange" })
    );

    let mut enum_fn = base();
    enum_fn.body = Region::new(vec![HirStmt::ForEnumerate {
        line: Line::INTERNAL,
        iter_line: Line::INTERNAL,
        bind: crate::hir::EnumerateBind::Direct {
            index: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
            value: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
        },
        iter: Operand::Const(ConstId(0)),
        body: Region::default(),
    }]);
    assert_eq!(
        build_err(&enum_fn),
        Err(BuildError::UnnormalizedHirStmt {
            kind: "ForEnumerate"
        })
    );

    let mut match_fn = base();
    match_fn.body = Region::new(vec![HirStmt::Match { line: Line::INTERNAL, result: None,
        scrutinee: Operand::Const(ConstId(0)),
        arms: vec![HirMatchArm { result_line: Line::INTERNAL,
            pattern: PatternId(0),
            guard: None,
            body: Region::default(),
            result: None,
        }],
    }]);
    assert_eq!(
        build_err(&match_fn),
        Err(BuildError::UnnormalizedHirStmt { kind: "Match" })
    );

    let mut for_fn = base();
    for_fn.patterns = vec![Pattern::Wildcard];
    for_fn.body = Region::new(vec![HirStmt::For {
        line: Line::new(3),
        pattern: PatternId(0),
        iter: Operand::Const(ConstId(0)),
        body: Region::default(),
    }]);
    let function = build_and_verify(&for_fn);
    let entry = &function.blocks[0];
    assert!(entry.insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::IterPrepare { .. }
    ) && inst.line == Line::new(3)));

    let mut raise_fn = base();
    raise_fn.names = vec!["value".into(), "boom".into()];
    raise_fn.body = Region::new(vec![stmt(
        HirInstKind::Raise {
            kind: NameId(0),
            message: NameId(1),
        },
        &[],
        4,
    )]);
    let function = build_and_verify(&raise_fn);
    assert_eq!(function.blocks[0].term, Terminator::Unreachable);
    assert!(function.blocks[0].insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::Raise {
            kind: NameId(0),
            message: NameId(1)
        }
    ) && inst.line == Line::new(4)));

    let mut undef = base();
    undef.names = vec!["missing".into()];
    ann(&mut undef, &[(0, ValueClass::Scalar)]);
    undef.body = Region::new(vec![stmt(
        HirInstKind::LoadUndefined(NameId(0)),
        &[ValueId(0)],
        7,
    )]);
    let function = build_and_verify(&undef);
    assert_eq!(function.blocks[0].term, Terminator::Unreachable);
    assert!(function.blocks[0].insts.iter().any(|inst| matches!(
        inst.kind,
        InstKind::LoadUndefined(NameId(0))
    ) && inst.line == Line::new(7)));

    let mut brk = base();
    brk.body = Region::new(vec![HirStmt::Break { line: Line::INTERNAL }]);
    let brk_fn = build_and_verify(&brk);
    assert_eq!(
        brk_fn.blocks[0].term,
        Terminator::Flow {
            kind: FlowKind::Break,
            line: Line::INTERNAL,
        }
    );

    let mut cont = base();
    cont.body = Region::new(vec![HirStmt::Continue { line: Line::INTERNAL }]);
    let cont_fn = build_and_verify(&cont);
    assert_eq!(
        cont_fn.blocks[0].term,
        Terminator::Flow {
            kind: FlowKind::Continue,
            line: Line::INTERNAL,
        }
    );

    let mut missing_class = base();
    missing_class.body = Region::new(vec![stmt(const_kind(), &[ValueId(0)], 2)]);
    assert_eq!(
        build_err(&missing_class),
        Err(BuildError::MissingValueClass(ValueId(0)))
    );

    let mut arity = base();
    arity.body = Region::new(vec![stmt(const_kind(), &[], 3)]);
    assert_eq!(
        build_err(&arity),
        Err(BuildError::ResultCountMismatch {
            op: "Const",
            expected: 1,
            found: 0,
            line: Line::new(3),
        })
    );

    let mut bind = base();
    bind.local_decls = local_decls(1);
    bind.body = Region::new(vec![HirStmt::Bind { line: Line::INTERNAL,
        target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
        value_insts: vec![inst(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Const(ConstId(0)),
            },
            &[],
            5,
        )],
    }]);
    assert_eq!(
        build_err(&bind),
        Err(BuildError::BindMissingValue { line: Line::new(5) })
    );

    let mut cleanup = base();
    cleanup.body = Region::new(vec![HirStmt::Cleanup(CleanupId(0))]);
    assert_eq!(
        build_err(&cleanup),
        Err(BuildError::CleanupOutOfRange(CleanupId(0)))
    );
}

#[test]
fn try_repair_drops_owned_value_skipped_by_error_edge() {
    let mut hir = HirFunction::new("try_error_drop");
    hir.local_decls = local_decls(1);
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[(0, ValueClass::Owned), (1, ValueClass::Scalar)],
    );
    hir.body = Region::new(vec![HirStmt::Try { line: Line::INTERNAL,
        try_region: Region::new(vec![
            stmt(HirInstKind::Const(ConstId(0)), &[ValueId(0)], 2),
            stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(1)], 3),
            stmt(
                HirInstKind::StoreLocal {
                    local: LocalId(0),
                    value: Operand::Value(ValueId(0)),
                },
                &[],
                4,
            ),
        ]),
        catch_binding: None,
        catch_region: Some(Region::default()),
        finally_region: None,
    }]);
    let function = build_and_verify(&hir);
    let all_insts = || {
        function
            .blocks
            .iter()
            .flat_map(|block| block.insts.iter())
    };
    let load = all_insts()
        .find(|inst| matches!(inst.kind, InstKind::LoadSlot(_)))
        .expect("throwing load");
    let error_target = load.error_edge.expect("error edge");
    let bridge = &function.blocks[error_target.index()];
    assert!(
        bridge
            .insts
            .iter()
            .any(|inst| inst.kind == InstKind::Drop(Operand::Value(ValueId(0)))),
        "error edge must drop the owned value stored only after the throw"
    );
    assert!(all_insts().any(|inst| matches!(
        &inst.kind,
        InstKind::Clone(Operand::Value(value)) if *value == ValueId(0)
    )));
}

#[test]
fn try_repair_does_not_drop_post_throw_definition_on_error_edge() {
    let mut hir = HirFunction::new("try_post_throw_def");
    hir.local_decls = local_decls(1);
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[(0, ValueClass::Scalar), (1, ValueClass::Owned)],
    );
    hir.body = Region::new(vec![
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![
                stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(0)], 2),
                stmt(HirInstKind::Const(ConstId(0)), &[ValueId(1)], 3),
            ]),
            catch_binding: None,
            catch_region: Some(Region::new(vec![HirStmt::Return {
                value: None,
                line: Line::new(4),
            }])),
            finally_region: None,
        },
        stmt(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Value(ValueId(1)),
            },
            &[],
            6,
        ),
        stmt(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Value(ValueId(1)),
            },
            &[],
            7,
        ),
    ]);
    let function = build_and_verify(&hir);
    let load = function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .find(|inst| matches!(inst.kind, InstKind::LoadSlot(_)))
        .expect("throwing load");
    let error_target = load.error_edge.expect("error edge");
    let target_block = &function.blocks[error_target.index()];
    assert!(
        !target_block
            .insts
            .iter()
            .any(|inst| inst.kind == InstKind::Drop(Operand::Value(ValueId(1)))),
        "error edge before the definition must not drop the value"
    );
    let drops = function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .filter(|inst| inst.kind == InstKind::Drop(Operand::Value(ValueId(1))))
        .count();
    assert_eq!(drops, 1, "only the dominated normal path drops the value");
}

#[test]
fn try_repair_uses_distinct_error_bridges_per_throwing_instruction() {
    let mut hir = HirFunction::new("try_two_errors");
    hir.local_decls = local_decls(1);
    hir.constants = vec![Value::Bool(true)];
    ann(
        &mut hir,
        &[
            (0, ValueClass::Scalar),
            (1, ValueClass::Owned),
            (2, ValueClass::Scalar),
        ],
    );
    hir.body = Region::new(vec![
        HirStmt::Try { line: Line::INTERNAL,
            try_region: Region::new(vec![
                stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(0)], 2),
                stmt(HirInstKind::Const(ConstId(0)), &[ValueId(1)], 3),
                stmt(HirInstKind::LoadLocal(LocalId(0)), &[ValueId(2)], 4),
            ]),
            catch_binding: None,
            catch_region: Some(Region::new(vec![HirStmt::Return {
                value: None,
                line: Line::new(5),
            }])),
            finally_region: None,
        },
        stmt(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Value(ValueId(1)),
            },
            &[],
            7,
        ),
        stmt(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Value(ValueId(1)),
            },
            &[],
            8,
        ),
    ]);
    let function = build_and_verify(&hir);
    let loads: Vec<&Inst> = function
        .blocks
        .iter()
        .flat_map(|block| block.insts.iter())
        .filter(|inst| matches!(inst.kind, InstKind::LoadSlot(_)))
        .collect();
    assert_eq!(loads.len(), 2);
    let first_target = loads[0].error_edge.expect("first error edge");
    let second_target = loads[1].error_edge.expect("second error edge");
    assert_ne!(
        first_target, second_target,
        "only the throwing instruction after the definition needs a cleanup bridge"
    );
    let first_block = &function.blocks[first_target.index()];
    assert!(!first_block
        .insts
        .iter()
        .any(|inst| inst.kind == InstKind::Drop(Operand::Value(ValueId(1)))));
    let second_block = &function.blocks[second_target.index()];
    assert!(second_block
        .insts
        .iter()
        .any(|inst| inst.kind == InstKind::Drop(Operand::Value(ValueId(1)))));
}
