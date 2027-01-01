//! Focused core bytecode encoder/decoder/disassembler/verifier tests.

use std::collections::{BTreeSet, HashMap};


use super::*;

use crate::core_isa::{CoreOp, CORE_OPCODE_COUNT};

use levitas_ir::{ModuleContext, RootOptions};

use levitas_ir::hir::from_ast::lower_program;

use levitas_ir::hir::HirFunction;

use levitas_lir::{
    self as lir, lower_functions, verify_lir_function, FinallyDesc, FinallyOuterDesc, InlineCleanupRange,
    LabelId, LFunction, LirBlockSpan, LirBindingTarget, LirExceptionHandler, LirHandlerAction,
    LirInst, LirLabel, LirOperand, LirTryId, LirValue, TryStateMeta, Watermark,
};

use levitas_ir::passes::normalize_function;

use levitas_ir::ssa::{
    build_function, verify_function as verify_ssa, CFunction,
};

use levitas_ir::{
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
        .map(|(index, name)| (name, index as u32))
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
        return_type_test: None,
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
        return_type_test: None,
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
        consume_masks: Vec::new(),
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


fn any_pattern_literal_or_bind(patterns: &[CorePattern]) -> bool {
    fn visit(pattern: &CorePattern) -> bool {
        match pattern {
            CorePattern::Wildcard | CorePattern::Bind(_) | CorePattern::Literal(_) => true,
            CorePattern::TypedBind { .. } | CorePattern::TypeTest(_) => false,
            CorePattern::List(items) => items.iter().any(visit),
            CorePattern::Variant { fields, .. } => fields.iter().any(|(_, field)| visit(field)),
        }
    }
    patterns.iter().any(visit)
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

mod pipeline_handbuilt;
mod wide_and_verify;
