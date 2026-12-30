use super::*;


// ---- end-to-end pipeline tests -------------------------------------------

#[test]
fn end_to_end_closures_calls_defaults_methods_and_shared_mirror() {
    let program = encode_program(
        r#"
function outer(a = 1) {
  inner = (b) => b + a
  xs = [a, 2]
  xs.append(a)
  label = "hi"
  m = { "k": a }
  return inner(xs.length())
}
result = outer()
"#,
    );
    let outer_lir = lir_named(&program, "outer");
    let outer = proto_named(&program, "outer");
    let inner = proto_named(&program, "<function>");
    let root = proto_named(&program, "<module>");
    for (lir, proto) in &program {
        assert_proto_matches_lir(lir, proto);
    }
    assert!(outer.is_function);
    assert_eq!(outer.self_slot, Some(0));
    assert!(!outer.params.is_empty());
    assert_eq!(inner.self_slot, None);
    assert!(!inner.capture_names.is_empty());
    assert_eq!(root.is_function, false);
    assert!(!outer.calls.is_empty(), "inner call descriptor");
    assert!(!outer.methods.is_empty(), "method call descriptor");
    assert!(!outer.list_descs.is_empty());
    assert!(!outer.map_descs.is_empty());
    assert!(!outer.constants.is_empty());
    assert!(outer_lir.insts.iter().any(|inst| inst.op == CoreOp::MakeClosure));
    let decoded_inner = decoded(inner);
    assert!(decoded_inner.iter().any(|inst| inst.op == CoreOp::Add));
    assert!(decoded_inner.iter().any(|inst| inst.op == CoreOp::LoadCapture));
    let decoded_outer = decoded(outer);
    let make_closure = decoded_outer
        .iter()
        .find(|inst| inst.op == CoreOp::MakeClosure)
        .expect("MAKE_CLOSURE");
    let lir_make_closure = outer_lir
        .insts
        .iter()
        .find(|inst| inst.op == CoreOp::MakeClosure)
        .expect("LIR MAKE_CLOSURE");
    let LirOperand::Proto(proto_id) = lir_make_closure.b else {
        panic!("expected proto operand");
    };
    assert_eq!(make_closure.b, proto_id.0);
    assert_eq!(make_closure.op.name(), "MAKE_CLOSURE");

    // Disassembly includes readable code, metadata, and static opcode totals.
    let text = disassemble_proto(outer);
    assert!(text.contains("core proto \"outer\""));
    assert!(text.contains("params:"));
    assert!(text.contains("descriptors:"));
    assert!(text.contains("methods ("));
    assert!(text.contains("metadata:"));
    assert!(text.contains("opcode totals:"));
    assert!(text.contains("LOAD_CONST:"));
    assert!(text.contains("CALL:"));
    assert!(text.contains("; line "));
    // Opcode totals sum to the number of decoded instructions.
    let totals = opcode_totals(outer);
    assert_eq!(
        totals.iter().map(|(_, count)| *count).sum::<usize>(),
        decoded(outer).len()
    );
    let mut sorted = totals.clone();
    sorted.sort_by_key(|(op, _)| op.opcode());
    assert_eq!(totals, sorted);
    assert_eq!(disassemble_program(&program.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>())
        .contains("program opcode totals"), true);

    // Send mirror roundtrip for every proto (including string/container literals).
    for (_, proto) in &program {
        assert_shared_roundtrip(proto);
    }
}


#[test]
fn end_to_end_loops_descriptor_modes_and_jumps() {
    let program = encode_program(
        r#"
function loops(xs, n) {
  total = 0
  while n > 0 {
    n = n - 1
    if n == 1 { continue }
    total += n
  }
  for x in xs {
    if x == 0 { break }
    total = total + x
  }
  for i in range(3) { total = total + i }
  for i in range(n) { total = total + i }
  for [i, v] in enumerate(xs) { total = total + i + v }
  for pair in enumerate(xs) { total = total + 1 }
  return total
}
"#,
    );
    let lir = lir_named(&program, "loops");
    let proto = proto_named(&program, "loops");
    assert_proto_matches_lir(lir, proto);

    let descs = decoded(proto);
    let starts: BTreeSet<u32> = descs.iter().map(|inst| inst.start).collect();
    let mut modes = BTreeSet::new();
    for desc in &proto.for_descs {
        let mode = match desc {
            CoreForDesc::PrepareIter => "prepare-iter",
            CoreForDesc::PrepareRange { .. } => "prepare-range",
            CoreForDesc::ValidateEnumerate { .. } => "validate-enumerate",
            CoreForDesc::IterNext { done, .. } | CoreForDesc::RangeNext { done, .. } => {
                assert!(starts.contains(done), "done target @{done} is not an instruction start");
                "next"
            }
        };
        if !matches!(desc, CoreForDesc::IterNext { .. } | CoreForDesc::RangeNext { .. }) {
            modes.insert(mode);
        } else if matches!(desc, CoreForDesc::IterNext { .. }) {
            modes.insert("iter-next");
        } else {
            modes.insert("range-next");
        }
    }
    for expected in [
        "prepare-iter",
        "prepare-range",
        "validate-enumerate",
        "iter-next",
        "range-next",
    ] {
        assert!(modes.contains(expected), "missing ForDesc mode {expected}: {modes:?}");
    }
    let mut saw_for_prepare = false;
    let mut saw_for_next = false;
    for inst in &descs {
        match inst.op {
            CoreOp::ForPrepare => {
                saw_for_prepare = true;
                match &proto.for_descs[inst.b as usize] {
                    CoreForDesc::PrepareIter
                    | CoreForDesc::PrepareRange { .. }
                    | CoreForDesc::ValidateEnumerate { .. } => {}
                    other => panic!("unexpected FOR_PREPARE descriptor {other:?}"),
                }
            }
            CoreOp::ForNext => {
                saw_for_next = true;
                assert!(matches!(
                    &proto.for_descs[inst.b as usize],
                    CoreForDesc::IterNext { .. } | CoreForDesc::RangeNext { .. }
                ));
            }
            _ => {}
        }
    }
    assert!(saw_for_prepare && saw_for_next);
    let loop_jumps: Vec<_> = descs
        .iter()
        .filter(|inst| inst.op == CoreOp::LoopJump)
        .collect();
    assert!(!loop_jumps.is_empty());
    assert!(loop_jumps.iter().any(|inst| {
        let jump = inst.jump.as_ref().unwrap();
        jump.encoding == JumpEncoding::Relative24
            && jump.delta.is_some_and(|delta| delta < 0)
            && jump.target < inst.start
            && starts.contains(&jump.target)
    }));
    let text = disassemble_proto(proto);
    assert!(text.contains("for_descs ("));
    assert!(text.contains("PrepareRange"));
    assert!(text.contains("ValidateEnumerate"));
    assert!(text.contains("LOOP_JUMP:"));
    assert!(text.contains("FOR_PREPARE:"));
    assert!(text.contains("FOR_NEXT:"));
}


#[test]
fn end_to_end_patterns_constructs_and_descriptor_tables() {
    let program = encode_program(
        r#"
record Point { x, y }
enum Shape { Circle { r }, Point, Rect { w, h } }
function describe(v, n) {
  label = match v {
    Shape.Circle { r } if r > 0 => f"big {n}"
    Shape.Circle => "circle"
    Shape.Point => "point"
    Shape.Rect { w, h } => "rect"
    _ => "other"
  }
  p = Point { x: n, y: length(label) }
  c = Shape.Circle { r: p.x }
  return [label, p, c]
}
ns = Shape
v = ns.Circle { r: 1 }
"#,
    );
    let describe = proto_named(&program, "describe");
    let describe_lir = lir_named(&program, "describe");
    let root = proto_named(&program, "<module>");
    for (lir, proto) in &program {
        assert_proto_matches_lir(lir, proto);
    }

    assert!(!describe.patterns.is_empty());
    assert!(!describe.constructs.is_empty());
    assert!(!describe.variant_heads.is_empty());
    assert!(!describe.list_descs.is_empty());
    assert!(!describe.format_descs.is_empty());
    assert!(describe
        .patterns
        .iter()
        .any(|pattern| matches!(pattern, CorePattern::Variant { .. })));
    assert!(any_pattern_literal_or_bind(&describe.patterns));

    let has_check_head = describe
        .constructs
        .iter()
        .any(|desc| matches!(desc, CoreConstructDesc::CheckHead { .. }));
    let has_prepare_head = describe
        .constructs
        .iter()
        .any(|desc| matches!(desc, CoreConstructDesc::PrepareHead { .. }));
    assert!(has_check_head, "expected CheckHead mode");
    assert!(has_prepare_head, "expected PrepareHead mode");
    let decoded_describe = decoded(describe);
    let construct_insts: Vec<_> = decoded_describe
        .iter()
        .filter(|inst| inst.op == CoreOp::Construct)
        .collect();
    assert_eq!(construct_insts.len(), describe.constructs.len());
    assert!(construct_insts.iter().any(|inst| {
        matches!(
            describe.constructs.get(inst.b as usize),
            Some(CoreConstructDesc::CheckHead { .. })
        ) && inst.a == 0
    }));
    assert!(construct_insts.iter().any(|inst| {
        matches!(
            describe.constructs.get(inst.b as usize),
            Some(CoreConstructDesc::PrepareHead { .. })
        ) && inst.a < describe.max_registers as u32
    }));
    assert!(describe.constructs.iter().any(|desc| {
        matches!(desc, CoreConstructDesc::Construct { .. })
    }));
    let dotted = root.constructs.iter().any(|desc| {
        matches!(
            desc,
            CoreConstructDesc::Construct {
                head: CoreConstructHead::Dotted { .. },
                ..
            }
        )
    });
    assert!(dotted, "root module should contain a Dotted construct head");
    assert!(describe_lir.insts.iter().any(|inst| inst.op == CoreOp::TestPattern));
    let text = disassemble_proto(describe);
    assert!(text.contains("patterns ("));
    assert!(text.contains("constructs ("));
    assert!(text.contains("variant_heads ("));
    assert!(text.contains("CheckHead"));
    assert!(text.contains("PrepareHead"));
    assert!(text.contains("TEST_PATTERN:"));
    assert!(text.contains("CONSTRUCT:"));
}


#[test]
fn end_to_end_exceptions_await_and_metadata() {
    let program = encode_program(
        r#"
async function work(x) {
  total = 0
  try {
    value = await x
    if value < 0 { throw "neg" }
    total = value
  } catch e {
    total = 0
    print(e)
  } finally {
    print("done")
  }
  return total
}
"#,
    );
    let lir = lir_named(&program, "work");
    let proto = proto_named(&program, "work");
    assert_proto_matches_lir(lir, proto);

    assert!(proto.is_async);
    assert_eq!(proto.awaits.len(), lir.awaits.len());
    assert_eq!(proto.awaits.len(), 1);
    assert_eq!(proto.try_states.len(), lir.try_states.len());
    assert!(!proto.try_states.is_empty());
    assert_eq!(proto.exception_table.len(), lir.exception_table.len());
    assert!(!proto.exception_table.is_empty());
    assert!(!proto.binding_targets.is_empty());
    assert_eq!(proto.cleanups.len(), lir.cleanups.len());

    let descs = decoded(proto);
    let starts: BTreeSet<u32> = descs.iter().map(|inst| inst.start).collect();
    let by_start: HashMap<u32, &DecodedInst> = descs.iter().map(|inst| (inst.start, inst)).collect();
    let meta = &proto.awaits[0];
    assert_eq!(meta.line, lir.awaits[0].line.get());
    let await_inst = by_start[&meta.await_ip];
    assert_eq!(await_inst.op, CoreOp::Await);
    assert_eq!(await_inst.a, meta.result_register as u32);
    assert_eq!(await_inst.b, meta.task_register as u32);
    assert_eq!(proto.line_for(meta.await_ip as usize), meta.line);
    assert!(starts.contains(&meta.resume_ip));
    assert_eq!(meta.error_handler, Some(proto.try_states[meta.error_try_id.unwrap() as usize].handler));
    assert!(meta.error_handler.is_some());
    if let Some(handler) = meta.error_handler {
        assert_eq!(by_start[&handler].op, CoreOp::BindCaught);
    }
    for state in &proto.try_states {
        assert!(starts.contains(&state.handler));
        assert!(starts.contains(&state.landing));
        assert_eq!(by_start[&state.handler].op, CoreOp::BindCaught);
    }
    for handler in &proto.exception_table {
        assert!(starts.contains(&handler.start));
        assert!(
            handler.end == proto.code.len() as u32 || starts.contains(&handler.end)
        );
        assert!(starts.contains(&handler.target));
    }
    let decoded_bind_caught = descs
        .iter()
        .filter(|inst| inst.op == CoreOp::BindCaught)
        .next()
        .expect("BIND_CAUGHT instruction");
    assert!((decoded_bind_caught.a as usize) < proto.binding_targets.len());
    // At least one catch target is a register/local landing target.
    assert!(proto.binding_targets.iter().any(|target| {
        matches!(target, CoreBindingTarget::Register(_))
    }));

    let text = disassemble_proto(proto);
    assert!(text.contains("awaits ("));
    assert!(text.contains("try_states ("));
    assert!(text.contains("exception_table ("));
    assert!(text.contains("AWAIT:"));
    assert!(text.contains("BIND_CAUGHT:"));
    assert!(text.contains("spilled="));
    assert_shared_roundtrip(proto);
}


// ---- hand-built metadata / mode coverage ---------------------------------

#[test]
fn handbuilt_finally_inline_and_binding_target_modes() {
    let mut function = base_lir_with_locals(&["x"], 2);
    function.name = "hand_finally".to_string();
    function.names = vec!["imp".to_string()];
    function.cleanups = vec![CleanupPoint {
        line: Line::new(1),
        base: 1,
        end: 2,
    }];
    function.binding_targets = vec![
        LirBindingTarget::Register(0),
        LirBindingTarget::Global(GlobalSlot(4)),
        LirBindingTarget::Import {
            slot: ImportSlot(2),
            name: NameId(0),
        },
    ];
    function.insts = vec![
        LirInst::new(
            CoreOp::DispatchFinally,
            LirOperand::FinallyDesc(0),
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(1),
        ),
        LirInst::new(
            CoreOp::BindCaught,
            LirOperand::BindingTargetDesc(0),
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(2),
        ),
        LirInst::new(
            CoreOp::BindCaught,
            LirOperand::BindingTargetDesc(1),
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(3),
        ),
        LirInst::new(
            CoreOp::BindCaught,
            LirOperand::BindingTargetDesc(2),
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(4),
        ),
        LirInst::new(
            CoreOp::Jump,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            Some(LabelId(2)),
            Line::new(5),
        ),
        LirInst::new(
            CoreOp::ReturnNone,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(6),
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
        LirLabel {
            id: LabelId(2),
            target: 5,
        },
    ];
    function.try_states = vec![TryStateMeta {
        id: LirTryId(0),
        handler: LabelId(1),
        landing: LabelId(2),
        catch_register: 0,
        waterline: 1,
    }];
    function.finally_descs = vec![FinallyDesc {
        try_id: LirTryId(0),
        after: LabelId(2),
        outer: Some(FinallyOuterDesc {
            try_id: LirTryId(0),
            finally: LabelId(1),
        }),
        outer_jump: Some(FinallyOuterDesc {
            try_id: LirTryId(0),
            finally: LabelId(2),
        }),
        break_target: Some(LabelId(2)),
        continue_target: Some(LabelId(1)),
    }];
    function.exception_table = vec![LirExceptionHandler {
        start: 0,
        end: 1,
        target: LabelId(1),
        action: LirHandlerAction::Catch,
        try_id: LirTryId(0),
        waterline: 1,
    }];
    function.inline_ranges = vec![InlineCleanupRange {
        start: 0,
        end: 2,
        clear: Watermark::new(1, 2),
        result_register: Some(0),
        cleanup: Some(CleanupId(0)),
    }];
    verify_lir_function(&function).expect("hand-built LIR verifies");
    let proto = encode_lir(&function).expect("encode hand-built LIR");
    verify_proto(&proto).expect("hand-built proto verifies");

    assert_eq!(proto.binding_targets.len(), 3);
    assert_eq!(proto.binding_targets[0], CoreBindingTarget::Register(0));
    assert_eq!(proto.binding_targets[1], CoreBindingTarget::Global(4));
    assert_eq!(
        proto.binding_targets[2],
        CoreBindingTarget::Import {
            slot: 2,
            name: 0
        }
    );
    assert_eq!(proto.finally_descs.len(), 1);
    let desc = &proto.finally_descs[0];
    assert_eq!(desc.try_id, 0);
    assert_eq!(desc.after, 5);
    assert_eq!(
        desc.outer,
        Some(CoreFinallyOuter {
            try_id: 0,
            finally: 1
        })
    );
    assert_eq!(
        desc.outer_jump,
        Some(CoreFinallyOuter {
            try_id: 0,
            finally: 5
        })
    );
    assert_eq!(desc.break_target, Some(5));
    assert_eq!(desc.continue_target, Some(1));
    assert_eq!(proto.try_states[0].handler, 1);
    assert_eq!(proto.try_states[0].landing, 5);
    assert_eq!(proto.exception_table[0].start, 0);
    assert_eq!(proto.exception_table[0].end, 1);
    assert_eq!(proto.exception_table[0].target, 1);
    assert_eq!(proto.inline_ranges.len(), 1);
    assert_eq!(proto.inline_ranges[0].start, 0);
    assert_eq!(proto.inline_ranges[0].end, 2);
    assert_eq!(proto.inline_ranges[0].clear, CoreWatermark::new(1, 2));
    assert_eq!(proto.inline_ranges[0].result_register, Some(0));
    assert_eq!(proto.inline_ranges[0].cleanup, Some(0));
    assert_eq!(proto.cleanups.len(), 1);
    assert_eq!(proto.cleanups[0].line, 1);

    let des = decoded(&proto);
    assert_eq!(des[0].op, CoreOp::DispatchFinally);
    assert_eq!(des[0].a, 0);
    assert_eq!(des[1].op, CoreOp::BindCaught);
    assert_eq!(des[1].a, 0);
    assert_eq!(des[2].a, 1);
    assert_eq!(des[3].a, 2);
    assert_eq!(des[4].op, CoreOp::Jump);
    assert_eq!(des[4].jump.as_ref().unwrap().target, 5);

    let text = disassemble_proto(&proto);
    assert!(text.contains("finally_descs ("));
    assert!(text.contains("binding_targets ("));
    assert!(text.contains("inline_ranges ("));
    assert!(text.contains("DISPATCH_FINALLY:"));
    assert!(text.contains("BIND_CAUGHT:"));
    assert!(text.contains("Global(4)"));
    assert!(text.contains("Import"));
    assert!(text.contains("FinallyDesc"));
}


#[test]
fn handbuilt_for_prepare_without_descriptor_synthesizes_prepare_iter() {
    let mut function = base_lir();
    function.max_registers = 4;
    function.insts = vec![
        LirInst::new(
            CoreOp::ForPrepare,
            LirOperand::Register(0),
            LirOperand::None,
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
    verify_lir_function(&function).expect("LIR verifies");
    let proto = encode_lir(&function).expect("encode");
    verify_proto(&proto).expect("proto verifies");
    assert_eq!(proto.for_descs, vec![CoreForDesc::PrepareIter]);
    let des = decoded(&proto);
    assert_eq!(des[0].op, CoreOp::ForPrepare);
    assert_eq!(des[0].a, 0);
    assert_eq!(des[0].b, 0);
}
