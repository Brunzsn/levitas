use super::*;
use levitas_ir::{ModuleContext, RootOptions};
use levitas_ir::hir::HirFunction;
use levitas_ir::hir::from_ast::lower_program;
use crate::{
    lower_function, lower_functions, verify_lir_function as verify_lir,
};
use levitas_ir::passes::normalize_function;
use levitas_ir::ssa::{CFunction, build_function, verify_function as verify_ssa};
use levitas_ir::ssa::{Block as SsaBlock, Inst as SsaInst, InstKind as SsaInstKind, Terminator};
use levitas_core::value::Value;
use levitas_syntax::ast::Stmt;
use levitas_syntax::parse_source;

    fn section<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
        let offset = text
            .find(start)
            .unwrap_or_else(|| panic!("missing section start {start:?}"));
        let rest = &text[offset..];
        let length = rest.find(end).unwrap_or(rest.len());
        &rest[..length]
    }

    fn assert_ordered(text: &str, needles: &[&str]) {
        let mut last = 0usize;
        for needle in needles {
            let position = text[last..]
                .find(needle)
                .unwrap_or_else(|| panic!("missing {needle:?} after byte {last}"))
                + last;
            assert!(
                position >= last,
                "needle {needle:?} out of order in dump:\n{text}"
            );
            last = position + needle.len();
        }
    }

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

    fn pipeline(source: &str) -> (HirFunction, Vec<CFunction>, Vec<LFunction>) {
        let stmts = parse_source(source).expect("parse");
        let module = module_context(&stmts);
        let mut hir = lower_program(&stmts, &module, RootOptions::default()).expect("AST -> HIR");
        normalize_function(&mut hir);
        let mut ssa = Vec::new();
        fn build_tree(hir: &HirFunction, out: &mut Vec<CFunction>) {
            let function = build_function(hir)
                .unwrap_or_else(|error| panic!("HIR -> SSA failed for '{}': {error:?}", hir.name));
            verify_ssa(&function).unwrap_or_else(|errors| {
                panic!("SSA verify failed for '{}': {errors:?}", hir.name)
            });
            out.push(function);
            for child in &hir.children {
                build_tree(child, out);
            }
        }
        build_tree(&hir, &mut ssa);
        let lir = lower_functions(&ssa).expect("SSA -> LIR");
        for function in &lir {
            verify_lir(function).unwrap_or_else(|errors| {
                panic!("LIR verify failed for '{}': {errors:?}", function.name)
            });
        }
        (hir, ssa, lir)
    }

    fn named_ssa<'a>(functions: &'a [CFunction], name: &str) -> &'a CFunction {
        functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("missing SSA function {name}"))
    }

    fn named_lir<'a>(functions: &'a [LFunction], name: &str) -> &'a LFunction {
        functions
            .iter()
            .find(|function| function.name == name)
            .unwrap_or_else(|| panic!("missing LIR function {name}"))
    }

    fn hand_lowerable_ssa() -> CFunction {
        let mut function = CFunction::new("hand_lir");
        function.is_function = true;
        function.entry = BlockId(0);
        function.names = vec!["append".into(), "field".into()];
        function.constants = vec![Value::int(1), Value::str("x")];
        function.locals = vec![LocalDecl { name: "a".into() }];
        function.param_decls = vec![ParamDecl {
            name: "a".into(),
            local: LocalId(0),
            has_default: false,
            default: None,
        }];
        function.cleanups = vec![CleanupPoint {
            line: Line::new(3),
            base: 0,
            end: 2,
        }];
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.annotate_value(ValueId(2), ValueClass::Unknown);
        function.blocks = vec![
            SsaBlock::new(
                Vec::new(),
                vec![
                    SsaInst::new(
                        SsaInstKind::Const(ConstId(0)),
                        vec![ValueId(0)],
                        Line::new(1),
                    ),
                    SsaInst::new(
                        SsaInstKind::CleanupPoint(CleanupId(0)),
                        Vec::new(),
                        Line::new(3),
                    ),
                    SsaInst::new(
                        SsaInstKind::ClearRange { base: 0, end: 2 },
                        Vec::new(),
                        Line::new(3),
                    ),
                ],
                Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
            ),
            SsaBlock::new(
                vec![ValueId(1)],
                vec![
                    SsaInst::new(
                        SsaInstKind::Call {
                            callee: Operand::Const(ConstId(1)),
                            args: vec![Operand::Value(ValueId(1))],
                            kwargs: vec![(NameId(0), Operand::Const(ConstId(0)))],
                        },
                        vec![ValueId(2)],
                        Line::new(2),
                    ),
                    SsaInst::new(
                        SsaInstKind::Drop(Operand::Value(ValueId(2))),
                        Vec::new(),
                        Line::new(2),
                    ),
                ],
                Terminator::Return(Some(Operand::Value(ValueId(1)))),
            ),
        ];
        function
    }

    #[test]
    fn hand_lir_dump_formats_instructions_descriptors_and_metadata() {
        let ssa = hand_lowerable_ssa();
        verify_ssa(&ssa).expect("hand SSA verifies");
        let mut lir = lower_function(&ssa).expect("hand SSA lowers");
        verify_lir(&lir).expect("lowered hand LIR verifies");

        // The committed lowering does not yet emit finally-dispatch
        // descriptors or inline ranges; append synthetic records to cover
        // their stable formatting.
        lir.finally_descs.push(FinallyDesc {
            try_id: LirTryId(0),
            after: LabelId(0),
            outer: Some(FinallyOuterDesc {
                try_id: LirTryId(1),
                finally: LabelId(1),
            }),
            outer_jump: None,
            break_target: Some(LabelId(1)),
            continue_target: None,
        });
        lir.for_descs.push(ForDesc::RangeNext {
            item: 1,
            next_state: 2,
            done: LabelId(1),
            backedge_safepoint: true,
            clear: Some(Watermark::new(1, 0)),
        });
        lir.inline_ranges.push(InlineCleanupRange {
            start: 0,
            end: 1,
            clear: Watermark::new(0, 2),
            result_register: Some(1),
            cleanup: Some(CleanupId(0)),
        });
        lir.exception_table.push(LirExceptionHandler {
            start: 0,
            end: 1,
            target: LabelId(0),
            action: LirHandlerAction::Catch,
            try_id: LirTryId(0),
            waterline: 3,
        });
        lir.try_states.push(TryStateMeta {
            id: LirTryId(0),
            handler: LabelId(0),
            landing: LabelId(1),
            catch_register: 2,
            waterline: 3,
        });
        lir.awaits.push(AwaitMeta {
            await_label: LabelId(0),
            resume: LabelId(1),
            result_register: 2,
            task_register: 1,
            error_handler: Some(LabelId(0)),
            error_try_id: Some(LirTryId(0)),
            line: Line::new(9),
            spilled_slots: vec![1, 2],
        });

        let program = dump_lir_program(std::slice::from_ref(&lir));
        assert!(program.starts_with(
            "== LIR program: 1 function(s) ==\n--- function #0 ---\nlir fn \"hand_lir\" kind=function async=false flow_line_zero=false repl_result=false\n"
        ));
        assert!(program.contains("  entry: L0"));
        assert!(program.contains("    p0 name=\"a\" local=l0 has_default=false default=none"));
        assert!(program.contains("  self: none"));
        assert!(program.contains("  locals:\n    l0 name=\"a\""));
        assert!(program.contains("  cleanups:\n    u0 line=3 range=0..2"));
        assert!(program.contains("  value_registers:"));
        assert_ordered(
            &program,
            &[
                "  labels:",
                "    L0 -> @0 (entry)",
                "  blocks:",
                "  instructions:",
                "  clear_ranges:",
                "  descriptors:",
                "  exception_table:",
                "  try_states:",
                "  awaits:",
                "  inline_ranges:",
            ],
        );
        assert!(program.contains("    [L0] @0"));
        assert!(program.contains("LOAD_CONST"));
        assert!(program.contains("CALL"));
        assert!(program.contains("RETURN"));
        assert!(program.contains("; line=1 effects=pure"));
        assert!(program.contains("  clear_ranges:"));
        assert!(program.contains("@0 clear=0..2 line=3") || program.contains("clear=0..2"));
        assert!(program.contains("  descriptors:"));
        assert!(program.contains("    list_descs: (none)"));
        assert!(
            program.contains("    calls:\n      call#0: callee=")
                || program.contains("    calls: (none)")
        );
        assert!(program.contains("kwargs=[n0(\"append\"): k0(1)]"));
        assert!(program.contains("    finally_descs:\n      finally#0: try=try0 after=L0 outer=(try=try1, finally=L1) outer_jump=none break_target=L1 continue_target=none"));
        assert!(program.contains(
            "    for_descs:\n      for#0: range_next(item=r1, next_state=r2, done=L1, backedge_safepoint=true, clear=1..frame_end)"
        ));
        assert!(program.contains(
            "  exception_table:\n    handler#0: range=0..1 target=L0 action=catch try=try0 waterline=r3"
        ));
        assert!(program.contains(
            "  try_states:\n    try#0: handler=L0 landing=L1 catch_register=r2 waterline=r3"
        ));
        assert!(program.contains(
            "  awaits:\n    await#0: label=L0 resume=L1 task=r1 result=r2 error_handler=L0 error_try=try0 line=9 spilled=[r1, r2]"
        ));
        assert!(program.contains("  inline_ranges:\n    inline#"));
        assert!(program.contains("range=0..1 clear=0..2 result_register=r1 cleanup=u0"));
        assert_eq!(program, dump_lir_program(std::slice::from_ref(&lir)));
        assert_eq!(
            dump_lir_function(&lir),
            program
                .split_once("--- function #0 ---\n")
                .expect("function separator")
                .1
        );
    }

    #[test]
    fn pipeline_dump_async_try_loops_and_closures() {
        let source = "async function work(x) {\n  total = 0\n  try {\n    value = await x\n    for i in range(3) {\n      if i == 0 { continue }\n      total = total + i\n    }\n    if value < 0 { throw \"neg\" }\n    total = value\n  } catch e {\n    total = 0\n  } finally {\n    print(\"done\")\n  }\n  return total\n}\nfunction loops(xs, n) {\n  total = 0\n  for item in xs { total = total + item }\n  for i in range(n) { if i == 0 { continue } total = total + i }\n  for [idx, item] in enumerate(xs) { total = total + idx + item }\n  return total\n}\nfunction outer(a) {\n  inner = (b) => b + a\n  return inner(2)\n}\nresult = work(outer(1))\n";
        let (hir, ssa, lir) = pipeline(source);
        let (hir_again, ssa_again, lir_again) = pipeline(source);

        let hir_dump = dump_hir(&hir);
        assert_eq!(hir_dump, dump_hir_function(&hir));
        assert_eq!(hir_dump, dump_hir(&hir_again));
        assert!(hir_dump.starts_with(
            "hir fn \"<module>\" kind=module async=false flow_line_zero=false repl_result=false\n"
        ));
        assert_ordered(
            &hir_dump,
            &[
                "hir fn \"<module>\"",
                "hir fn \"work\"",
                "hir fn \"loops\"",
                "hir fn \"outer\"",
                "hir fn \"<function>\"",
            ],
        );
        assert!(hir_dump.contains("  children: 3"));
        assert!(hir_dump.contains("hir fn \"work\" kind=function async=true"));
        assert!(hir_dump.contains("hir fn \"outer\" kind=function async=false"));
        assert!(hir_dump.contains("c0 name=\"a\" source=parent.local(l1)"));
        assert!(hir_dump.contains("try ; line=3"));
        assert!(hir_dump.contains("catch binding=local(l2):"));
        assert!(hir_dump.contains("finally:"));
        assert!(hir_dump.contains("effects=can_error|suspends"));
        assert!(hir_dump.contains("; line=4 effects=can_error|suspends"));
        assert!(hir_dump.contains("binary lt"));
        assert!(hir_dump.contains("throw "));
        assert!(hir_dump.contains("; line=9 effects=can_error"));
        assert!(!hir_dump.contains("for_range"));
        // HIR normalization resolves all loops into primitive operations.
        assert!(hir_dump.contains("validate_enumerate"));
        assert!(hir_dump.contains("range_prepare"));
        assert!(hir_dump.contains("load_capture c0"));

        let work_ssa = named_ssa(&ssa, "work");
        let work_ssa_dump = dump_c_function(work_ssa);
        assert_eq!(work_ssa_dump, dump_ssa_function(work_ssa));
        assert_eq!(
            work_ssa_dump,
            dump_c_function(named_ssa(&ssa_again, "work"))
        );
        assert!(work_ssa_dump.starts_with("ssa fn \"work\" kind=function async=true entry=b0\n"));
        assert!(work_ssa_dump.contains("  ownership:"));
        assert_ordered(
            &work_ssa_dump,
            &[
                "v0 = unknown",
                "v1 = unknown",
                "v2 = unknown",
                "v3 = scalar",
                "v10 = unknown",
                "v20 = owned",
            ],
        );
        assert!(work_ssa_dump.contains("    block b0 (entry) params=["));
        assert_ordered(
            &work_ssa_dump,
            &["block b0 (entry)", "block b1 ", "block b2 "],
        );
        assert!(work_ssa_dump.contains("term: await task="));
        assert!(work_ssa_dump.contains("error_edge=b"));
        assert!(work_ssa_dump.contains("term: branch cond="));
        assert!(work_ssa_dump.contains("term: throw "));
        assert!(work_ssa_dump.contains("term: jump "));
        assert!(work_ssa_dump.contains("term: return "));
        assert!(work_ssa_dump.contains("safepoint ; line="));
        let outer_ssa_dump = dump_c_function(named_ssa(&ssa, "outer"));
        assert!(outer_ssa_dump.contains("make_closure fn#0"));
        let inner_ssa_dump = dump_c_function(named_ssa(&ssa, "<function>"));
        assert!(inner_ssa_dump.contains("load_slot capture(c0)"));
        assert!(inner_ssa_dump.contains("  captures:\n    c0 name=\"a\" source=parent.local(l1)"));

        let program = dump_lir_program(&lir);
        assert_eq!(program, dump_lir_program(&lir_again));
        assert!(program.starts_with("== LIR program: 5 function(s) ==\n--- function #0 ---\n"));
        assert_ordered(
            &program,
            &[
                "lir fn \"<module>\" kind=module async=false",
                "lir fn \"work\" kind=function async=true",
                "lir fn \"loops\" kind=function async=false",
                "lir fn \"outer\" kind=function async=false",
                "lir fn \"<function>\" kind=function async=false",
            ],
        );
        let work_lir = named_lir(&lir, "work");
        let work_lir_dump = dump_lir_function(work_lir);
        assert_eq!(
            work_lir_dump,
            dump_lir_function(named_lir(&lir_again, "work"))
        );
        assert!(work_lir_dump.starts_with(
            "lir fn \"work\" kind=function async=true flow_line_zero=false repl_result=false\n"
        ));
        assert!(work_lir_dump.contains("  frame: local_count="));
        assert!(work_lir_dump.contains("  entry: L0"));
        assert!(work_lir_dump.contains("  labels:"));
        assert!(work_lir_dump.contains("    L0 -> @0 (entry)"));
        assert_ordered(
            &work_lir_dump,
            &[
                "  labels:",
                "  blocks:",
                "  instructions:",
                "  clear_ranges:",
                "  descriptors:",
                "  exception_table:",
                "  try_states:",
                "  awaits:",
                "  inline_ranges:",
            ],
        );
        assert!(work_lir_dump.contains("    [L0] @0"));
        for op_name in [
            "STORE_LOCAL",
            "LOAD_LOCAL",
            "LOAD_CONST",
            "CALL",
            "AWAIT",
            "LOOP_JUMP",
            "RETURN",
        ] {
            assert!(
                work_lir_dump.contains(op_name),
                "work LIR dump missing {op_name}"
            );
        }
        assert!(
            work_lir_dump
                .contains("effects=can_error|reads_env|writes_env|calls|allocates|safepoint")
        );
        assert!(work_lir_dump.contains("; line=4"));
        assert!(work_lir_dump.contains("  exception_table:\n    handler#0: range="));
        assert!(work_lir_dump.contains("action=catch"));
        assert!(work_lir_dump.contains("  try_states:\n    try#0: handler="));
        assert!(work_lir_dump.contains("  awaits:\n    await#0: label=L"));
        assert!(work_lir_dump.contains("line=4 spilled=["));
        assert!(work_lir_dump.contains("  inline_ranges:"));
        let loops_lir_dump = dump_lir_function(named_lir(&lir, "loops"));
        for op_name in ["FOR_PREPARE", "FOR_NEXT", "LOOP_JUMP", "RETURN"] {
            assert!(
                loops_lir_dump.contains(op_name),
                "loops LIR dump missing {op_name}"
            );
        }
        assert!(loops_lir_dump.contains("for_descs:"));
        assert!(loops_lir_dump.contains("prepare_iter"));
        assert!(loops_lir_dump.contains("prepare_range"));
        assert!(loops_lir_dump.contains("validate_enumerate"));
        assert!(loops_lir_dump.contains("iter_next("));
        assert!(loops_lir_dump.contains("range_next("));
        assert!(program.contains("call#0:"));
        assert!(!program.contains("#call"));
    }

    #[test]
    fn pipeline_dump_match_constructs_and_descriptors() {
        let source = "record Point { x, y }\nenum Shape { Circle { r }, Point }\nfunction describe(v, n) {\n  label = match v {\n    Shape.Circle { r } if r > 0 => f\"r={r}\"\n    Shape.Point => \"point\"\n    _ => \"other\"\n  }\n  p = Point { x: n, y: 1 }\n  xs = [1, 2]\n  xs[0] = n\n  xs.append(n)\n  d = {label: xs}\n  z = xs[0]\n  s = xs[1:3]\n  print(label)\n  return [label, p, d, z, s, f\"v{n}\"]\n}\n";
        let (hir, ssa, lir) = pipeline(source);
        let (_, _, lir_again) = pipeline(source);

        let hir_dump = dump_hir(&hir);
        assert!(hir_dump.starts_with(
            "hir fn \"<module>\" kind=module async=false flow_line_zero=false repl_result=false\n"
        ));
        assert!(hir_dump.contains("n0 = \"Shape\""));
        assert!(hir_dump.contains("    k0 = <record Point>"));
        assert!(hir_dump.contains("p0 = variant root=slot(global(g1))"));
        assert!(hir_dump.contains("p1 = variant root=slot(global(g1))"));
        assert!(hir_dump.contains("p2 = _"));
        assert!(
            hir_dump.contains(
                "resolve_variant_head head=v30 variant=n1(\"Circle\") fields=[n2(\"r\")]"
            )
        );
        assert!(hir_dump.contains("test_pattern p0 value=v0"));
        assert!(hir_dump.contains("bind_pattern p0 value=v0"));
        assert!(hir_dump.contains("check_construct_head v6"));
        assert!(
            hir_dump.contains("construct head=value(v6) fields=[n4(\"x\"): v7, n5(\"y\"): k4(1)]")
        );
        assert!(hir_dump.contains("method_call receiver=place(local(l8)) method=n6(\"append\") id=Append flags=mutating_name"));
        assert!(hir_dump.contains("assign_place place=local(l8)[k0(0)] value=v10 op=none"));
        assert!(hir_dump.contains("v9:owned = const k8([1, 2]) ; line=10 effects=pure"));
        assert!(
            hir_dump
                .contains("v4:owned = format [text \"r=\", value v3] ; line=5 effects=allocates")
        );
        let describe_ssa = named_ssa(&ssa, "describe");
        let describe_ssa_dump = dump_c_function(describe_ssa);
        assert!(
            describe_ssa_dump
                .starts_with("ssa fn \"describe\" kind=function async=false entry=b0\n")
        );
        assert!(describe_ssa_dump.contains("  names:\n    n0 = \"Shape\""));
        assert!(describe_ssa_dump.contains("  patterns:"));
        assert!(describe_ssa_dump.contains("p0 = variant root=slot(global(g1))"));
        assert!(
            describe_ssa_dump.contains(
                "resolve_variant_head head=v30 variant=n1(\"Circle\") fields=[n2(\"r\")]"
            )
        );
        assert!(describe_ssa_dump.contains("test_pattern p0 value=v0"));
        assert!(describe_ssa_dump.contains("bind_pattern p0 value=v"));
        assert!(
            describe_ssa_dump.contains("assign_place place=local(l8)[k0(0)] value=v10 op=none")
        );
        assert!(describe_ssa_dump.contains("make_map {v44: v14}"));
        assert!(describe_ssa_dump.contains("slice base=v18 start=k4(1) stop=k6(3) step=none"));
        assert!(describe_ssa_dump.contains("format [text \"v\", value v27]"));
        assert!(describe_ssa_dump.contains("method_call receiver=place(local(l8)) method=n6(\"append\") id=Append flags=mutating_name"));
        assert!(describe_ssa_dump.contains("  ownership:"));
        assert_ordered(
            &describe_ssa_dump,
            &[
                "v0 = unknown",
                "v1 = unknown",
                "v2 = scalar",
                "v10 = unknown",
                "v20 = unknown",
            ],
        );

        let describe_lir = named_lir(&lir, "describe");
        let describe_lir_dump = dump_lir_function(describe_lir);
        assert!(describe_lir_dump.starts_with(
            "lir fn \"describe\" kind=function async=false flow_line_zero=false repl_result=false\n"
        ));
        assert!(describe_lir_dump.contains("  names:\n    n0 = \"Shape\""));
        assert!(describe_lir_dump.contains("  value_registers:"));
        assert_ordered(
            &describe_lir_dump,
            &["v0 -> r", "v1 -> r", "v2 -> r", "v10 -> r"],
        );
        assert_ordered(
            &describe_lir_dump,
            &[
                "  descriptors:",
                "    list_descs:",
                "    map_descs:",
                "    attr_descs:",
                "    index_descs:",
                "    slice_descs:",
                "    format_descs:",
                "    calls:",
                "    methods:",
                "    assigns:",
                "    patterns:",
                "    constructs:",
                "    variant_heads:",
                "    raises:",
                "    binding_targets:",
                "    for_descs:",
                "    finally_descs:",
            ],
        );
        let descriptors = section(&describe_lir_dump, "  descriptors:", "  exception_table:");
        assert!(!descriptors.contains("#list"));
        assert!(!descriptors.contains("#call"));
        assert!(descriptors.contains("list#0: items=["));
        assert!(descriptors.contains("map#0: entries={r4: r8}"));
        assert!(descriptors.contains("index#0: key=k0(0)"));
        assert!(descriptors.contains("slice#0: start=k4(1) stop=k6(3) step=none"));
        assert!(descriptors.contains("format#0: parts=[text \"r=\", value r6]"));
        assert!(descriptors.contains("format#1: parts=[text \"v\", value r2]"));
        assert!(descriptors.contains("call#0: callee=k7(<builtin print>) args=[r4] kwargs=[]"));
        assert!(descriptors.contains(
            "method#0: method=n6(\"append\") id=Append flags=mutating_name receiver=place(local(l8)) args=[r2] kwargs=[] export=none"
        ));
        assert!(descriptors.contains("assign#0: place=local(l8)[k0(0)] value=r2 op=none"));
        assert!(descriptors.contains(
            "pattern#0: variant root=slot(global(g1)) head=[n0(\"Shape\")] variant=n1(\"Circle\") fields=[n2(\"r\"): bind(register(r6))] resolved_head=r19"
        ));
        assert!(descriptors.contains("pattern#2: _"));
        assert!(descriptors.contains("construct#0: check_head(head=r14)"));
        assert!(descriptors.contains(
            "construct#1: construct(head=value(r25), fields=[n4(\"x\"): r2, n5(\"y\"): k4(1)])"
        ));
        assert!(descriptors.contains("variant_head#0: variant=n1(\"Circle\") fields=[n2(\"r\")]"));
        assert!(descriptors.contains("variant_head#1: variant=n3(\"Point\") fields=[]"));
        assert!(describe_lir_dump.contains("  exception_table: (none)"));
        assert!(describe_lir_dump.contains("  try_states: (none)"));
        assert!(describe_lir_dump.contains("  awaits: (none)"));
        assert!(describe_lir_dump.contains("  inline_ranges: (none)"));
        assert!(describe_lir_dump.contains("    [L0] @0"));
        assert!(describe_lir_dump.contains("RESOLVE_VARIANT_HEAD"));
        assert!(describe_lir_dump.contains("TEST_PATTERN"));
        assert!(describe_lir_dump.contains("CONSTRUCT"));
        assert!(describe_lir_dump.contains("METHOD_CALL"));
        assert!(describe_lir_dump.contains("ASSIGN_PLACE"));
        assert!(describe_lir_dump.contains("GET_INDEX"));
        assert!(describe_lir_dump.contains("SLICE"));
        assert!(describe_lir_dump.contains("FORMAT"));
        assert!(describe_lir_dump.contains("MAKE_MAP"));
        assert!(describe_lir_dump.contains("MAKE_LIST"));

        let program = dump_lir_program(&lir);
        assert!(program.starts_with("== LIR program: 2 function(s) ==\n--- function #0 ---\n"));
        assert_eq!(program, dump_lir_program(&lir_again));
    }
