use super::*;


// ---- wide operands and jump relaxation -----------------------------------

#[test]
fn wide_register_local_const_and_import_operands() {
    let mut function = base_lir_with_locals(&["unused"; 0], 305);
    function.locals = (0..301)
        .map(|index| LocalDecl {
            name: format!("l{index}"),
        })
        .collect();
    function.local_count = 301;
    function.temp_base = 301;
    function.max_registers = 305;
    function.constants = (0..301).map(|_| Value::Bool(false)).collect();
    function.names = vec!["imported".to_string()];
    function.insts = vec![
        LirInst::new(
            CoreOp::LoadLocal,
            LirOperand::Register(300),
            LirOperand::Local(LocalId(300)),
            LirOperand::None,
            None,
            Line::new(1),
        ),
        LirInst::new(
            CoreOp::LoadConst,
            LirOperand::Register(256),
            LirOperand::Const(ConstId(300)),
            LirOperand::None,
            None,
            Line::new(2),
        ),
        LirInst::new(
            CoreOp::LoadImport,
            LirOperand::Register(0),
            LirOperand::ImportSlot(ImportSlot(u16::MAX)),
            LirOperand::Name(NameId(0)),
            None,
            Line::new(3),
        ),
        LirInst::new(
            CoreOp::ReturnNone,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(4),
        ),
    ];
    function.labels = vec![LirLabel {
        id: LabelId(0),
        target: 0,
    }];
    let proto = encode_lir(&function).expect("encode");
    verify_proto(&proto).expect("proto verify");
    let des = decoded(&proto);

    // LOAD_LOCAL r300 L300: wide A + wide B + opcode = 5 words.
    assert_eq!(des[0].op, CoreOp::LoadLocal);
    assert_eq!(des[0].start, 0);
    assert_eq!(des[0].opcode_word, 4);
    assert_eq!(des[0].word_count, 5);
    assert_eq!(des[0].a, 300);
    assert_eq!(des[0].b, 300);
    assert_eq!(
        des[0]
            .wides
            .iter()
            .map(|wide| (wide.slot, wide.value))
            .collect::<Vec<_>>(),
        vec![(0, 300), (1, 300)]
    );
    assert_eq!(des[0].compact, [0, 0, 0]);
    assert_eq!(proto.code[0], wide_prefix_word(0));
    assert_eq!(proto.code[1], 300);
    assert_eq!(proto.code[2], wide_prefix_word(1));
    assert_eq!(proto.code[3], 300);

    // LOAD_CONST r256 k300: wide A/B (B=300), compact C=0.
    assert_eq!(des[1].op, CoreOp::LoadConst);
    assert_eq!(des[1].a, 256);
    assert_eq!(des[1].b, 300);
    assert_eq!((des[1].start, des[1].opcode_word, des[1].word_count), (5, 9, 5));

    // LOAD_IMPORT r0 slot=65535 name=n0: import sentinel is widened.
    assert_eq!(des[2].op, CoreOp::LoadImport);
    assert_eq!(des[2].a, 0);
    assert_eq!(des[2].b, u16::MAX as u32);
    assert_eq!(des[2].c, 0);
    assert_eq!(des[2].word_count, 3);
    assert_eq!(des[2].wides.len(), 1);
    assert_eq!(des[2].wides[0].slot, WIDE_SLOT_B);
    assert!(proto.lines.iter().all(|line| *line >= 1 && *line <= 4));
    assert_eq!(des[3].op, CoreOp::ReturnNone);

    let text = disassemble_proto(&proto);
    assert!(text.contains("wide=[A=300,B=300]"));
    assert!(text.contains("r300"));
    assert!(text.contains("l300"));
    assert!(text.contains("k300"));
    assert!(text.contains("import0") || text.contains("none"));
    assert!(text.contains("LOAD_LOCAL: 1"));
    assert!(text.contains("LOAD_CONST: 1"));
    assert_shared_roundtrip(&proto);
}


#[test]
fn conditional_jump_with_wide_condition_keeps_compact_delta() {
    let mut function = base_lir();
    function.max_registers = 301;
    function.insts = vec![
        LirInst::new(
            CoreOp::JumpIfFalse,
            LirOperand::Register(300),
            LirOperand::None,
            LirOperand::None,
            Some(LabelId(1)),
            Line::new(1),
        ),
        LirInst::new(
            CoreOp::ReturnNone,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(2),
        ),
    ];
    function.labels = vec![
        LirLabel {
            id: LabelId(0),
            target: 0,
        },
        LirLabel {
            id: LabelId(1),
            target: 1,
        },
    ];
    let proto = encode_lir(&function).expect("encode");
    verify_proto(&proto).expect("verify");
    let des = decoded(&proto);
    assert_eq!(des[0].op, CoreOp::JumpIfFalse);
    assert_eq!((des[0].start, des[0].opcode_word, des[0].word_count), (0, 2, 3));
    assert_eq!(des[0].a, 300);
    assert_eq!(des[0].compact, [0, 1, 0]);
    assert_eq!(des[0].wides.len(), 1);
    assert_eq!(des[0].wides[0].slot, WIDE_SLOT_A);
    let jump = des[0].jump.as_ref().unwrap();
    assert_eq!(jump.encoding, JumpEncoding::Relative16);
    assert_eq!(jump.delta, Some(1));
    assert_eq!(jump.target, des[1].start);
    assert_eq!(des[1].start, 3);
}


#[test]
fn wide_descriptor_operand_index() {
    let mut function = base_lir();
    function.max_registers = 1;
    function.calls = (0..301)
        .map(|_| lir::CallDesc {
            callee: LirValue::Reg(0),
            args: Vec::new(),
            kwargs: Vec::new(),
            discard: false,
        })
        .collect();
    function.insts = vec![
        LirInst::new(
            CoreOp::Call,
            LirOperand::Register(0),
            LirOperand::CallDesc(300),
            LirOperand::None,
            None,
            Line::new(1),
        ),
        LirInst::new(
            CoreOp::ReturnNone,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(2),
        ),
    ];
    function.labels = vec![LirLabel {
        id: LabelId(0),
        target: 0,
    }];
    let proto = encode_lir(&function).expect("encode");
    verify_proto(&proto).expect("proto verify");
    let des = decoded(&proto);
    assert_eq!(des[0].op, CoreOp::Call);
    assert_eq!(des[0].a, 0);
    assert_eq!(des[0].b, 300);
    assert_eq!(des[0].word_count, 3);
    assert_eq!(des[0].wides, vec![WideOperand {
        slot: WIDE_SLOT_B,
        prefix_ip: 0,
        value: 300,
    }]);
    assert_eq!(des[0].compact, [0, 0, 0]);
    let text = disassemble_proto(&proto);
    assert!(text.contains("b=call[300]"));
    assert!(text.contains("wide=[B=300]"));
}


#[test]
fn conditional_jump_relaxes_to_wide_absolute_when_delta_exceeds_i16() {
    let n = 33_000usize;
    let mut function = base_lir();
    function.name = "far_branch".to_string();
    function.max_registers = 1;
    let mut insts = Vec::with_capacity(n);
    insts.push(LirInst::new(
        CoreOp::JumpIfFalse,
        LirOperand::Register(0),
        LirOperand::None,
        LirOperand::None,
        Some(LabelId(1)),
        Line::new(1),
    ));
    for _ in 1..n - 1 {
        insts.push(LirInst::new(
            CoreOp::LoadNone,
            LirOperand::Register(0),
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(2),
        ));
    }
    insts.push(LirInst::new(
        CoreOp::ReturnNone,
        LirOperand::None,
        LirOperand::None,
        LirOperand::None,
        None,
        Line::new(3),
    ));
    function.insts = insts;
    function.labels = vec![
        LirLabel {
            id: LabelId(0),
            target: 0,
        },
        LirLabel {
            id: LabelId(1),
            target: (n - 1) as u32,
        },
    ];
    verify_lir_function(&function).expect("LIR verifies");
    let proto = encode_lir(&function).expect("encode");
    verify_proto(&proto).expect("proto verifies");
    assert_eq!(proto.code.len(), n + 2, "wide jump adds prefix+raw word");

    let des = decoded(&proto);
    assert_eq!(des.len(), n);
    let first = &des[0];
    assert_eq!(first.op, CoreOp::JumpIfFalse);
    assert_eq!(first.start, 0);
    assert_eq!(first.opcode_word, 2);
    assert_eq!(first.word_count, 3);
    assert_eq!(first.a, 0);
    assert_eq!(first.wides.len(), 1);
    assert_eq!(first.wides[0].slot, WIDE_SLOT_JUMP);
    let jump = first.jump.as_ref().unwrap();
    assert_eq!(jump.encoding, JumpEncoding::WideAbsolute);
    assert_eq!(jump.delta, None);
    assert_eq!(jump.target, (n + 1) as u32);
    assert_eq!(first.wides[0].value, jump.target);
    let last = des.last().unwrap();
    assert_eq!(last.start, jump.target);
    assert_eq!(last.op, CoreOp::ReturnNone);
    assert_eq!(last.word_count, 1);
    // Opcode word has no leftover compact delta bits in wide mode.
    assert_eq!(proto.code[first.opcode_word as usize], CoreOp::JumpIfFalse.opcode() as u32);

    let text = disassemble_proto(&proto);
    assert!(text.contains("target=@"));
    assert!(text.contains("(abs)"));
    assert!(text.contains("wide=[J="));
    assert!(text.contains("JUMP_IF_FALSE: 1"));
    assert!(text.contains("LOAD_NONE: 32998"));
    assert!(text.contains("RETURN_NONE: 1"));
}


#[test]
fn compact_and_wide_absolute_unconditional_jumps() {
    let mut proto = minimal_proto();
    // JUMP at 0 with compact delta +1 targets word 1 (ReturnNone).
    proto.code = vec![
        jump24_word(CoreOp::Jump, 1),
        compact_instruction_word(CoreOp::ReturnNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 1];
    verify_proto(&proto).expect("compact jump verifies");
    let des = decoded(&proto);
    let jump = des[0].jump.as_ref().unwrap();
    assert_eq!(jump.encoding, JumpEncoding::Relative24);
    assert_eq!(jump.delta, Some(1));
    assert_eq!(jump.target, 1);

    // Backward compact LOOP_JUMP at word 1 to word 0 (delta -1).
    proto.code = vec![
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
        jump24_word(CoreOp::LoopJump, -1),
    ];
    proto.lines = vec![1, 1];
    verify_proto(&proto).expect("compact loop jump verifies");
    let des = decoded(&proto);
    let jump = des[1].jump.as_ref().unwrap();
    assert_eq!(jump.encoding, JumpEncoding::Relative24);
    assert_eq!(jump.delta, Some(-1));
    assert_eq!(jump.target, 0);

    // Wide absolute JUMP / LOOP_JUMP targeting word 0 from jump start word 1.
    for op in [CoreOp::Jump, CoreOp::LoopJump] {
        proto.code = vec![
            compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
            wide_prefix_word(WIDE_SLOT_JUMP),
            0,
            op.opcode() as u32,
        ];
        proto.lines = vec![1, 2, 2, 2];
        verify_proto(&proto).unwrap_or_else(|errors| {
            panic!("wide {op:?} verifies: {errors:?}")
        });
        let des = decoded(&proto);
        let jump = des[1].jump.as_ref().unwrap();
        assert_eq!(jump.encoding, JumpEncoding::WideAbsolute);
        assert_eq!(jump.delta, None);
        assert_eq!(jump.target, 0);
        assert_eq!(des[1].start, 1);
        assert_eq!(des[1].opcode_word, 3);
        assert_eq!(des[1].word_count, 3);
        let text = disassemble_proto(&proto);
        assert!(text.contains("target=@0 (abs)"));
    }
}


// ---- verifier rejections --------------------------------------------------

#[test]
fn verifier_accepts_minimal_and_try_await_helpers() {
    verify_proto(&minimal_proto()).expect("minimal proto");
    verify_proto(&proto_with_try_state()).expect("try-state proto");
    verify_proto(&proto_with_await()).expect("await proto");
}


#[test]
fn verifier_rejects_unknown_opcode_and_malformed_wide_layout() {
    let mut proto = minimal_proto();
    proto.code = vec![0xFA];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MalformedCode(DecodeError::UnknownOpcode { opcode: 0xFA, .. })),
        "unknown opcode",
    );

    // Truncated WIDE prefix (no raw word).
    proto.code = vec![wide_prefix_word(0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MalformedCode(DecodeError::TruncatedWideOperand { .. })),
        "truncated wide",
    );

    // Invalid WIDE slot selector.
    proto.code = vec![wide_prefix_word(4), 0];
    proto.lines = vec![1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MalformedCode(DecodeError::InvalidWideSlot { slot: 4, .. })),
        "invalid wide slot",
    );

    // Reserved bits in WIDE prefix word.
    proto.code = vec![(wide_prefix_word(0) | 0x0001_0000), 300, 0];
    proto.lines = vec![1, 1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MalformedCode(DecodeError::ReservedWideBits { .. })),
        "reserved wide bits",
    );

    // Duplicate WIDE slot.
    proto.code = vec![
        wide_prefix_word(0),
        300,
        wide_prefix_word(0),
        300,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
    ];
    proto.lines = vec![1; 5];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MalformedCode(DecodeError::DuplicateWideSlot { slot: 0, .. })),
        "duplicate wide slot",
    );

    // Redundant WIDE for a value that fits compactly.
    let mut proto = minimal_proto();
    proto.max_registers = 8;
    proto.code = vec![
        wide_prefix_word(0),
        5,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::RedundantWide { slot: 0, value: 5, .. }),
        "redundant wide",
    );

    // Non-canonical WIDE prefix order (B before A).
    let mut proto = minimal_proto();
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_B),
        300,
        wide_prefix_word(WIDE_SLOT_A),
        301,
        compact_instruction_word(CoreOp::MoveReg, 0, 0, 0),
    ];
    proto.lines = vec![1, 1, 1, 1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::NonCanonicalWideOrder { previous_slot: 1, slot: 0, .. }),
        "non-canonical wide order",
    );

    // WIDE slot that is not an operand of the opcode.
    let mut proto = minimal_proto();
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_JUMP),
        0,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::WideSlotNotOperand { slot: 3, .. }),
        "wide jump slot on non-jump",
    );
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_B),
        300,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::WideSlotNotOperand { slot: 1, .. }),
        "wide B on LoadNone",
    );

    // Compact field must be zero when the slot is widened.
    let mut proto = minimal_proto();
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_A),
        300,
        compact_instruction_word(CoreOp::LoadNone, 7, 0, 0),
    ];
    proto.lines = vec![1, 1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::WideCompactNonZero { slot: 0, .. }),
        "compact field nonzero for widened slot",
    );

    // Unused operand slot must be zero.
    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::ReturnNone, 1, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::UnusedOperandNonZero { slot: "a", .. }),
        "unused operand nonzero",
    );

    // Wide absolute jump must zero its compact target field bits.
    let mut proto = minimal_proto();
    proto.code = vec![
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
        wide_prefix_word(WIDE_SLOT_JUMP),
        0,
        (CoreOp::Jump.opcode() as u32) | (1 << 8),
    ];
    proto.lines = vec![1, 2, 2, 2];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::JumpReservedBitsNonZero { .. }),
        "wide jump reserved bits",
    );
}


#[test]
fn verifier_rejects_operand_bounds_and_layout_failures() {
    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::LoadNone, 1, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::OperandOutOfRange { slot: "a", .. }),
        "register out of range",
    );

    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::LoadLocal, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::OperandOutOfRange { slot: "b", .. }),
        "local slot out of range",
    );

    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::LoadConst, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::OperandOutOfRange { slot: "b", .. }),
        "constant out of range",
    );

    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::LoadName, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::OperandOutOfRange { slot: "b", .. }),
        "name out of range",
    );

    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::Call, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptorRef { table: "calls", .. }),
        "call descriptor out of range",
    );

    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::LoadCapture, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::OperandOutOfRange { slot: "b", .. }),
        "capture out of range",
    );

    let mut proto = minimal_proto();
    proto.code = vec![conditional_jump_word(CoreOp::JumpIfBound, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::OperandOutOfRange { slot: "a", .. }),
        "param out of range",
    );

    let mut proto = minimal_proto();
    proto.max_registers = 2;
    proto.code = vec![compact_instruction_word(CoreOp::ClearTemps, 2, 1, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidOperand { reason, .. } if reason.contains("CLEAR_TEMPS")),
        "invalid clear temps range",
    );

    let mut proto = minimal_proto();
    proto.max_registers = 2;
    proto.for_descs = vec![CoreForDesc::PrepareIter];
    proto.code = vec![compact_instruction_word(CoreOp::ForPrepare, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidOperand { reason, .. } if reason.contains("loop block")),
        "loop block exceeds frame",
    );

    let mut proto = min_flow_kind_proto();
    proto.code = vec![compact_instruction_word(CoreOp::SetTryJump, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidFlowKind { value: 0, .. }),
        "invalid flow kind",
    );

    // Frame layout and line table rejections.
    let mut proto = minimal_proto();
    proto.lines.clear();
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::LineTableLength { .. }),
        "line table length",
    );

    let mut proto = minimal_proto();
    proto.entry = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::EntryNotFirst { entry: 1 }),
        "entry not first",
    );

    let mut proto = minimal_proto();
    proto.code.clear();
    proto.lines.clear();
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::EmptyCode),
        "empty code",
    );

    let mut proto = minimal_proto();
    proto.local_count = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::FrameLayout { .. }),
        "local count mismatch",
    );

    let mut proto = minimal_proto();
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_A),
        300,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 2, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::LineMismatch { ip: 1, .. }),
        "line mismatch within instruction",
    );

    let mut proto = minimal_proto();
    proto.code = vec![jump24_word(CoreOp::Jump, 5)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidJumpTarget { .. }),
        "jump target out of range",
    );

    // Target at a raw operand word (mid-instruction) is rejected.
    let mut proto = minimal_proto();
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_A),
        300,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
        jump24_word(CoreOp::Jump, -2),
    ];
    proto.lines = vec![1, 1, 1, 2];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidJumpTarget { .. }),
        "jump target mid-instruction",
    );
}


#[test]
fn verifier_rejects_invalid_construct_and_for_descriptor_modes() {
    let mut proto = minimal_proto();
    proto.max_registers = 2;
    proto.constructs = vec![CoreConstructDesc::CheckHead {
        head: CoreValue::Register(0),
    }];
    proto.code = vec![compact_instruction_word(CoreOp::Construct, 1, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidOperand { slot: "a", reason, .. } if reason.contains("CheckHead")),
        "CheckHead with destination",
    );

    let mut proto = minimal_proto();
    proto.max_registers = 4;
    proto.for_descs = vec![CoreForDesc::PrepareIter];
    proto.code = vec![compact_instruction_word(CoreOp::ForNext, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptor { table: "for_descs", .. }),
        "ForNext with PrepareIter",
    );

    let mut proto = minimal_proto();
    proto.max_registers = 4;
    proto.for_descs = vec![CoreForDesc::IterNext {
        item: 0,
        done: 0,
        backedge_safepoint: false,
        clear: None,
    }];
    proto.code = vec![compact_instruction_word(CoreOp::ForPrepare, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptor { table: "for_descs", .. }),
        "ForPrepare with IterNext",
    );
}


#[test]
fn verifier_rejects_invalid_exception_ranges_and_try_states() {
    let mut proto = proto_with_try_state();
    proto.exception_table[0].start = 1;
    proto.exception_table[0].end = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidExceptionRange { .. }),
        "empty exception range",
    );

    let mut proto = proto_with_try_state();
    proto.exception_table[0].end = 99;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidExceptionRange { .. }),
        "exception range beyond code",
    );

    let mut proto = proto_with_try_state();
    proto.exception_table[0].target = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidExceptionHandler { reason, .. } if reason.contains("target")),
        "handler target mismatch",
    );

    let mut proto = proto_with_try_state();
    proto.exception_table[0].waterline = 9;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidExceptionHandler { .. }),
        "handler waterline exceeds frame",
    );

    let mut proto = proto_with_try_state();
    proto.try_states[0].id = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidTryState { .. }),
        "try state id mismatch",
    );

    let mut proto = proto_with_try_state();
    proto.try_states[0].handler = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidTryState { .. }),
        "try state handler not BindCaught",
    );

    let mut proto = proto_with_try_state();
    proto.try_states[0].landing = 9;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidTryState { .. }),
        "try state landing out of range",
    );

    let mut proto = proto_with_try_state();
    proto.try_states[0].catch_register = 5;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidTryState { .. }),
        "catch register out of range",
    );

    // Exception range starting in the middle of a widened instruction.
    let mut proto = proto_with_try_state();
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_A),
        300,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
        compact_instruction_word(CoreOp::ReturnNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 1, 1, 2];
    proto.try_states.clear();
    proto.exception_table = vec![CoreExceptionHandler {
        start: 1,
        end: 3,
        target: 0,
        action: CoreHandlerAction::Catch,
        try_id: 0,
        waterline: 0,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidExceptionRange { reason, .. } if reason.contains("start")),
        "exception range start mid-instruction",
    );
}


#[test]
fn verifier_rejects_invalid_await_metadata() {
    // Missing metadata for an AWAIT instruction.
    let mut proto = proto_with_await();
    proto.awaits.clear();
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MissingAwaitMeta { ip: 0 }),
        "missing await metadata",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].await_ip = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await_ip not AWAIT",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].resume_ip = 9;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "resume out of range",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].line = 99;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await line mismatch",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].result_register = 1;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await result register mismatch",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].task_register = 0;
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await task register mismatch",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].spilled_slots = vec![1, 1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await duplicate spilled slots",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].spilled_slots = vec![5];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await spilled slot out of range",
    );

    let mut proto = proto_with_await();
    proto.awaits[0].error_handler = Some(0);
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "await error pairing",
    );

    let mut proto = proto_with_await();
    proto.awaits.push(proto.awaits[0].clone());
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidAwait { .. }),
        "duplicate await metadata",
    );

    // Two AWAIT instructions but only one metadata record.
    let mut proto = proto_with_await();
    proto.code = vec![
        compact_instruction_word(CoreOp::Await, 0, 1, 0),
        compact_instruction_word(CoreOp::Await, 0, 1, 0),
    ];
    proto.lines = vec![4, 4];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MissingAwaitMeta { ip: 1 }),
        "await second instruction uncovered",
    );
}


#[test]
fn verifier_rejects_invalid_inline_ranges_and_metadata_references() {
    let mut proto = minimal_proto();
    proto.inline_ranges = vec![CoreInlineCleanupRange {
        start: 1,
        end: 1,
        clear: CoreWatermark::new(0, 0),
        result_register: None,
        cleanup: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidInlineRange { .. }),
        "empty inline range",
    );

    let mut proto = minimal_proto();
    proto.max_registers = 2;
    proto.cleanups = vec![CoreCleanupPoint {
        line: 1,
        base: 1,
        end: 2,
    }];
    proto.inline_ranges = vec![CoreInlineCleanupRange {
        start: 0,
        end: 1,
        clear: CoreWatermark::new(5, 0),
        result_register: Some(9),
        cleanup: Some(3),
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidInlineRange { reason, .. } if reason.contains("watermark")),
        "inline clear watermark",
    );
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidInlineRange { reason, .. } if reason.contains("result_register")),
        "inline result register",
    );
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidInlineRange { reason, .. } if reason.contains("cleanup")),
        "inline cleanup id",
    );

    // Inline range ending mid-instruction.
    let mut proto = minimal_proto();
    proto.max_registers = 400;
    proto.code = vec![
        wide_prefix_word(WIDE_SLOT_A),
        300,
        compact_instruction_word(CoreOp::LoadNone, 0, 0, 0),
        compact_instruction_word(CoreOp::ReturnNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 1, 1, 2];
    proto.inline_ranges = vec![CoreInlineCleanupRange {
        start: 0,
        end: 1,
        clear: CoreWatermark::new(0, 0),
        result_register: None,
        cleanup: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidInlineRange { reason, .. } if reason.contains("end")),
        "inline range end mid-instruction",
    );

    // Descriptor table references: call operands, patterns, constructs, for, finally.
    let mut proto = minimal_proto();
    proto.calls = vec![CoreCallDesc {
        callee: CoreValue::Register(9),
        args: vec![CoreValue::Const(0)],
        kwargs: Vec::new(),
        discard: false,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptor { table: "calls", .. }),
        "call descriptor bounds",
    );

    let mut proto = minimal_proto();
    proto.patterns = vec![CorePattern::List(vec![CorePattern::Bind(
        CoreBindingTarget::Register(9),
    )])];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptor { table: "patterns", .. }),
        "pattern binding register",
    );

    let mut proto = minimal_proto();
    proto.constructs = vec![CoreConstructDesc::PrepareHead {
        head: CoreValue::Register(0),
        name: 0,
        variant_selected: 9,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptor { table: "constructs", .. }),
        "construct descriptor register",
    );

    let mut proto = minimal_proto();
    proto.for_descs = vec![CoreForDesc::IterNext {
        item: 0,
        done: 9,
        backedge_safepoint: false,
        clear: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidDescriptor { table: "for_descs", .. }),
        "for desc done target",
    );

    let mut proto = proto_with_try_state();
    proto.finally_descs = vec![CoreFinallyDesc {
        try_id: 5,
        after: 0,
        outer: None,
        outer_jump: None,
        break_target: None,
        continue_target: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidFinallyDesc { .. }),
        "finally try id",
    );

    let mut proto = proto_with_try_state();
    proto.finally_descs = vec![CoreFinallyDesc {
        try_id: 0,
        after: 0,
        outer: Some(CoreFinallyOuter {
            try_id: 0,
            finally: 9,
        }),
        outer_jump: None,
        break_target: None,
        continue_target: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidFinallyDesc { .. }),
        "finally outer target",
    );

    // A valid outer must not mask validation of outer_jump,
    // break_target, or continue_target.
    let mut proto = proto_with_try_state();
    proto.finally_descs = vec![CoreFinallyDesc {
        try_id: 0,
        after: 0,
        outer: Some(CoreFinallyOuter {
            try_id: 0,
            finally: 0,
        }),
        outer_jump: Some(CoreFinallyOuter {
            try_id: 0,
            finally: 9,
        }),
        break_target: None,
        continue_target: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidFinallyDesc { .. }),
        "finally outer_jump target masked by outer",
    );

    let mut proto = proto_with_try_state();
    proto.finally_descs = vec![CoreFinallyDesc {
        try_id: 0,
        after: 0,
        outer: Some(CoreFinallyOuter {
            try_id: 0,
            finally: 0,
        }),
        outer_jump: None,
        break_target: Some(9),
        continue_target: None,
    }];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::InvalidFinallyDesc { .. }),
        "finally break target masked by outer",
    );
}


#[test]
fn encode_lir_reports_lir_verification_failure() {
    let mut function = base_lir();
    function.insts = vec![LirInst::new(
        CoreOp::Jump,
        LirOperand::None,
        LirOperand::None,
        LirOperand::None,
        None,
        Line::new(1),
    )];
    function.labels = vec![LirLabel {
        id: LabelId(0),
        target: 0,
    }];
    let error = encode_lir(&function).expect_err("missing jump target must fail");
    assert!(matches!(error, EncodeError::LirVerificationFailed(_)));
}


#[test]
fn core_opcode_allowlist_has_73_bytes_and_decoder_rejects_out_of_range() {
    assert_eq!(CORE_OPCODE_COUNT, 73);
    assert_eq!(CoreOp::ALL.len(), 73);
    let mut proto = minimal_proto();
    proto.code = vec![compact_instruction_word(CoreOp::Wide, 0, 0, 0)];
    proto.lines = vec![1];
    expect_error(
        &proto,
        |error| matches!(error, VerifyError::MalformedCode(DecodeError::TruncatedWideOperand { .. })),
        "bare WIDE word",
    );
    // A valid proto's opcode totals never include the WIDE prefix opcode.
    proto.code = vec![compact_instruction_word(CoreOp::ReturnNone, 0, 0, 0)];
    let totals = opcode_totals(&proto);
    assert_eq!(totals, vec![(CoreOp::ReturnNone, 1)]);
}
