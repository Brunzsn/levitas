//! Tests for HIR/SSA dump formatting.

use super::*;
use crate::hir::HirMatchGuard;
use levitas_core::ops::MethodId;
use levitas_core::value::Value;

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

    const HIR_TEST_NAMES: [&str; 8] = ["x", "foo", "Shape", "Circle", "r", "type", "bad", "done"];

    fn hand_hir(order: [(ValueId, ValueClass); 4]) -> HirFunction {
        let mut function = HirFunction::new("demo");
        function.is_function = true;
        function.is_async = true;
        function.flow_line_zero = true;
        function.repl_result = true;
        function.names = HIR_TEST_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        function.constants = vec![Value::int(7), Value::str("hi")];
        function.local_decls = vec![
            LocalDecl {
                name: "self".into(),
            },
            LocalDecl { name: "x".into() },
        ];
        function.self_slot = Some(LocalId(0));
        function.params = vec![
            ParamDecl {
                name: "x".into(),
                local: LocalId(1),
                has_default: true,
                default: Some(ParamDefault {
                    region: Region::new(vec![HirStmt::Inst(HirInst::new(
                        HirInstKind::Const(ConstId(0)),
                        vec![ValueId(30)],
                        Line::new(2),
                    ))]),
                    value: Operand::Value(ValueId(30)),
                    line: Line::new(2),
                }),
            },
            ParamDecl {
                name: "y".into(),
                local: LocalId(2),
                has_default: false,
                default: None,
            },
        ];
        function.capture_sources = vec![
            CaptureSource::ParentLocal(LocalId(1)),
            CaptureSource::ParentCapture(CaptureIdx(0)),
        ];
        function.capture_names = vec!["x".into(), "outer".into()];
        function.patterns = vec![
            Pattern::Wildcard,
            Pattern::Bind(ValueTarget::Local(LocalId(1))),
            Pattern::List(vec![
                Pattern::Literal(ConstId(0)),
                Pattern::Bind(ValueTarget::Global(GlobalSlot(2))),
            ]),
            Pattern::Variant {
                root: PatternHeadRoot::Slot(SlotRef::Local(LocalId(0))),
                head: vec![NameId(2)],
                variant: NameId(3),
                fields: vec![(NameId(4), Pattern::Wildcard)],
                resolved_head: Some(Operand::Value(ValueId(0))),
            },
            Pattern::Variant {
                root: PatternHeadRoot::Const(ConstId(0)),
                head: vec![NameId(5)],
                variant: NameId(6),
                fields: Vec::new(),
                resolved_head: None,
            },
            Pattern::Variant {
                root: PatternHeadRoot::Undefined(NameId(7)),
                head: vec![NameId(7)],
                variant: NameId(7),
                fields: Vec::new(),
                resolved_head: None,
            },
        ];
        function.cleanups = vec![
            CleanupPoint {
                line: Line::new(4),
                base: 0,
                end: 4,
            },
            CleanupPoint {
                line: Line::new(9),
                base: 2,
                end: 0,
            },
        ];
        for (value, class) in order {
            function.annotate_value(value, class);
        }

        let mut body = Vec::new();
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Const(ConstId(0)),
            vec![ValueId(0)],
            Line::new(1),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::List(vec![Operand::Value(ValueId(0)), Operand::Const(ConstId(0))]),
            vec![ValueId(3)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Map(vec![(
                Operand::Const(ConstId(0)),
                Operand::Value(ValueId(0)),
            )]),
            vec![ValueId(4)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::MakeClosure(FunctionId(0)),
            vec![ValueId(5)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadLocal(LocalId(1)),
            vec![ValueId(6)],
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreLocal {
                local: LocalId(1),
                value: Operand::Value(ValueId(0)),
            },
            Vec::new(),
            Line::new(2),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadCapture(CaptureIdx(0)),
            vec![ValueId(7)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadGlobal(GlobalSlot(0)),
            vec![ValueId(8)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::StoreGlobal {
                global: GlobalSlot(0),
                value: Operand::Value(ValueId(0)),
            },
            Vec::new(),
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadImport {
                slot: ImportSlot(0),
                name: NameId(0),
            },
            vec![ValueId(9)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadName(NameId(0)),
            vec![ValueId(11)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::LoadUndefined(NameId(1)),
            Vec::new(),
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ParamBound(0),
            vec![ValueId(12)],
            Line::new(3),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Unary {
                op: UnaryOp::Not,
                value: Operand::Value(ValueId(0)),
            },
            vec![ValueId(13)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Value(ValueId(0)),
                rhs: Operand::Const(ConstId(0)),
            },
            vec![ValueId(1)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Truthy(Operand::Value(ValueId(0))),
            vec![ValueId(10)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Index {
                base: Operand::Value(ValueId(0)),
                key: Operand::Const(ConstId(0)),
            },
            vec![ValueId(14)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::GetAttr {
                base: Operand::Value(ValueId(0)),
                attr: NameId(1),
                export: Some(ExportSlot(3)),
            },
            vec![ValueId(15)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Slice {
                base: Operand::Value(ValueId(0)),
                bounds: SliceBounds {
                    start: Some(Operand::Value(ValueId(0))),
                    stop: None,
                    step: Some(Operand::Const(ConstId(0))),
                },
            },
            vec![ValueId(16)],
            Line::new(4),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Format(vec![
                FormatPart::Text("val=".into()),
                FormatPart::Value(Operand::Value(ValueId(0))),
            ]),
            vec![ValueId(17)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::CheckConstructHead(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::PrepareConstructHead {
                head: Operand::Value(ValueId(0)),
                name: NameId(2),
            },
            vec![ValueId(18), ValueId(19)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Construct {
                head: ConstructHead::Dotted {
                    head: Operand::Value(ValueId(0)),
                    variant_selected: Operand::Value(ValueId(18)),
                    variant: NameId(3),
                },
                fields: vec![(NameId(4), Operand::Value(ValueId(1)))],
            },
            vec![ValueId(20)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Call {
                callee: Operand::Value(ValueId(0)),
                args: vec![Operand::Value(ValueId(1))],
                kwargs: vec![(NameId(0), Operand::Const(ConstId(1)))],
            },
            vec![ValueId(2)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::MethodCall {
                receiver: MethodReceiver::Place(Place {
                    root: SlotRef::Local(LocalId(1)),
                    segments: vec![
                        PlaceSegment::Attr(NameId(4)),
                        PlaceSegment::Index(Operand::Value(ValueId(0))),
                    ],
                }),
                method: NameId(5),
                method_id: MethodId::Append,
                method_flags: MethodFlags::MUTATING_NAME.union(MethodFlags::CHANNEL),
                args: vec![Operand::Value(ValueId(1))],
                kwargs: Vec::new(),
                export: Some(ExportSlot(2)),
            },
            vec![ValueId(21)],
            Line::new(5),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Await(Operand::Value(ValueId(0))),
            vec![ValueId(22)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::AssignPlace {
                place: Place {
                    root: SlotRef::Global(GlobalSlot(1)),
                    segments: vec![
                        PlaceSegment::Attr(NameId(4)),
                        PlaceSegment::Index(Operand::Value(ValueId(0))),
                    ],
                },
                value: Operand::Value(ValueId(0)),
                op: Some(BinaryOp::Add),
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ReadPlace(Place {
                root: SlotRef::Capture(CaptureIdx(0)),
                segments: Vec::new(),
            }),
            vec![ValueId(23)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::TestPattern {
                pattern: PatternId(0),
                value: Operand::Value(ValueId(0)),
            },
            vec![ValueId(24)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::BindPattern {
                pattern: PatternId(1),
                value: Operand::Value(ValueId(0)),
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ResolveVariantHead {
                head: Operand::Value(ValueId(0)),
                variant: NameId(3),
                fields: vec![NameId(4), NameId(5)],
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::NoMatch(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ValidateMapKey(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::ValidateEnumerate(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::RangePrepare {
                start: Operand::Const(ConstId(0)),
                stop: Operand::Value(ValueId(0)),
                step: Some(Operand::Const(ConstId(0))),
            },
            vec![ValueId(25)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::RangeNext {
                state: Operand::Value(ValueId(25)),
            },
            vec![ValueId(26), ValueId(27), ValueId(28)],
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Raise {
                kind: NameId(5),
                message: NameId(6),
            },
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Inst(HirInst::new(
            HirInstKind::Throw(Operand::Value(ValueId(0))),
            Vec::new(),
            Line::new(6),
        )));
        body.push(HirStmt::Bind {
            line: Line::new(4),
            target: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
            value_insts: vec![HirInst::new(
                HirInstKind::LoadLocal(LocalId(1)),
                vec![ValueId(29)],
                Line::new(4),
            )],
        });
        body.push(HirStmt::If {
            line: Line::new(4),
            cond: Operand::Value(ValueId(0)),
            then_region: Region::new(vec![HirStmt::Inst(HirInst::new(
                HirInstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(31)],
                Line::new(4),
            ))]),
            else_region: Region::default(),
        });
        body.push(HirStmt::While {
            line: Line::new(5),
            cond: Operand::Value(ValueId(0)),
            body: Region::new(vec![
                HirStmt::Inst(HirInst::new(
                    HirInstKind::StoreLocal {
                        local: LocalId(1),
                        value: Operand::Value(ValueId(1)),
                    },
                    Vec::new(),
                    Line::new(5),
                )),
                HirStmt::Break { line: Line::new(5) },
            ]),
        });
        body.push(HirStmt::For {
            line: Line::new(6),
            pattern: PatternId(0),
            iter: Operand::Value(ValueId(0)),
            body: Region::new(vec![HirStmt::Continue { line: Line::new(6) }]),
        });
        body.push(HirStmt::ForRange {
            line: Line::new(7),
            iter_line: Line::new(7),
            target: BindTarget::Slot(ValueTarget::Global(GlobalSlot(0))),
            start: Operand::Const(ConstId(0)),
            stop: Operand::Value(ValueId(0)),
            step: Some(Operand::Const(ConstId(0))),
            body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
        });
        body.push(HirStmt::ForEnumerate {
            line: Line::new(8),
            iter_line: Line::new(8),
            bind: EnumerateBind::Direct {
                index: BindTarget::Slot(ValueTarget::Local(LocalId(1))),
                value: BindTarget::Pattern(PatternId(2)),
            },
            iter: Operand::Value(ValueId(0)),
            body: Region::default(),
        });
        body.push(HirStmt::Match {
            line: Line::new(8),
            scrutinee: Operand::Value(ValueId(0)),
            arms: vec![HirMatchArm {
                pattern: PatternId(0),
                guard: Some(HirMatchGuard {
                    region: Region::new(vec![HirStmt::Inst(HirInst::new(
                        HirInstKind::Truthy(Operand::Value(ValueId(0))),
                        vec![ValueId(32)],
                        Line::new(8),
                    ))]),
                    value: Operand::Value(ValueId(0)),
                    line: Line::new(8),
                }),
                body: Region::new(vec![HirStmt::Return {
                    value: Some(Operand::Value(ValueId(0))),
                    line: Line::new(8),
                }]),
                result: Some(Operand::Value(ValueId(0))),
                result_line: Line::new(8),
            }],
            result: Some(BindTarget::Pattern(PatternId(3))),
        });
        body.push(HirStmt::Try {
            line: Line::new(9),
            try_region: Region::new(vec![HirStmt::Inst(HirInst::new(
                HirInstKind::Await(Operand::Value(ValueId(0))),
                vec![ValueId(33)],
                Line::new(9),
            ))]),
            catch_binding: Some(BindTarget::Slot(ValueTarget::Local(LocalId(1)))),
            catch_region: Some(Region::default()),
            finally_region: Some(Region::new(vec![
                HirStmt::Cleanup(CleanupId(0)),
                HirStmt::Inst(HirInst::new(
                    HirInstKind::Call {
                        callee: Operand::Value(ValueId(0)),
                        args: vec![Operand::Value(ValueId(1))],
                        kwargs: Vec::new(),
                    },
                    vec![ValueId(34)],
                    Line::new(9),
                )),
            ])),
        });
        body.push(HirStmt::Return {
            value: Some(Operand::Value(ValueId(0))),
            line: Line::new(10),
        });
        body.push(HirStmt::Throw {
            value: Operand::Value(ValueId(0)),
            line: Line::new(10),
        });
        body.push(HirStmt::Cleanup(CleanupId(1)));
        body.push(HirStmt::InlineRegion {
            callee: NameId(1),
            body: Region::new(vec![HirStmt::Inst(HirInst::new(
                HirInstKind::Truthy(Operand::Value(ValueId(0))),
                vec![ValueId(35)],
                Line::new(11),
            ))]),
            cleanup: CleanupId(1),
        });
        body.push(HirStmt::Break {
            line: Line::new(12),
        });
        body.push(HirStmt::Continue {
            line: Line::new(12),
        });
        function.body = Region::new(body);

        let mut child = HirFunction::new("child");
        child.is_function = true;
        child.body = Region::new(vec![HirStmt::Return {
            value: None,
            line: Line::new(1),
        }]);
        function.children.push(child);
        function
    }

    #[test]
    fn hand_hir_dump_formats_headers_statements_and_annotations() {
        let dump = dump_hir(&hand_hir([
            (ValueId(10), ValueClass::Unknown),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(1), ValueClass::Owned),
            (ValueId(0), ValueClass::Scalar),
        ]));
        assert!(dump.starts_with(
            "hir fn \"demo\" kind=function async=true flow_line_zero=true repl_result=true\n"
        ));
        assert!(dump.contains(
            "    p0 name=\"x\" local=l1 has_default=true default=some(line=2 value=v30)"
        ));
        assert!(dump.contains("    p1 name=\"y\" local=l2 has_default=false default=none"));
        assert!(
            dump.contains(
                "      default region:\n        v30:? = const k0(7) ; line=2 effects=pure"
            )
        );
        assert!(dump.contains("  self: l0"));
        assert!(dump.contains(
            "  captures:\n    c0 name=\"x\" source=parent.local(l1)\n    c1 name=\"outer\" source=parent.capture(c0)"
        ));
        assert!(dump.contains("  locals:\n    l0 name=\"self\"\n    l1 name=\"x\""));
        assert!(dump.contains("  children: 1"));
        assert!(dump.contains("  constants:\n    k0 = 7\n    k1 = \"hi\""));
        assert!(dump.contains("  names:\n    n0 = \"x\""));
        assert!(dump.contains("  patterns:"));
        assert!(dump.contains("    p0 = _"));
        assert!(dump.contains("    p1 = bind(local(l1))"));
        assert!(dump.contains("    p2 = list[lit k0(7), bind(global(g2))]"));
        assert!(dump.contains(
            "    p3 = variant root=slot(local(l0)) head=[n2(\"Shape\")] variant=n3(\"Circle\") fields=[n4(\"r\"): _] resolved_head=v0"
        ));
        assert!(dump.contains(
            "    p4 = variant root=const k0(7) head=[n5(\"type\")] variant=n6(\"bad\") fields=[] resolved_head=none"
        ));
        assert!(dump.contains(
            "    p5 = variant root=undefined n7(\"done\") head=[n7(\"done\")] variant=n7(\"done\") fields=[] resolved_head=none"
        ));
        assert!(
            dump.contains(
                "  cleanups:\n    u0 line=4 range=0..4\n    u1 line=9 range=2..frame_end"
            )
        );
        assert!(dump.contains(
            "  ownership:\n    v0 = scalar\n    v1 = owned\n    v2 = shared_handle\n    v10 = unknown\n  body:"
        ));

        // Instruction results, ownership annotations, lines, effects, and op details.
        assert!(dump.contains("    v0:scalar = const k0(7) ; line=1 effects=pure"));
        assert!(dump.contains("    v1:owned = binary add v0, k0(7) ; line=4 effects=can_error"));
        assert!(dump.contains(
            "    v2:shared_handle = call callee=v0 args=[v1] kwargs=[n0(\"x\"): k1(\"hi\")] ; line=5 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains("    store_local l1 = v0 ; line=2 effects=writes_env"));
        assert!(
            dump.contains(
                "    v9:? = load_import slot=0 name=n0(\"x\") ; line=3 effects=reads_env"
            )
        );
        assert!(dump.contains("    load_undefined n1(\"foo\") ; line=3 effects=can_error"));
        assert!(dump.contains(
            "    v15:? = get_attr base=v0 attr=n1(\"foo\") export=e3 ; line=4 effects=can_error"
        ));
        assert!(dump.contains(
            "    v16:? = slice base=v0 start=v0 stop=none step=k0(7) ; line=4 effects=can_error|allocates"
        ));
        assert!(
            dump.contains(
                "    v17:? = format [text \"val=\", value v0] ; line=5 effects=allocates"
            )
        );
        assert!(dump.contains(
            "    (v18:?, v19:?) = prepare_construct_head head=v0 name=n2(\"Shape\") ; line=5 effects=can_error|reads_env|allocates"
        ));
        assert!(dump.contains(
            "    v20:? = construct head=dotted(head=v0, variant_selected=v18, variant=n3(\"Circle\")) fields=[n4(\"r\"): v1] ; line=5 effects=can_error|allocates"
        ));
        assert!(dump.contains(
            "    v21:? = method_call receiver=place(local(l1).attr(n4(\"r\"))[v0]) method=n5(\"type\") id=Append flags=mutating_name|channel args=[v1] kwargs=[] export=e2 ; line=5 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains(
            "    assign_place place=global(g1).attr(n4(\"r\"))[v0] value=v0 op=add ; line=6 effects=can_error|reads_env|writes_env|allocates"
        ));
        assert!(dump.contains("    v24:? = test_pattern p0 value=v0 ; line=6 effects=pure"));
        assert!(
            dump.contains("    bind_pattern p1 value=v0 ; line=6 effects=can_error|writes_env")
        );
        assert!(dump.contains(
            "    v25:? = range_prepare start=k0(7) stop=v0 step=k0(7) ; line=6 effects=can_error"
        ));
        assert!(
            dump.contains("    (v26:?, v27:?, v28:?) = range_next state=v25 ; line=6 effects=pure")
        );
        assert!(dump.contains(
            "    raise kind=n5(\"type\") message=n6(\"bad\") ; line=6 effects=can_error"
        ));

        // Structured statements and regions.
        assert!(dump.contains(
            "    bind local(l1) ; line=4\n      v29:? = load_local l1 ; line=4 effects=can_error|reads_env"
        ));
        assert!(dump.contains("    if v0 ; line=4\n      then:\n        v31:? = truthy v0"));
        assert!(dump.contains("      else:\n        (empty)"));
        assert!(dump.contains("    while v0 ; line=5\n      body:"));
        assert!(dump.contains("        break ; line=5"));
        assert!(dump.contains(
            "    for pattern=p0 iter=v0 ; line=6\n      body:\n        continue ; line=6"
        ));
        assert!(dump.contains(
            "    for_range target=global(g0) start=k0(7) stop=v0 step=k0(7) ; line=7 iter_line=7"
        ));
        assert!(dump.contains(
            "    for_enumerate bind=direct(index=local(l1), value=pattern p2) iter=v0 ; line=8 iter_line=8"
        ));
        assert!(dump.contains(
            "    match v0 ; line=8 result=pattern p3\n      arm 0 pattern=p0:\n        guard line=8 value=v0:\n          v32:? = truthy v0 ; line=8 effects=pure\n        body:\n          return v0 ; line=8\n        result=v0 ; line=8"
        ));
        assert!(dump.contains(
            "    try ; line=9\n      try:\n        v33:? = await v0 ; line=9 effects=can_error|suspends\n      catch binding=local(l1):\n        (empty)\n      finally:\n        cleanup u0(line=4, range=0..4)"
        ));
        assert!(dump.contains("    cleanup u1(line=9, range=2..frame_end)"));
        assert!(dump.contains(
            "    inline callee=n1(\"foo\") cleanup=u1(line=9, range=2..frame_end)\n      body:\n        v35:? = truthy v0"
        ));
        assert!(dump.contains("    throw v0 ; line=10\n"));
        assert!(dump.contains("    return v0 ; line=10"));
        assert!(dump.contains("    break ; line=12"));
        assert!(dump.contains("    continue ; line=12"));
        assert!(dump.contains(
            "  child functions:\n    child[0]:\n      hir fn \"child\" kind=function async=false"
        ));

        // HashMap insertion order must not affect the dump.
        let reversed = dump_hir(&hand_hir([
            (ValueId(0), ValueClass::Scalar),
            (ValueId(1), ValueClass::Owned),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(10), ValueClass::Unknown),
        ]));
        assert_eq!(dump, reversed);
    }

    fn hand_ssa(order: [(ValueId, ValueClass); 4]) -> CFunction {
        let mut function = CFunction::new("ssa_demo");
        function.is_function = true;
        function.is_async = true;
        function.entry = BlockId(0);
        function.locals = vec![LocalDecl { name: "x".into() }];
        function.captures = vec![CaptureSource::ParentLocal(LocalId(0))];
        function.capture_names = vec!["x".into()];
        function.param_decls = vec![ParamDecl {
            name: "x".into(),
            local: LocalId(0),
            has_default: true,
            default: Some(ParamDefault {
                region: Region::new(vec![HirStmt::Inst(HirInst::new(
                    HirInstKind::Const(ConstId(0)),
                    vec![ValueId(0)],
                    Line::new(1),
                ))]),
                value: Operand::Value(ValueId(0)),
                line: Line::new(1),
            }),
        }];
        function.constants = vec![Value::int(1), Value::str("v")];
        function.names = vec!["x".into(), "append".into(), "type".into(), "bad".into()];
        function.patterns = vec![Pattern::Wildcard];
        function.cleanups = vec![CleanupPoint {
            line: Line::new(5),
            base: 1,
            end: 3,
        }];
        for (value, class) in order {
            function.annotate_value(value, class);
        }

        let b0_insts = vec![
            SsaInst::new(
                SsaInstKind::Const(ConstId(0)),
                vec![ValueId(0)],
                Line::new(1),
            ),
            SsaInst::new(SsaInstKind::Safepoint, Vec::new(), Line::new(1)),
            SsaInst::new(
                SsaInstKind::ClearRange { base: 1, end: 0 },
                Vec::new(),
                Line::new(2),
            ),
            SsaInst::new(
                SsaInstKind::CleanupPoint(CleanupId(0)),
                Vec::new(),
                Line::new(2),
            ),
            SsaInst::new(
                SsaInstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Value(ValueId(0)),
                    rhs: Operand::Const(ConstId(0)),
                },
                vec![ValueId(1)],
                Line::new(3),
            )
            .with_error_edge(BlockId(1)),
            SsaInst::new(
                SsaInstKind::Call {
                    callee: Operand::Value(ValueId(0)),
                    args: vec![Operand::Value(ValueId(1))],
                    kwargs: vec![(NameId(0), Operand::Const(ConstId(0)))],
                },
                vec![ValueId(2)],
                Line::new(4),
            )
            .with_error_edge(BlockId(1)),
            SsaInst::new(
                SsaInstKind::StoreSlot {
                    slot: SlotRef::Local(LocalId(0)),
                    value: Operand::Value(ValueId(1)),
                },
                Vec::new(),
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::LoadSlot(SlotRef::Import {
                    slot: ImportSlot(0),
                    name: NameId(2),
                }),
                vec![ValueId(3)],
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::StoreSlot {
                    slot: SlotRef::Global(GlobalSlot(1)),
                    value: Operand::Value(ValueId(3)),
                },
                Vec::new(),
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::GetAttr {
                    base: Operand::Value(ValueId(0)),
                    attr: NameId(2),
                    export: Some(ExportSlot(1)),
                },
                vec![ValueId(4)],
                Line::new(4),
            ),
            SsaInst::new(
                SsaInstKind::AssignPlace {
                    place: Place {
                        root: SlotRef::Local(LocalId(0)),
                        segments: vec![PlaceSegment::Attr(NameId(1))],
                    },
                    value: Operand::Value(ValueId(0)),
                    op: Some(BinaryOp::Add),
                },
                Vec::new(),
                Line::new(4),
            ),
        ];
        let b0 = SsaBlock::new(
            Vec::new(),
            b0_insts,
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (
                    BlockId(1),
                    vec![Operand::Value(ValueId(1)), Operand::Const(ConstId(0))],
                ),
                else_target: (BlockId(2), Vec::new()),
            },
        );
        let b1 = SsaBlock::new(
            vec![ValueId(5), ValueId(6)],
            vec![
                SsaInst::new(
                    SsaInstKind::CleanupPoint(CleanupId(0)),
                    Vec::new(),
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::Drop(Operand::Value(ValueId(1))),
                    Vec::new(),
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::Clone(Operand::Value(ValueId(0))),
                    vec![ValueId(7)],
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::Guard(Operand::Value(ValueId(5))),
                    Vec::new(),
                    Line::new(5),
                ),
                SsaInst::new(
                    SsaInstKind::IterPrepare {
                        iter: Operand::Value(ValueId(5)),
                        slot: LocalId(0),
                    },
                    Vec::new(),
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::IterNext { slot: LocalId(0) },
                    vec![ValueId(8), ValueId(9)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::PrepareConstructHead {
                        head: Operand::Value(ValueId(0)),
                        name: NameId(1),
                    },
                    vec![ValueId(10), ValueId(11)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::RangeNext {
                        state: Operand::Value(ValueId(5)),
                    },
                    vec![ValueId(12), ValueId(13), ValueId(14)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::RangePrepare {
                        start: Operand::Const(ConstId(0)),
                        stop: Operand::Value(ValueId(0)),
                        step: None,
                    },
                    vec![ValueId(15)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::MakeClosure(FunctionId(0)),
                    vec![ValueId(30)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::LoadUndefined(NameId(3)),
                    vec![ValueId(16)],
                    Line::new(6),
                ),
                SsaInst::new(
                    SsaInstKind::Raise {
                        kind: NameId(2),
                        message: NameId(3),
                    },
                    Vec::new(),
                    Line::new(6),
                ),
            ],
            Terminator::Await {
                task: Operand::Value(ValueId(5)),
                resume: (BlockId(3), ValueId(17)),
                error_edge: Some(BlockId(4)),
                line: Line::new(7),
            },
        );
        let b2 = SsaBlock::new(
            Vec::new(),
            vec![
                SsaInst::new(
                    SsaInstKind::NoMatch(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::ValidateMapKey(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::ValidateEnumerate(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::CheckConstructHead(Operand::Value(ValueId(0))),
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::TestPattern {
                        pattern: PatternId(0),
                        value: Operand::Value(ValueId(0)),
                    },
                    vec![ValueId(18)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::BindPattern {
                        pattern: PatternId(0),
                        value: Operand::Value(ValueId(0)),
                    },
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::ResolveVariantHead {
                        head: Operand::Value(ValueId(0)),
                        variant: NameId(1),
                        fields: vec![NameId(2)],
                    },
                    Vec::new(),
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Unary {
                        op: UnaryOp::Not,
                        value: Operand::Value(ValueId(18)),
                    },
                    vec![ValueId(19)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(20)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Index {
                        base: Operand::Value(ValueId(0)),
                        key: Operand::Value(ValueId(18)),
                    },
                    vec![ValueId(21)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Slice {
                        base: Operand::Value(ValueId(0)),
                        bounds: SliceBounds {
                            start: Some(Operand::Value(ValueId(18))),
                            stop: None,
                            step: Some(Operand::Const(ConstId(0))),
                        },
                    },
                    vec![ValueId(22)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Format(vec![
                        FormatPart::Text("v=".into()),
                        FormatPart::Value(Operand::Value(ValueId(0))),
                    ]),
                    vec![ValueId(23)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::MakeList(vec![
                        Operand::Value(ValueId(0)),
                        Operand::Value(ValueId(18)),
                    ]),
                    vec![ValueId(24)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::MakeMap(vec![(
                        Operand::Value(ValueId(0)),
                        Operand::Value(ValueId(18)),
                    )]),
                    vec![ValueId(25)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Construct {
                        head: ConstructHead::Value(Operand::Value(ValueId(0))),
                        fields: vec![(NameId(2), Operand::Value(ValueId(18)))],
                    },
                    vec![ValueId(26)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::MethodCall {
                        receiver: MethodReceiver::Place(Place {
                            root: SlotRef::Local(LocalId(0)),
                            segments: Vec::new(),
                        }),
                        method: NameId(1),
                        method_id: MethodId::Append,
                        method_flags: MethodFlags::MUTATING_NAME.union(MethodFlags::CHANNEL),
                        args: vec![Operand::Value(ValueId(0))],
                        kwargs: Vec::new(),
                        export: None,
                    },
                    vec![ValueId(27)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::LoadSlot(SlotRef::Name(NameId(1))),
                    vec![ValueId(28)],
                    Line::new(7),
                ),
                SsaInst::new(
                    SsaInstKind::Drop(Operand::Value(ValueId(2))),
                    Vec::new(),
                    Line::new(7),
                ),
            ],
            Terminator::Switch {
                scrutinee: Operand::Value(ValueId(0)),
                cases: vec![SwitchCase {
                    value: Operand::Const(ConstId(0)),
                    target: BlockId(3),
                    args: vec![Operand::Value(ValueId(0))],
                }],
                default: (BlockId(4), Vec::new()),
            },
        );
        let b3 = SsaBlock::new(
            vec![ValueId(17)],
            vec![
                SsaInst::new(SsaInstKind::ParamBound(0), vec![ValueId(29)], Line::new(8)),
                SsaInst::new(
                    SsaInstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Value(ValueId(29)),
                    },
                    Vec::new(),
                    Line::new(8),
                ),
                SsaInst::new(
                    SsaInstKind::ClearRange { base: 0, end: 3 },
                    Vec::new(),
                    Line::new(8),
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(17)))),
        );
        let b4 = SsaBlock::new(
            Vec::new(),
            vec![SsaInst::new(
                SsaInstKind::Drop(Operand::Value(ValueId(0))),
                Vec::new(),
                Line::new(9),
            )],
            Terminator::Throw {
                value: Operand::Value(ValueId(0)),
                line: Line::new(9),
            },
        );
        let b5 = SsaBlock::empty(Terminator::Jump(
            BlockId(0),
            vec![Operand::Const(ConstId(0))],
        ));
        let b6 = SsaBlock::empty(Terminator::Return(None));
        let b7 = SsaBlock::empty(Terminator::Unreachable);
        function.blocks = vec![b0, b1, b2, b3, b4, b5, b6, b7];
        function
    }

    #[test]
    fn hand_ssa_dump_formats_blocks_terminators_and_markers() {
        let dump = dump_c_function(&hand_ssa([
            (ValueId(10), ValueClass::Unknown),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(1), ValueClass::Owned),
            (ValueId(0), ValueClass::Scalar),
        ]));
        assert!(dump.starts_with("ssa fn \"ssa_demo\" kind=function async=true entry=b0\n"));
        assert!(dump.contains("  params: (none)"));
        assert!(dump.contains(
            "  param_decls:\n    p0 name=\"x\" local=l0 has_default=true default=some(line=1 value=v0)"
        ));
        assert!(dump.contains(
            "      default region:\n        v0:scalar = const k0(1) ; line=1 effects=pure"
        ));
        assert!(dump.contains("  locals:\n    l0 name=\"x\""));
        assert!(dump.contains("  captures:\n    c0 name=\"x\" source=parent.local(l0)"));
        assert!(dump.contains(
            "  ownership:\n    v0 = scalar\n    v1 = owned\n    v2 = shared_handle\n    v10 = unknown\n  blocks:"
        ));
        assert!(dump.contains("    block b0 (entry) params=[]:"));
        assert!(dump.contains("    block b1 params=[v5:?, v6:?]:"));
        assert!(dump.contains("    block b3 params=[v17:?]:"));

        assert!(dump.contains("      v0:scalar = const k0(1) ; line=1 effects=pure"));
        assert!(dump.contains("      safepoint ; line=1 effects=can_error|safepoint"));
        assert!(dump.contains("      clear_range 1..frame_end ; line=2 effects=pure"));
        assert!(dump.contains("      cleanup_point u0(line=5, range=1..3) ; line=2 effects=pure"));
        assert!(dump.contains(
            "      v1:owned = binary add v0, k0(1) ; line=3 effects=can_error error_edge=b1"
        ));
        assert!(dump.contains(
            "      v2:shared_handle = call callee=v0 args=[v1] kwargs=[n0(\"x\"): k0(1)] ; line=4 effects=can_error|reads_env|writes_env|calls|allocates|safepoint error_edge=b1"
        ));
        assert!(dump.contains("      store_slot local(l0) = v1 ; line=4 effects=writes_env"));
        assert!(dump.contains(
            "      v3:? = load_slot import(slot=0, name=n2(\"type\")) ; line=4 effects=can_error|reads_env"
        ));
        assert!(dump.contains(
            "      v4:? = get_attr base=v0 attr=n2(\"type\") export=e1 ; line=4 effects=can_error"
        ));
        assert!(dump.contains(
            "      assign_place place=local(l0).attr(n1(\"append\")) value=v0 op=add ; line=4 effects=can_error|reads_env|writes_env|allocates"
        ));
        assert!(dump.contains("      v7:? = clone v0 ; line=5 effects=pure"));
        assert!(dump.contains("      guard v5 ; line=5 effects=pure"));
        assert!(
            dump.contains(
                "      iter_prepare iter=v5 slot=l0 ; line=6 effects=can_error|allocates"
            )
        );
        assert!(dump.contains(
            "      (v8:?, v9:?) = iter_next slot=l0 ; line=6 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains(
            "      (v10:unknown, v11:?) = prepare_construct_head head=v0 name=n1(\"append\") ; line=6 effects=can_error|reads_env|allocates"
        ));
        assert!(
            dump.contains(
                "      (v12:?, v13:?, v14:?) = range_next state=v5 ; line=6 effects=pure"
            )
        );
        assert!(dump.contains(
            "      v15:? = range_prepare start=k0(1) stop=v0 step=none ; line=6 effects=can_error"
        ));
        assert!(
            dump.contains("      v16:? = load_undefined n3(\"bad\") ; line=6 effects=can_error")
        );
        assert!(dump.contains(
            "      raise kind=n2(\"type\") message=n3(\"bad\") ; line=6 effects=can_error"
        ));
        assert!(dump.contains("      v18:? = test_pattern p0 value=v0 ; line=7 effects=can_error"));
        assert!(dump.contains("      v19:? = unary not v18 ; line=7 effects=can_error"));
        assert!(dump.contains(
            "      v22:? = slice base=v0 start=v18 stop=none step=k0(1) ; line=7 effects=can_error|allocates"
        ));
        assert!(
            dump.contains(
                "      v23:? = format [text \"v=\", value v0] ; line=7 effects=allocates"
            )
        );
        assert!(
            dump.contains("      v25:? = make_map {v0: v18} ; line=7 effects=can_error|allocates")
        );
        assert!(dump.contains(
            "      v26:? = construct head=value(v0) fields=[n2(\"type\"): v18] ; line=7 effects=can_error|allocates"
        ));
        assert!(dump.contains(
            "      v27:? = method_call receiver=place(local(l0)) method=n1(\"append\") id=Append flags=mutating_name|channel args=[v0] kwargs=[] export=none ; line=7 effects=can_error|reads_env|writes_env|calls|allocates|safepoint"
        ));
        assert!(dump.contains("      v29:? = param_bound 0 ; line=8 effects=pure"));

        assert!(dump.contains("    term: branch cond=v0 then=b1(v1, k0(1)) else=b2()"));
        assert!(dump.contains(
            "    term: await task=v5 resume=b3(param=v17) error_edge=b4 ; line=7 effects=can_error|suspends"
        ));
        assert!(
            dump.contains("    term: switch scrutinee=v0 cases=[k0(1) -> b3(v0)] default=b4()")
        );
        assert!(dump.contains("    term: return v17"));
        assert!(dump.contains("    term: throw v0 ; line=9"));
        assert!(dump.contains("    term: jump b0(k0(1))"));
        assert!(dump.contains("    term: return none"));
        assert!(dump.contains("    term: unreachable"));

        assert_ordered(
            &dump,
            &[
                "block b0 (entry)",
                "block b1 ",
                "block b2 ",
                "block b3 ",
                "block b4 ",
                "block b5 ",
                "block b6 ",
                "block b7 ",
            ],
        );

        let reversed = dump_c_function(&hand_ssa([
            (ValueId(0), ValueClass::Scalar),
            (ValueId(1), ValueClass::Owned),
            (ValueId(2), ValueClass::SharedHandle),
            (ValueId(10), ValueClass::Unknown),
        ]));
        assert_eq!(dump, reversed);
    }
