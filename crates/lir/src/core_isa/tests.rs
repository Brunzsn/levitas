use super::*;
use std::collections::HashSet;

#[test]
fn core_isa_has_exactly_73_unique_entries() {
    assert_eq!(CORE_OPCODE_COUNT, 73);
    assert_eq!(CORE_SEMANTIC_OPCODE_COUNT, 72);
    assert_eq!(CORE_OPS.len(), CORE_OPCODE_COUNT);
    assert_eq!(CoreOp::ALL.len(), CORE_OPCODE_COUNT);

    let mut names = HashSet::new();
    for (index, meta) in CORE_OPS.iter().enumerate() {
        let opcode = index as u8;
        assert_eq!(meta.opcode, opcode, "table index/opcode mismatch at {index}");
        assert_eq!(meta.op, CoreOp::ALL[index]);
        assert_eq!(meta.op.opcode(), opcode);
        assert_eq!(meta.op.name(), meta.name);
        assert!(std::ptr::eq(meta.op.meta(), meta));
        assert_eq!(CoreOp::from_opcode(opcode), Some(meta.op));
        assert_eq!(core_op_meta(opcode).map(|m| m.op), Some(meta.op));
        assert_eq!(core_op_by_opcode(opcode), Some(meta.op));
        assert_eq!(core_opcode_name(opcode), Some(meta.name));
        assert_eq!(CoreOp::from_name(meta.name), Some(meta.op));
        assert_eq!(core_op_by_name(meta.name), Some(meta.op));
        assert_eq!(core_op_meta_by_name(meta.name).map(|m| m.op), Some(meta.op));
        assert!(is_core_opcode(opcode));
        assert!(names.insert(meta.name), "duplicate core name {}", meta.name);
        assert!(!meta.doc.trim().is_empty());
    }
    assert_eq!(names.len(), CORE_OPCODE_COUNT);

    assert_eq!(CoreOp::from_opcode(73), None);
    assert_eq!(CoreOp::from_opcode(255), None);
    assert!(core_op_meta(73).is_none());
    assert_eq!(core_opcode_name(73), None);
    assert!(!is_core_opcode(73));
    assert!(!is_core_opcode(255));
    assert_eq!(CoreOp::from_name("NOT_AN_OP"), None);
    assert!(core_op_meta_by_name("not_an_op").is_none());

    assert!(CoreOp::Wide.is_encoding_only());
    assert!(!CoreOp::Wide.is_semantic());
    for op in CoreOp::ALL.iter().skip(1) {
        assert!(op.is_semantic());
        assert!(!op.is_encoding_only());
    }
}

#[test]
fn core_opcodes_have_stable_values_and_exact_names() {
    let expected: &[(u8, CoreOp, &str)] = &[
        (0, CoreOp::Wide, "WIDE"),
        (1, CoreOp::LoadConst, "LOAD_CONST"),
        (14, CoreOp::MoveReg, "MOVE_REG"),
        (15, CoreOp::UnaryNeg, "UNARY_NEG"),
        (17, CoreOp::UnaryBitNot, "UNARY_BITNOT"),
        (36, CoreOp::Truthy, "TRUTHY"),
        (37, CoreOp::Jump, "JUMP"),
        (40, CoreOp::LoopJump, "LOOP_JUMP"),
        (41, CoreOp::Call, "CALL"),
        (44, CoreOp::Await, "AWAIT"),
        (47, CoreOp::MakeList, "MAKE_LIST"),
        (54, CoreOp::Construct, "CONSTRUCT"),
        (57, CoreOp::TestPattern, "TEST_PATTERN"),
        (65, CoreOp::BindCaught, "BIND_CAUGHT"),
        (72, CoreOp::ForNext, "FOR_NEXT"),
    ];
    for &(opcode, op, name) in expected {
        assert_eq!(op.opcode(), opcode);
        assert_eq!(op.name(), name);
        assert_eq!(CoreOp::from_opcode(opcode), Some(op));
        assert_eq!(CoreOp::from_name(name), Some(op));
        assert_eq!(CoreOp::ALL[opcode as usize], op);
    }
}

#[test]
fn categories_match_ir_md_and_sum_to_73() {
    let expected: [(&str, usize); 9] = [
        ("encoding", 1),
        ("loads_stores_frame", 14),
        ("arithmetic_comparison_truthiness", 22),
        ("control_flow", 4),
        ("calls_closures_async_returns", 6),
        ("collections_objects_formatting", 7),
        ("construction_assignment_patterns", 6),
        ("exceptions_non_local_flow", 11),
        ("iteration", 2),
    ];
    assert_eq!(OpCategory::ALL.len(), expected.len());
    let mut total = 0usize;
    let mut semantic_total = 0usize;
    let counts = category_counts();
    for (index, category) in OpCategory::ALL.into_iter().enumerate() {
        assert_eq!(category.name(), expected[index].0);
        assert_eq!(category.declared_count(), expected[index].1);
        let count = category_count(category);
        assert_eq!(counts[index], count);
        assert_eq!(count, category.declared_count(), "category {category:?}");
        total += count;
        semantic_total += category.declared_semantic_count();
    }
    assert_eq!(total, CORE_OPCODE_COUNT);
    assert_eq!(total, 73);
    assert_eq!(semantic_total, CORE_SEMANTIC_OPCODE_COUNT);
    assert_eq!(semantic_total, 72);
    assert_eq!(category_count(OpCategory::Encoding), 1);
    assert_eq!(category_count(OpCategory::LoadsStoresFrame), 14);
    assert_eq!(category_count(OpCategory::ArithmeticComparisonTruthiness), 22);
    assert_eq!(category_count(OpCategory::ControlFlow), 4);
    assert_eq!(category_count(OpCategory::CallsClosuresAsyncReturns), 6);
    assert_eq!(category_count(OpCategory::CollectionsObjectsFormatting), 7);
    assert_eq!(category_count(OpCategory::ConstructionAssignmentPatterns), 6);
    assert_eq!(category_count(OpCategory::ExceptionsNonLocalFlow), 11);
    assert_eq!(category_count(OpCategory::Iteration), 2);
    for meta in &CORE_OPS {
        assert_eq!(meta.category, meta.op.category());
    }
}

#[test]
fn effects_follow_classification_invariants() {
    for meta in &CORE_OPS {
        assert_eq!(meta.effects, meta.op.effects());
        if meta.effects.contains(Effects::PURE) {
            assert_eq!(
                meta.effects,
                Effects::PURE,
                "{} mixes PURE with other effects: {:?}",
                meta.name,
                meta.effects
            );
        }
        if meta.op.is_semantic() {
            assert!(!meta.effects.is_empty(), "{} has no effects", meta.name);
        }
    }
    assert_eq!(CoreOp::Wide.effects(), Effects::PURE);

    // Representative flags required by the IR.md classification table.
    assert!(CoreOp::Call.effects().contains(Effects::CALLS));
    assert!(CoreOp::MethodCall.effects().contains(Effects::CALLS));
    assert!(CoreOp::Call.effects().contains(Effects::CAN_ERROR));
    assert!(CoreOp::Await.effects().contains(Effects::SUSPENDS));
    assert!(CoreOp::Await.effects().contains(Effects::SAFEPOINT));
    assert!(CoreOp::ClearTemps.effects().contains(Effects::SAFEPOINT));
    assert!(CoreOp::LoopJump.effects().contains(Effects::SAFEPOINT));
    assert!(CoreOp::MakeList.effects().contains(Effects::ALLOCATES));
    assert!(CoreOp::MakeMap.effects().contains(Effects::ALLOCATES));
    assert!(CoreOp::Slice.effects().contains(Effects::ALLOCATES));
    assert!(CoreOp::Format.effects().contains(Effects::ALLOCATES));
    assert!(CoreOp::LoadGlobal.effects().contains(Effects::READS_ENV));
    assert!(CoreOp::StoreGlobal.effects().contains(Effects::WRITES_ENV));
    assert!(CoreOp::Add.effects().contains(Effects::ALLOCATES));
    assert!(CoreOp::Mul.effects().contains(Effects::ALLOCATES));
    assert!(CoreOp::Truthy.effects().is_pure());
    assert!(CoreOp::Eq.effects().is_pure());
    assert!(CoreOp::UnaryNot.effects().is_pure());
    assert!(CoreOp::JumpIfFalse.effects().is_pure());

    // Every effect bit is exercised by at least one semantic op.
    for flag in [
        Effects::PURE,
        Effects::CAN_ERROR,
        Effects::READS_ENV,
        Effects::WRITES_ENV,
        Effects::CALLS,
        Effects::ALLOCATES,
        Effects::SAFEPOINT,
        Effects::SUSPENDS,
    ] {
        assert!(ops_with_effect(flag) > 0, "effect {flag:?} unused");
    }

    // Only AWAIT is a suspension boundary; CALL does not suspend by itself
    // (async calls lazily return a task value).
    let suspends: Vec<_> = CORE_OPS
        .iter()
        .filter(|meta| meta.effects.contains(Effects::SUSPENDS))
        .map(|meta| meta.op)
        .collect();
    assert_eq!(suspends, vec![CoreOp::Await]);

    let flag = Effects::CAN_ERROR.union(Effects::READS_ENV);
    assert!(flag.contains(Effects::CAN_ERROR));
    assert!(flag.contains(Effects::READS_ENV));
    assert!(!flag.contains(Effects::WRITES_ENV));
    assert_eq!(flag.bits(), Effects::CAN_ERROR.bits() | Effects::READS_ENV.bits());
    assert_eq!(Effects::CAN_ERROR | Effects::READS_ENV, flag);
    assert!(Effects::PURE.is_pure());
    assert!(!flag.is_pure());
    assert!(!Effects::NONE.is_pure());
}

#[test]
fn operand_layouts_and_results_are_well_formed() {
    for meta in &CORE_OPS {
        let mut slots = HashSet::new();
        for operand in meta.operands {
            assert!(!operand.name.is_empty());
            assert!(
                slots.insert(operand.slot),
                "{} reuses operand slot {:?}",
                meta.name,
                operand.slot
            );
            if operand.kind == OperandKind::JumpTarget {
                assert_eq!(operand.slot, OperandSlot::Extra);
                assert_eq!(operand.role, OperandRole::Control);
            } else {
                assert_ne!(operand.slot, OperandSlot::Extra);
            }
            if operand.kind == OperandKind::Register {
                assert!(matches!(
                    operand.role,
                    OperandRole::Read | OperandRole::Write | OperandRole::ReadWrite
                ));
            }
        }
        assert!(meta.result_count <= 1, "{} result_count", meta.name);
        assert_eq!(meta.result_ownership.has_result(), meta.result_count > 0);
        if meta.result_ownership == ResultOwnership::None {
            assert_eq!(meta.result_count, 0);
        }
        match meta.result_ownership {
            ResultOwnership::None | ResultOwnership::Dynamic => {
                assert_eq!(meta.result_ownership.fixed_class(), None);
            }
            ResultOwnership::Scalar => {
                assert_eq!(
                    meta.result_ownership.fixed_class(),
                    Some(OwnershipClass::Scalar)
                );
            }
            ResultOwnership::Owned => {
                assert_eq!(
                    meta.result_ownership.fixed_class(),
                    Some(OwnershipClass::Owned)
                );
            }
            ResultOwnership::SharedHandle => {
                assert_eq!(
                    meta.result_ownership.fixed_class(),
                    Some(OwnershipClass::SharedHandle)
                );
            }
        }
    }

    assert!(CoreOp::Wide.meta().operands.is_empty());
    assert_eq!(CoreOp::Wide.meta().result_count, 0);
    assert_eq!(CoreOp::MakeList.meta().result_ownership, ResultOwnership::Owned);
    assert_eq!(CoreOp::MakeClosure.meta().result_ownership, ResultOwnership::Owned);
    assert_eq!(CoreOp::Slice.meta().result_ownership, ResultOwnership::Owned);
    assert_eq!(CoreOp::Format.meta().result_ownership, ResultOwnership::Owned);
    assert_eq!(CoreOp::Construct.meta().result_ownership, ResultOwnership::Owned);
    assert_eq!(CoreOp::Truthy.meta().result_ownership, ResultOwnership::Scalar);
    assert_eq!(CoreOp::TestPattern.meta().result_ownership, ResultOwnership::Scalar);
    assert_eq!(CoreOp::Call.meta().result_ownership, ResultOwnership::Dynamic);
    assert_eq!(CoreOp::BindCaught.meta().result_count, 0);
    assert_eq!(CoreOp::BindCaught.meta().operands.len(), 1);
    assert_eq!(
        CoreOp::BindCaught.meta().operands[0].kind,
        OperandKind::BindingTargetDesc
    );
    assert_eq!(CoreOp::Call.meta().operands[1].kind, OperandKind::CallDesc);
    assert_eq!(CoreOp::TestPattern.meta().operands.len(), 3);
    assert_eq!(
        CoreOp::Jump.meta().operands[0].kind,
        OperandKind::JumpTarget
    );
}

#[test]
fn legacy_disposition_accounts_for_all_121_opcodes() {
    assert_eq!(LEGACY_OPS.len(), LEGACY_OPCODE_COUNT);
    assert_eq!(LEGACY_OPS.len(), 121);
    assert_eq!(LEGACY_SEMANTIC_OPCODE_COUNT, 120);

    let mut names = HashSet::new();
    for (index, entry) in LEGACY_OPS.iter().enumerate() {
        let opcode = index as u8;
        assert_eq!(entry.opcode, opcode, "legacy table index/opcode mismatch");
        assert!(names.insert(entry.name), "duplicate legacy name {}", entry.name);
        assert!(!entry.reason.trim().is_empty());
        assert_eq!(legacy_disposition(opcode), Some(entry));
        assert_eq!(legacy_disposition_by_name(entry.name), Some(entry));
        match entry.disposition {
            LegacyDisposition::Kept => {
                let core = entry.core_op.expect("kept legacy op must map to a core op");
                assert_eq!(core.name(), entry.name);
            }
            LegacyDisposition::ReplacedByCore => {
                assert_eq!(entry.core_op, Some(CoreOp::BindCaught));
            }
            LegacyDisposition::Removed => {
                assert_eq!(entry.core_op, None);
            }
        }
    }
    assert_eq!(names.len(), LEGACY_OPCODE_COUNT);
    assert_eq!(legacy_disposition(121), None);
    assert_eq!(legacy_disposition(255), None);
    assert_eq!(legacy_disposition_by_name("NOT_AN_OP"), None);
}

#[test]
fn legacy_disposition_counts_match_ir_md() {
    let kept_total = legacy_disposition_count(LegacyDisposition::Kept);
    let replaced = legacy_disposition_count(LegacyDisposition::ReplacedByCore);
    let removed = legacy_disposition_count(LegacyDisposition::Removed);
    assert_eq!(kept_total, 72);
    assert_eq!(LEGACY_KEPT_COUNT, 72);
    assert_eq!(LEGACY_KEPT_SEMANTIC_COUNT, 71);
    assert_eq!(replaced, 3);
    assert_eq!(LEGACY_REPLACED_COUNT, 3);
    assert_eq!(removed, 46);
    assert_eq!(LEGACY_REMOVED_COUNT, 46);
    assert_eq!(legacy_disappeared_count(), 49);
    assert_eq!(LEGACY_DISAPPEARED_COUNT, 49);
    assert_eq!(OPCODE_NET_REDUCTION, 48);

    // Mutually exclusive partition of all 121 legacy bytes.
    assert_eq!(kept_total + replaced + removed, 121);
    assert_eq!(LEGACY_OPCODE_COUNT, 121);
    assert_eq!(kept_total + replaced + removed, LEGACY_OPCODE_COUNT);
    // Semantic legacy partition: WIDE is kept but not semantic.
    assert_eq!(71 + replaced + removed, 120);
    assert_eq!(
        LEGACY_KEPT_SEMANTIC_COUNT + replaced + removed,
        LEGACY_SEMANTIC_OPCODE_COUNT
    );
    // IR.md total disappeared = replaced caught variants + removed ops.
    assert_eq!(replaced + removed, 49);
    // 72 core semantic = 71 surviving legacy + 1 new BIND_CAUGHT.
    assert_eq!(
        LEGACY_KEPT_SEMANTIC_COUNT + CORE_NEW_SEMANTIC_COUNT,
        CORE_SEMANTIC_OPCODE_COUNT
    );

    let computed = legacy_disposition_counts();
    assert_eq!(computed, LEGACY_DISPOSITION_COUNTS);
    assert_eq!(computed.total, 121);
    assert_eq!(computed.wide, 1);
    assert_eq!(computed.semantic, 120);
    assert_eq!(computed.kept_total, 72);
    assert_eq!(computed.kept_semantic, 71);
    assert_eq!(computed.replaced_by_core, 3);
    assert_eq!(computed.removed, 46);
    assert_eq!(computed.disappeared_total, 49);
    assert_eq!(computed.new_core, 1);
}

#[test]
fn legacy_disposition_matches_core_isa() {
    let mut kept_core_ops = HashSet::new();
    let mut kept_names = HashSet::new();
    for entry in &LEGACY_OPS {
        if entry.disposition == LegacyDisposition::Kept {
            let core = entry.core_op.expect("kept core mapping");
            assert!(kept_core_ops.insert(core));
            assert!(kept_names.insert(entry.name));
        }
    }
    assert_eq!(kept_core_ops.len(), 72);
    assert!(kept_core_ops.contains(&CoreOp::Wide));
    assert!(!kept_core_ops.contains(&CoreOp::BindCaught));
    assert_eq!(
        kept_core_ops.len(),
        CORE_OPCODE_COUNT - CORE_NEW_SEMANTIC_COUNT
    );

    // Exactly the 71 surviving legacy semantic ops + the new BIND_CAUGHT
    // make up all 72 semantic core ops.
    let mut core_ops: HashSet<CoreOp> = CoreOp::ALL.into_iter().collect();
    assert_eq!(core_ops.len(), CORE_OPCODE_COUNT);
    let new_ops: Vec<CoreOp> = core_ops
        .iter()
        .copied()
        .filter(|op| !kept_core_ops.contains(op))
        .collect();
    assert_eq!(new_ops, vec![CoreOp::BindCaught]);
    for op in kept_core_ops {
        assert!(core_ops.remove(&op));
    }
    assert_eq!(core_ops, HashSet::from([CoreOp::BindCaught]));

    // Every removed/replaced legacy name is absent from the core ISA,
    // except that the 3 caught-binding variants map to the new unified op.
    for entry in &LEGACY_OPS {
        match entry.disposition {
            LegacyDisposition::Kept => {
                assert_eq!(CoreOp::from_name(entry.name), entry.core_op);
            }
            LegacyDisposition::ReplacedByCore => {
                assert_eq!(CoreOp::from_name(entry.name), None);
                assert_eq!(entry.core_op, Some(CoreOp::BindCaught));
            }
            LegacyDisposition::Removed => {
                assert_eq!(entry.core_op, None);
                assert_eq!(CoreOp::from_name(entry.name), None);
            }
        }
    }

    for name in [
        "BIND_CAUGHT_LOCAL",
        "BIND_CAUGHT_GLOBAL",
        "BIND_CAUGHT_IMPORTED",
    ] {
        let entry = legacy_disposition_by_name(name).expect("caught variant");
        assert_eq!(entry.disposition, LegacyDisposition::ReplacedByCore);
        assert_eq!(entry.core_op, Some(CoreOp::BindCaught));
    }
    assert_eq!(CoreOp::from_name("BIND_CAUGHT"), Some(CoreOp::BindCaught));

    // IR.md's explicit removal bullet sizes: 18 const-binary + 5 branch
    // fusion + 3 index + 2 attr + 4 loop + 4 collection/construct +
    // 4 peephole + 2 inliner + 1 pattern-branch + 2 long-jump + 1 static
    // call = 46 removed, plus the 3 caught variants = 49 disappearing.
    let const_ops: Vec<&str> = [
        "ADD_CONST", "SUB_CONST", "MUL_CONST", "DIV_CONST", "REM_CONST",
        "POW_CONST", "BITAND_CONST", "BITOR_CONST", "BITXOR_CONST",
        "SHL_CONST", "SHR_CONST", "EQ_CONST", "NOT_EQ_CONST", "LT_CONST",
        "LT_EQ_CONST", "GT_CONST", "GT_EQ_CONST", "IN_CONST",
    ]
    .into_iter()
    .collect();
    assert_eq!(const_ops.len(), 18);
    for name in const_ops {
        assert_eq!(
            legacy_disposition_by_name(name).expect(name).disposition,
            LegacyDisposition::Removed
        );
    }
}
