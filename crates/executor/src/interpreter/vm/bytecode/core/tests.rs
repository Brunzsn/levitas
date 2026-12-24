//! Focused core bytecode encoder/decoder/disassembler/verifier tests.

use std::collections::{BTreeSet, HashMap};

use super::*;
use crate::interpreter::vm::bytecode::core_isa::{CoreOp, CORE_OPCODE_COUNT};
use crate::interpreter::vm::compiler::{ModuleContext, RootOptions};
use crate::interpreter::vm::ir::hir::from_ast::lower_program;
use crate::interpreter::vm::ir::hir::HirFunction;
use crate::interpreter::vm::ir::lir::{
    self, lower_functions, verify_lir_function, FinallyDesc, FinallyOuterDesc, InlineCleanupRange,
    LabelId, LFunction, LirBlockSpan, LirBindingTarget, LirExceptionHandler, LirHandlerAction,
    LirInst, LirLabel, LirOperand, LirTryId, LirValue, TryStateMeta, Watermark,
};
use crate::interpreter::vm::ir::passes::normalize_function;
use crate::interpreter::vm::ir::ssa::{
    build_function, verify_function as verify_ssa, CFunction,
};
use crate::interpreter::vm::ir::{
    CleanupId, CleanupPoint, ConstId, GlobalSlot, ImportSlot, Line, LocalDecl, LocalId, NameId,
};
use levitas_core::value::Value;
use levitas_syntax::ast::Stmt;
use levitas_syntax::parse_source;

// ---- shared helpers -------------------------------------------------------

fn module_context(stmts: &[Stmt]) -> ModuleContext {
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

fn lir_functions(source: &str) -> Vec<LFunction> {
    let stmts = parse_source(source).expect("parse");
    let module = module_context(&stmts);
    let mut hir = lower_program(&stmts, &module, RootOptions::default()).expect("AST -> HIR");
    normalize_function(&mut hir);
    let mut ssa = Vec::new();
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
    build_tree(&hir, &mut ssa);
    let functions =
        lower_functions(&ssa).unwrap_or_else(|error| panic!("SSA -> LIR failed: {error}"));
    for function in &functions {
        verify_lir_function(function).unwrap_or_else(|errors| {
            panic!("LIR verify failed for '{}': {errors:?}", function.name)
        });
    }
    functions
}

fn encode_program(source: &str) -> Vec<(LFunction, CoreProto)> {
    lir_functions(source)
        .into_iter()
        .map(|function| {
            let proto = encode_lir(&function).unwrap_or_else(|error| {
                panic!("encode failed for '{}': {error}", function.name)
            });
            verify_proto(&proto).unwrap_or_else(|errors| {
                panic!("proto verify failed for '{}': {errors:?}", function.name)
            });
            (function, proto)
        })
        .collect()
}

fn proto_named<'a>(program: &'a [(LFunction, CoreProto)], name: &str) -> &'a CoreProto {
    &program
        .iter()
        .find(|(function, _)| function.name == name)
        .unwrap_or_else(|| {
            panic!(
                "no proto '{}' in {:?}",
                name,
                program.iter().map(|(f, _)| &f.name).collect::<Vec<_>>()
            )
        })
        .1
}

fn lir_named<'a>(program: &'a [(LFunction, CoreProto)], name: &str) -> &'a LFunction {
    &program
        .iter()
        .find(|(function, _)| function.name == name)
        .unwrap_or_else(|| panic!("no LIR function '{}'", name))
        .0
}

fn decoded(proto: &CoreProto) -> Vec<DecodedInst> {
    decode_all(&proto.code).unwrap_or_else(|error| panic!("decode failed: {error}"))
}

fn assert_proto_matches_lir(lir: &LFunction, proto: &CoreProto) {
    verify_proto(proto).unwrap_or_else(|errors| {
        panic!("verify_proto failed for '{}': {errors:?}", lir.name)
    });
    assert_eq!(proto.lines.len(), proto.code.len(), "word-to-line table length");
    assert_eq!(proto.entry, 0, "entry must be first word");
    let decoded = decoded(proto);
    assert_eq!(
        decoded.len(),
        lir.insts.len(),
        "decoded instruction count must match LIR instruction count"
    );
    let starts: BTreeSet<u32> = decoded.iter().map(|inst| inst.start).collect();
    for (inst, lir_inst) in decoded.iter().zip(&lir.insts) {
        assert_eq!(
            inst.op, lir_inst.op,
            "opcode mismatch at instruction start {}",
            inst.start
        );
        assert_eq!(
            proto.line_for(inst.start as usize),
            lir_inst.line.get(),
            "line mismatch at instruction start {}",
            inst.start
        );
        if let Some(jump) = &inst.jump {
            assert!(
                starts.contains(&jump.target),
                "jump target @{} is not an instruction start",
                jump.target
            );
        }
    }
    // Encoding must be deterministic and repeated disassembly identical.
    let again = encode_lir(lir).expect("re-encode");
    assert_eq!(again.code, proto.code);
    assert_eq!(again.lines, proto.lines);
    assert_eq!(disassemble_proto(&again), disassemble_proto(proto));
}

fn assert_shared_roundtrip(proto: &CoreProto) {
    fn assert_send<T: Send>() {}
    assert_send::<SharedCoreProto>();
    assert_send::<CoreConstant>();
    let shared = proto.to_shared();
    let rebuilt = CoreProto::from_shared(shared.clone());
    assert_eq!(rebuilt.code, proto.code);
    assert_eq!(rebuilt.lines, proto.lines);
    assert_eq!(rebuilt.constants.len(), proto.constants.len());
    for (original, materialized) in proto.constants.iter().zip(&rebuilt.constants) {
        assert_eq!(original.repr(), materialized.repr());
    }
    assert_eq!(disassemble_proto(&rebuilt), disassemble_proto(proto));
    let via_borrow = shared.to_proto();
    assert_eq!(via_borrow.code, proto.code);
    // Shared mirror debug formatting must be stable across clones.
    assert_eq!(format!("{:?}", shared), format!("{:?}", shared.clone()));
}

fn base_lir() -> LFunction {
    LFunction {
        name: "<test>".to_string(),
        is_function: true,
        is_async: false,
        flow_line_zero: false,
        repl_result: false,
        params: Vec::new(),
        self_slot: None,
        locals: Vec::new(),
        capture_sources: Vec::new(),
        capture_names: Vec::new(),
        local_count: 0,
        temp_base: 0,
        max_registers: 1,
        copy_scratch_local: None,
        constants: Vec::new(),
        names: Vec::new(),
        cleanups: Vec::new(),
        value_registers: HashMap::new(),
        insts: vec![LirInst::new(
            CoreOp::ReturnNone,
            LirOperand::None,
            LirOperand::None,
            LirOperand::None,
            None,
            Line::new(1),
        )],
        labels: vec![LirLabel {
            id: LabelId(0),
            target: 0,
        }],
        entry: LabelId(0),
        block_spans: Vec::<LirBlockSpan>::new(),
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

fn base_lir_with_locals(names: &[&str], max_registers: u16) -> LFunction {
    let mut function = base_lir();
    function.locals = names
        .iter()
        .map(|name| LocalDecl {
            name: (*name).to_string(),
        })
        .collect();
    function.local_count = names.len() as u16;
    function.temp_base = function.local_count;
    function.max_registers = max_registers.max(function.local_count).max(1);
    function
}

fn minimal_proto() -> CoreProto {
    CoreProto {
        name: "<test>".to_string(),
        is_function: true,
        is_async: false,
        flow_line_zero: false,
        repl_result: false,
        entry: 0,
        code: vec![compact_instruction_word(
            CoreOp::ReturnNone,
            0,
            0,
            0,
        )],
        lines: vec![1],
        constants: Vec::new(),
        names: Vec::new(),
        local_names: Vec::new(),
        local_count: 0,
        temp_base: 0,
        max_registers: 1,
        copy_scratch_local: None,
        self_slot: None,
        params: Vec::new(),
        capture_names: Vec::new(),
        capture_sources: Vec::new(),
        cleanups: Vec::new(),
        exception_table: Vec::new(),
        try_states: Vec::new(),
        awaits: Vec::new(),
        inline_ranges: Vec::new(),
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
    }
}

fn proto_with_try_state() -> CoreProto {
    let mut proto = minimal_proto();
    proto.max_registers = 1;
    proto.binding_targets = vec![CoreBindingTarget::Register(0)];
    // BindCaught at word 0 (the try-state handler trampoline), ReturnNone at 1.
    proto.code = vec![
        compact_instruction_word(CoreOp::BindCaught, 0, 0, 0),
        compact_instruction_word(CoreOp::ReturnNone, 0, 0, 0),
    ];
    proto.lines = vec![1, 2];
    proto.try_states = vec![CoreTryState {
        id: 0,
        handler: 0,
        landing: 1,
        catch_register: 0,
        waterline: 1,
    }];
    proto.exception_table = vec![CoreExceptionHandler {
        start: 0,
        end: 1,
        target: 0,
        action: CoreHandlerAction::Catch,
        try_id: 0,
        waterline: 1,
    }];
    proto
}

fn proto_with_await() -> CoreProto {
    let mut proto = minimal_proto();
    proto.max_registers = 2;
    proto.code = vec![
        compact_instruction_word(CoreOp::Await, 0, 1, 0),
        compact_instruction_word(CoreOp::ReturnNone, 0, 0, 0),
    ];
    proto.lines = vec![4, 5];
    proto.awaits = vec![CoreAwaitMeta {
        await_ip: 0,
        resume_ip: 1,
        result_register: 0,
        task_register: 1,
        error_handler: None,
        error_try_id: None,
        line: 4,
        spilled_slots: Vec::new(),
    }];
    proto
}

fn expect_error(proto: &CoreProto, matches: impl Fn(&VerifyError) -> bool, label: &str) {
    let errors = verify_proto(proto)
        .err()
        .unwrap_or_else(|| panic!("expected verification failure: {label}"));
    assert!(
        errors.iter().any(|error| matches(error)),
        "expected {label}, got {errors:?}"
    );
}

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
    assert!(describe_lir.insts.iter().any(|inst| inst.op == CoreOp::BindPattern));
    let text = disassemble_proto(describe);
    assert!(text.contains("patterns ("));
    assert!(text.contains("constructs ("));
    assert!(text.contains("variant_heads ("));
    assert!(text.contains("CheckHead"));
    assert!(text.contains("PrepareHead"));
    assert!(text.contains("TEST_PATTERN:"));
    assert!(text.contains("CONSTRUCT:"));
}

fn any_pattern_literal_or_bind(patterns: &[CorePattern]) -> bool {
    fn visit(pattern: &CorePattern) -> bool {
        match pattern {
            CorePattern::Wildcard | CorePattern::Bind(_) | CorePattern::Literal(_) => true,
            CorePattern::List(items) => items.iter().any(visit),
            CorePattern::Variant { fields, .. } => fields.iter().any(|(_, field)| visit(field)),
        }
    }
    patterns.iter().any(visit)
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

fn min_flow_kind_proto() -> CoreProto {
    let mut proto = minimal_proto();
    proto.max_registers = 1;
    proto.binding_targets = vec![CoreBindingTarget::Register(0)];
    proto.try_states = vec![CoreTryState {
        id: 0,
        handler: 0,
        landing: 0,
        catch_register: 0,
        waterline: 0,
    }];
    proto.code = vec![
        compact_instruction_word(CoreOp::BindCaught, 0, 0, 0),
        compact_instruction_word(CoreOp::SetTryJump, 0, 0, 0),
    ];
    proto.lines = vec![1, 1];
    proto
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
