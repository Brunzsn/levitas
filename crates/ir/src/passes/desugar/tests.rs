use super::super::super::{
    CleanupId, CleanupPoint, Effects, GlobalSlot, ImportSlot, NameId, ParamDecl,
    ParamDefault,
};
use super::*;
use levitas_core::ops::BinaryOp;
use levitas_core::value::Value;

fn inst(kind: HirInstKind, results: Vec<ValueId>, line: u32) -> HirStmt {
    HirStmt::Inst(HirInst::new(kind, results, Line::new(line)))
}

fn value_inst(kind: HirInstKind, result: u32, line: u32) -> HirStmt {
    inst(kind, vec![ValueId(result)], line)
}

fn function(constants: Vec<Value>, stmts: Vec<HirStmt>) -> HirFunction {
    let mut function = HirFunction::new("test");
    function.constants = constants;
    function.body = Region::new(stmts);
    function
}

fn local(target: u16) -> BindTarget {
    BindTarget::Slot(ValueTarget::Local(LocalId(target)))
}

fn walk_region(region: &Region, visit: &mut impl FnMut(&HirStmt)) {
    for stmt in &region.stmts {
        visit(stmt);
        match stmt {
            HirStmt::If {
                then_region,
                else_region,
                ..
            } => {
                walk_region(then_region, visit);
                walk_region(else_region, visit);
            }
            HirStmt::While { body, .. }
            | HirStmt::For { body, .. }
            | HirStmt::ForRange { body, .. }
            | HirStmt::ForEnumerate { body, .. }
            | HirStmt::InlineRegion { body, .. } => walk_region(body, visit),
            HirStmt::Match { arms, .. } => {
                for arm in arms {
                    walk_region(&arm.body, visit);
                }
            }
            HirStmt::Try {
                try_region,
                catch_region,
                finally_region,
                ..
            } => {
                walk_region(try_region, visit);
                if let Some(region) = catch_region {
                    walk_region(region, visit);
                }
                if let Some(region) = finally_region {
                    walk_region(region, visit);
                }
            }
            _ => {}
        }
    }
}

fn region_has(region: &Region, mut pred: impl FnMut(&HirStmt) -> bool) -> bool {
    let mut found = false;
    walk_region(region, &mut |stmt| {
        if pred(stmt) {
            found = true;
        }
    });
    found
}

fn cleanup_order(region: &Region) -> Vec<CleanupId> {
    let mut out = Vec::new();
    walk_region(region, &mut |stmt| {
        if let HirStmt::Cleanup(id) = stmt {
            out.push(*id);
        }
    });
    out
}

fn find_stmt<'a>(region: &'a Region, pred: &impl Fn(&HirStmt) -> bool) -> Option<&'a HirStmt> {
    for stmt in &region.stmts {
        if pred(stmt) {
            return Some(stmt);
        }
        let nested = match stmt {
            HirStmt::If {
                then_region,
                else_region,
                ..
            } => find_stmt(then_region, pred).or_else(|| find_stmt(else_region, pred)),
            HirStmt::While { body, .. }
            | HirStmt::For { body, .. }
            | HirStmt::ForRange { body, .. }
            | HirStmt::ForEnumerate { body, .. }
            | HirStmt::InlineRegion { body, .. } => find_stmt(body, pred),
            HirStmt::Match { arms, .. } => arms
                .iter()
                .find_map(|arm| find_stmt(&arm.body, pred)),
            HirStmt::Try {
                try_region,
                catch_region,
                finally_region,
                ..
            } => find_stmt(try_region, pred)
                .or_else(|| catch_region.as_ref().and_then(|r| find_stmt(r, pred)))
                .or_else(|| finally_region.as_ref().and_then(|r| find_stmt(r, pred))),
            _ => None,
        };
        if nested.is_some() {
            return nested;
        }
    }
    None
}

#[test]
fn compound_assignment_expands_in_order_with_line_and_annotations() {
    let place = Place {
        root: SlotRef::Local(LocalId(1)),
        segments: vec![PlaceSegment::Attr(NameId(0)), PlaceSegment::Index(Operand::Const(ConstId(0)))],
    };
    let mut function = function(
        vec![Value::int(1)],
        vec![
            HirStmt::Cleanup(CleanupId(0)),
            inst(
                HirInstKind::AssignPlace {
                    place: place.clone(),
                    value: Operand::Const(ConstId(0)),
                    op: Some(BinaryOp::Add),
                },
                Vec::new(),
                20,
            ),
            HirStmt::Cleanup(CleanupId(1)),
        ],
    );
    function.local_decls = vec![
        LocalDecl { name: "x".into() },
        LocalDecl { name: "y".into() },
    ];
    function.cleanups = vec![
        CleanupPoint { line: Line::new(19), base: 0, end: 1 },
        CleanupPoint { line: Line::new(21), base: 1, end: 2 },
    ];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    let classes_before = function.value_classes.clone();

    let stats = desugar_function(&mut function);
    assert_eq!(stats.compound_assigns, 1);
    assert_eq!(function.body.stmts.len(), 5);
    assert!(matches!(function.body.stmts[0], HirStmt::Cleanup(CleanupId(0))));
    assert!(matches!(function.body.stmts[4], HirStmt::Cleanup(CleanupId(1))));

    let HirStmt::Inst(read_place) = &function.body.stmts[1] else {
        panic!("expected ReadPlace Inst");
    };
    assert_eq!(read_place.kind, HirInstKind::ReadPlace(place.clone()));
    assert_eq!(read_place.line, Line::new(20));
    let HirStmt::Inst(binary) = &function.body.stmts[2] else {
        panic!("expected Binary Inst");
    };
    assert!(matches!(
        binary.kind,
        HirInstKind::Binary {
            op: BinaryOp::Add,
            lhs: Operand::Value(_),
            rhs: Operand::Const(ConstId(0)),
        }
    ));
    assert_eq!(binary.line, Line::new(20));
    assert_eq!(binary.effects(), Effects::CAN_ERROR);
    let HirStmt::Inst(write) = &function.body.stmts[3] else {
        panic!("expected AssignPlace Inst");
    };
    assert!(matches!(
        write.kind,
        HirInstKind::AssignPlace {
            op: None,
            ..
        }
    ));
    assert_eq!(write.line, Line::new(20));
    assert_eq!(write.effects(), Effects::PLACE_WRITE);
    let lhs_value = match &binary.kind {
        HirInstKind::Binary { lhs: Operand::Value(lhs), .. } => *lhs,
        _ => unreachable!(),
    };
    assert_eq!(lhs_value, ValueId(1));
    assert_eq!(read_place.results, vec![ValueId(1)]);
    assert_eq!(binary.results, vec![ValueId(2)]);
    assert_ne!(read_place.results[0], binary.results[0]);
    // Original ownership annotation stayed, and synthetic values got
    // coherent classes (unknown place read is linear; Add result Owned).
    assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Scalar));
    assert_eq!(classes_before.get(&ValueId(0)), function.value_classes.get(&ValueId(0)));
    assert_eq!(function.value_class(ValueId(1)), Some(ValueClass::Unknown));
    assert_eq!(function.value_class(ValueId(2)), Some(ValueClass::Unknown));
    assert_eq!(cleanup_order(&function.body), vec![CleanupId(0), CleanupId(1)]);
    assert_eq!(function.cleanups.len(), 2);
}

#[test]
fn bind_statements_lower_to_stores_and_pattern_binds() {
    let mut function = function(
        vec![Value::int(7), Value::list(vec![Value::int(1), Value::int(2)])],
        vec![
            HirStmt::Bind { line: Line::INTERNAL,
                target: local(0),
                value_insts: vec![HirInst::new(
                    HirInstKind::Const(ConstId(0)),
                    vec![ValueId(0)],
                    Line::new(7),
                )],
            },
            HirStmt::Cleanup(CleanupId(0)),
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Pattern(PatternId(0)),
                value_insts: vec![HirInst::new(
                    HirInstKind::Const(ConstId(1)),
                    vec![ValueId(1)],
                    Line::new(8),
                )],
            },
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Slot(ValueTarget::Import {
                    slot: ImportSlot(0),
                    name: NameId(0),
                }),
                value_insts: vec![HirInst::new(
                    HirInstKind::Const(ConstId(0)),
                    vec![ValueId(2)],
                    Line::new(9),
                )],
            },
            HirStmt::Bind { line: Line::INTERNAL,
                target: BindTarget::Slot(ValueTarget::Global(GlobalSlot(2))),
                value_insts: vec![HirInst::new(
                    HirInstKind::Const(ConstId(0)),
                    vec![ValueId(3)],
                    Line::new(10),
                )],
            },
            // Unsupported empty value_insts stays untouched and counted.
            HirStmt::Bind { line: Line::INTERNAL,
                target: local(0),
                value_insts: Vec::new(),
            },
        ],
    );
    function.local_decls = vec![
        LocalDecl { name: "a".into() },
        LocalDecl { name: "b".into() },
    ];
    function.names = vec!["dep".into()];
    function.patterns = vec![Pattern::List(vec![
        Pattern::Bind(ValueTarget::Local(LocalId(1))),
        Pattern::Wildcard,
    ])];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    let cleanup_before = function.cleanups.clone();

    let stats = desugar_function(&mut function);
    assert_eq!(stats.binds, 4);
    assert_eq!(stats.skipped_binds, 1);
    assert_eq!(function.body.stmts.len(), 10);
    assert!(matches!(
        &function.body.stmts[0],
        HirStmt::Inst(inst)
            if inst.kind == HirInstKind::Const(ConstId(0)) && inst.line == Line::new(7)
    ));
    assert!(matches!(
        &function.body.stmts[1],
        HirStmt::Inst(inst)
            if inst.kind
                == HirInstKind::StoreLocal {
                    local: LocalId(0),
                    value: Operand::Value(ValueId(0)),
                }
                && inst.line == Line::new(7)
                && inst.results.is_empty()
    ));
    assert!(matches!(function.body.stmts[2], HirStmt::Cleanup(CleanupId(0))));
    assert!(matches!(
        &function.body.stmts[4],
        HirStmt::Inst(inst)
            if inst.kind
                == HirInstKind::BindPattern {
                    pattern: PatternId(0),
                    value: Operand::Value(ValueId(1)),
                }
                && inst.line == Line::new(8)
    ));
    let HirStmt::Inst(import_bind) = &function.body.stmts[6] else {
        panic!("expected import BindPattern");
    };
    assert_eq!(import_bind.line, Line::new(9));
    assert!(matches!(
        import_bind.kind,
        HirInstKind::BindPattern {
            pattern: PatternId(1),
            value: Operand::Value(ValueId(2)),
        }
    ));
    assert_eq!(
        function.patterns[1],
        Pattern::Bind(ValueTarget::Import {
            slot: ImportSlot(0),
            name: NameId(0),
        })
    );
    assert!(matches!(
        &function.body.stmts[9],
        HirStmt::Bind { target, value_insts, ..}
            if *target == local(0) && value_insts.is_empty()
    ));
    // StoreGlobal is at position 8 after the import bind.
    let HirStmt::Inst(global_store) = &function.body.stmts[8] else {
        panic!("expected StoreGlobal");
    };
    assert_eq!(
        global_store.kind,
        HirInstKind::StoreGlobal {
            global: GlobalSlot(2),
            value: Operand::Value(ValueId(3)),
        }
    );
    assert_eq!(global_store.line, Line::new(10));
    assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Owned));
    assert_eq!(cleanup_order(&function.body), vec![CleanupId(0)]);
    assert_eq!(function.cleanups, cleanup_before);
}

#[test]
fn match_lowers_to_tests_binds_guard_branches_and_no_match() {
    let mut function = function(
        vec![Value::int(1), Value::int(2), Value::Bool(true)],
        vec![
            value_inst(HirInstKind::Const(ConstId(0)), 0, 5),
            HirStmt::Cleanup(CleanupId(0)),
            HirStmt::Match { line: Line::INTERNAL, result: None,
                scrutinee: Operand::Value(ValueId(0)),
                arms: vec![
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(0),
                        guard: None,
                        body: Region::new(vec![
                            HirStmt::Cleanup(CleanupId(1)),
                            value_inst(
                                HirInstKind::Const(ConstId(1)),
                                1,
                                20,
                            ),
                        ]),
                        result: None,
                    },
                    HirMatchArm { result_line: Line::INTERNAL,
                        pattern: PatternId(1),
                        guard: Some(crate::hir::HirMatchGuard { region: Region::default(), value: Operand::Const(ConstId(2)), line: Line::new(20) }),
                        body: Region::new(vec![HirStmt::Cleanup(CleanupId(2))]),
                        result: Some(Operand::Const(ConstId(0))),
                    },
                ],
            },
            HirStmt::Cleanup(CleanupId(3)),
        ],
    );
    function.local_decls = vec![LocalDecl { name: "tmp".into() }];
    function.patterns = vec![
        Pattern::Literal(ConstId(0)),
        Pattern::Literal(ConstId(1)),
    ];
    function.cleanups = (0..4)
        .map(|i| CleanupPoint {
            line: Line::new(10 + i),
            base: i,
            end: i + 1,
        })
        .collect();
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    let classes_before = function.value_classes.clone();
    let cleanups_before = function.cleanups.clone();

    let stats = desugar_function(&mut function);
    assert_eq!(stats.matches, 1);
    assert_eq!(stats.skipped_matches, 0);
    assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::Match { .. })));
    assert!(region_has(&function.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::TestPattern { .. }, .. })
    )));
    assert!(region_has(&function.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::BindPattern { .. }, .. })
    )));
    assert!(region_has(&function.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::NoMatch(_), .. })
    )));
    // Guard is preserved as an If condition.
    assert!(region_has(&function.body, |stmt| matches!(
        stmt,
        HirStmt::If { cond: Operand::Const(ConstId(2)), .. }
    )));
    // Body lines and cleanup markers are preserved in order.
    assert!(region_has(&function.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst {
            kind: HirInstKind::Const(ConstId(1)),
            line,
            ..
        }) if *line == Line::new(20)
    )));
    assert_eq!(
        cleanup_order(&function.body),
        vec![
            CleanupId(0),
            CleanupId(1),
            CleanupId(2),
            CleanupId(3)
        ]
    );
    assert_eq!(function.cleanups, cleanups_before);
    // Original annotation preserved; synthetic match values are scalar booleans.
    assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Scalar));
    assert_eq!(classes_before.get(&ValueId(0)), function.value_classes.get(&ValueId(0)));
    let synthetic: Vec<_> = function
        .value_classes
        .iter()
        .filter(|(id, _)| !classes_before.contains_key(id))
        .collect();
    assert!(!synthetic.is_empty());
    for (_, class) in synthetic {
        assert_eq!(*class, ValueClass::Scalar);
    }
    // Hidden matched local was allocated and initialised false.
    assert_eq!(function.local_decls.len(), 2);
    assert!(function.local_decls[1].name.contains("match matched"));
    assert!(region_has(&function.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst {
            kind: HirInstKind::StoreLocal {
                local: LocalId(1),
                value: Operand::Const(_),
            },
            ..
        })
    )));
}

#[test]
fn match_exhaustive_and_single_wildcard_behavior() {
    // Two arms with an unconditional wildcard second: arms after the
    // wildcard are unreachable and no NoMatch is emitted.
    let mut first = function(
        vec![Value::int(1)],
        vec![HirStmt::Match { line: Line::INTERNAL, result: None,
            scrutinee: Operand::Const(ConstId(0)),
            arms: vec![
                HirMatchArm { result_line: Line::INTERNAL,
                    pattern: PatternId(0),
                    guard: None,
                    body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
                    result: None,
                },
                HirMatchArm { result_line: Line::INTERNAL,
                    pattern: PatternId(1),
                    guard: None,
                    body: Region::new(vec![HirStmt::Cleanup(CleanupId(1))]),
                    result: None,
                },
                HirMatchArm { result_line: Line::INTERNAL,
                    pattern: PatternId(0),
                    guard: None,
                    body: Region::new(vec![HirStmt::Cleanup(CleanupId(2))]),
                    result: None,
                },
            ],
        }],
    );
    first.local_decls = vec![LocalDecl { name: "tmp".into() }];
    first.patterns = vec![
        Pattern::Literal(ConstId(0)),
        Pattern::Wildcard,
    ];
    let stats = desugar_function(&mut first);
    assert_eq!(stats.matches, 1);
    assert!(!region_has(&first.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::NoMatch(_), .. })
    )));
    let cleanup = cleanup_order(&first.body);
    assert_eq!(cleanup, vec![CleanupId(0), CleanupId(1)]);
    assert!(!region_has(&first.body, |stmt| matches!(
        stmt,
        HirStmt::Cleanup(CleanupId(2))
    )));

    // First arm is an unconditional binding: direct binding + body, no
    // hidden matched local and no test/NoMatch instructions.
    let mut direct = function(
        vec![Value::int(1)],
        vec![HirStmt::Match { line: Line::INTERNAL, result: None,
            scrutinee: Operand::Const(ConstId(0)),
            arms: vec![
                HirMatchArm { result_line: Line::INTERNAL,
                    pattern: PatternId(0),
                    guard: None,
                    body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
                    result: None,
                },
                HirMatchArm { result_line: Line::INTERNAL,
                    pattern: PatternId(1),
                    guard: None,
                    body: Region::new(vec![HirStmt::Cleanup(CleanupId(1))]),
                    result: None,
                },
            ],
        }],
    );
    direct.local_decls = vec![LocalDecl { name: "x".into() }];
    direct.patterns = vec![
        Pattern::Bind(ValueTarget::Local(LocalId(0))),
        Pattern::Wildcard,
    ];
    let stats = desugar_function(&mut direct);
    assert_eq!(stats.matches, 1);
    assert_eq!(direct.local_decls.len(), 1);
    assert!(matches!(
        direct.body.stmts[0],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::BindPattern { pattern: PatternId(0), .. },
            ..
        })
    ));
    assert!(matches!(direct.body.stmts[1], HirStmt::Cleanup(CleanupId(0))));
    assert!(!region_has(&direct.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::TestPattern { .. }, .. })
    )));
    assert!(!region_has(&direct.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::NoMatch(_), .. })
    )));
    assert_eq!(cleanup_order(&direct.body), vec![CleanupId(0)]);
}

#[test]
fn for_range_constant_bounds_lowers_through_range_prepare_and_preserves_body() {
    let mut function = function(
        vec![Value::int(0), Value::int(5), Value::int(2)],
        vec![
            HirStmt::Cleanup(CleanupId(0)),
            HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                target: local(0),
                start: Operand::Const(ConstId(0)),
                stop: Operand::Const(ConstId(1)),
                step: Some(Operand::Const(ConstId(2))),
                body: Region::new(vec![
                    HirStmt::Cleanup(CleanupId(1)),
                    value_inst(
                        HirInstKind::StoreLocal {
                            local: LocalId(0),
                            value: Operand::Const(ConstId(1)),
                        },
                        // StoreLocal has no result, use a separate marker below.
                        0,
                        40,
                    ),
                ]),
            },
            HirStmt::Cleanup(CleanupId(2)),
        ],
    );
    // Replace body marker with a valid 0-result StoreLocal instruction.
    if let HirStmt::ForRange { body, .. } = &mut function.body.stmts[1] {
        body.stmts[1] = inst(
            HirInstKind::StoreLocal {
                local: LocalId(0),
                value: Operand::Const(ConstId(1)),
            },
            Vec::new(),
            40,
        );
    }
    function.local_decls = vec![LocalDecl { name: "i".into() }];
    function.cleanups = (0..3)
        .map(|i| CleanupPoint {
            line: Line::new(10 + i),
            base: i,
            end: i + 1,
        })
        .collect();
    let cleanups_before = function.cleanups.clone();

    let stats = desugar_function(&mut function);
    assert_eq!(stats.for_ranges, 1);
    assert_eq!(stats.skipped_for_ranges, 0);
    assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
    // Hidden scalar local: the range state carrier. Constant ranges use
    // the same tight primitive loop as symbolic ranges.
    assert_eq!(function.local_decls.len(), 2);
    assert!(function.local_decls[1].name.contains("range state"));
    // Top-level preserves original cleanup markers around the lowered loop.
    assert_eq!(function.body.stmts.len(), 5);
    assert!(matches!(function.body.stmts[0], HirStmt::Cleanup(CleanupId(0))));
    assert!(matches!(function.body.stmts[4], HirStmt::Cleanup(CleanupId(2))));
    assert!(matches!(function.body.stmts[1], HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })));
    assert!(matches!(function.body.stmts[2], HirStmt::Inst(HirInst { kind: HirInstKind::StoreLocal { .. }, .. })));
    let HirStmt::While { cond, body, ..} = &function.body.stmts[3] else {
        panic!("expected While");
    };
    assert!(region_has(body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::RangeNext { .. }, .. })
    )));
    assert!(matches!(cond, Operand::Const(_)));
    // The lowered body still ends in the original cleanup + body line.
    assert!(region_has(body, |stmt| matches!(stmt, HirStmt::Cleanup(CleanupId(1)))));
    assert!(region_has(body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst {
            kind: HirInstKind::StoreLocal { .. },
            line,
            ..
        }) if *line == Line::new(40)
    )));
    assert!(region_has(body, |stmt| matches!(
        stmt,
        HirStmt::If { else_region, .. }
            if matches!(else_region.stmts.as_slice(), [HirStmt::Break { .. }])
    )));
    // Range operands are passed straight to the runtime primitive.
    let constants = &function.constants;
    assert!(constants.contains(&Value::int(2)));
    assert!(constants.contains(&Value::int(0)));
    assert!(constants.contains(&Value::Bool(true)));
    // All synthetic values in this function are scalar.
    for (id, class) in &function.value_classes {
        assert_eq!(*class, ValueClass::Scalar, "value {id:?}");
    }
    assert_eq!(function.cleanups, cleanups_before);
    assert_eq!(
        cleanup_order(&function.body),
        vec![CleanupId(0), CleanupId(1), CleanupId(2)]
    );
}

#[test]
fn for_range_negative_empty_invalid_and_symbolic_cases() {
    // Negative step: 5, 3, 1 -> count 3.
    let mut negative = function(
        vec![Value::int(5), Value::int(0), Value::int(-2)],
        vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
            target: local(0),
            start: Operand::Const(ConstId(0)),
            stop: Operand::Const(ConstId(1)),
            step: Some(Operand::Const(ConstId(2))),
            body: Region::default(),
        }],
    );
    negative.local_decls = vec![LocalDecl { name: "i".into() }];
    let stats = desugar_function(&mut negative);
    assert_eq!(stats.for_ranges, 1);
    assert!(!region_has(&negative.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
    assert!(region_has(&negative.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })
    )));

    // Empty range: preserved as a never-entered loop with body/cleanup kept.
    let mut empty = function(
        vec![Value::int(5), Value::int(5)],
        vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
            target: local(0),
            start: Operand::Const(ConstId(0)),
            stop: Operand::Const(ConstId(1)),
            step: None,
            body: Region::new(vec![HirStmt::Cleanup(CleanupId(0))]),
        }],
    );
    empty.local_decls = vec![LocalDecl { name: "i".into() }];
    let stats = desugar_function(&mut empty);
    assert_eq!(stats.for_ranges, 1);
    assert_eq!(empty.local_decls.len(), 2);
    assert!(matches!(
        empty.body.stmts[0],
        HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })
    ));
    assert_eq!(cleanup_order(&empty.body), vec![CleanupId(0)]);

    // Zero step is invalid: left high-level so runtime error semantics stay
    // with the future primitive lowering, counted as skipped.
    let mut invalid = function(
        vec![Value::int(0), Value::int(5), Value::int(0)],
        vec![HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
            target: local(0),
            start: Operand::Const(ConstId(0)),
            stop: Operand::Const(ConstId(1)),
            step: Some(Operand::Const(ConstId(2))),
            body: Region::default(),
        }],
    );
    invalid.local_decls = vec![LocalDecl { name: "i".into() }];
    let stats = desugar_function(&mut invalid);
    assert_eq!(stats.for_ranges, 1);
    assert_eq!(stats.skipped_for_ranges, 0);
    assert!(!region_has(&invalid.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
    assert!(region_has(&invalid.body, |stmt| matches!(
        stmt,
        HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })
    )));

    // Symbolic operands are also left intact.
    let mut symbolic = function(
        vec![Value::int(5)],
        vec![
            value_inst(HirInstKind::LoadLocal(LocalId(0)), 0, 1),
            HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                target: local(0),
                start: Operand::Value(ValueId(0)),
                stop: Operand::Const(ConstId(0)),
                step: None,
                body: Region::default(),
            },
        ],
    );
    symbolic.local_decls = vec![LocalDecl { name: "i".into() }];
    let stats = desugar_function(&mut symbolic);
    assert_eq!(stats.skipped_for_ranges, 0);
    assert!(!region_has(&symbolic.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
    assert!(matches!(
        symbolic.body.stmts[1],
        HirStmt::Inst(HirInst { kind: HirInstKind::RangePrepare { .. }, .. })
    ));
}

#[test]
fn for_enumerate_lowers_to_primitive_for_with_index_counter() {
    let mut function = function(
        vec![Value::list(vec![Value::int(10), Value::int(20)])],
        vec![
            value_inst(HirInstKind::Const(ConstId(0)), 0, 12),
            HirStmt::Cleanup(CleanupId(0)),
            HirStmt::ForEnumerate {
                line: Line::new(12),
                iter_line: Line::new(12),
                bind: EnumerateBind::Direct { index: local(0), value: local(1) },
                iter: Operand::Value(ValueId(0)),
                body: Region::new(vec![
                    HirStmt::Cleanup(CleanupId(1)),
                    inst(
                        HirInstKind::StoreLocal {
                            local: LocalId(1),
                            value: Operand::Const(ConstId(0)),
                        },
                        Vec::new(),
                        50,
                    ),
                ]),
            },
            HirStmt::Cleanup(CleanupId(2)),
        ],
    );
    function.local_decls = vec![
        LocalDecl { name: "i".into() },
        LocalDecl { name: "v".into() },
    ];
    function.annotate_value(ValueId(0), ValueClass::Owned);
    // Add cleanup table entries so preserved IDs refer to valid points.
    function.cleanups = (0..3)
        .map(|i| CleanupPoint {
            line: Line::new(20 + i),
            base: i,
            end: i + 1,
        })
        .collect();
    let cleanups_before = function.cleanups.clone();

    let stats = desugar_function(&mut function);
    assert_eq!(stats.for_enumerates, 1);
    assert_eq!(stats.skipped_for_enumerates, 0);
    assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::ForEnumerate { .. })));
    // Hidden counter and item locals appended.
    assert_eq!(function.local_decls.len(), 4);
    assert!(function.local_decls[2].name.contains("enumerate index"));
    assert!(function.local_decls[3].name.contains("enumerate item"));
    assert!(function.constants.contains(&Value::int(0)));
    assert!(function.constants.contains(&Value::int(1)));
    assert!(function.constants.contains(&Value::None));
    // Top-level preserves iterable evaluation, surrounding cleanups, and
    // keeps the original iter operand value.
    assert_eq!(function.body.stmts.len(), 6);
    assert!(matches!(function.body.stmts[1], HirStmt::Cleanup(CleanupId(0))));
    assert!(matches!(function.body.stmts[2], HirStmt::Inst(HirInst { kind: HirInstKind::ValidateEnumerate(_), .. })));
    assert!(matches!(function.body.stmts[5], HirStmt::Cleanup(CleanupId(2))));
    let HirStmt::For { pattern, iter, body, ..} = &function.body.stmts[4] else {
        panic!("expected For");
    };
    assert_eq!(*iter, Operand::Value(ValueId(0)));
    assert_eq!(*pattern, PatternId(0));
    assert_eq!(
        function.patterns[0],
        Pattern::Bind(ValueTarget::Local(LocalId(3)))
    );
    // Item load comes first (so the hidden loop-item store/load pair
    // forward in SSA), then index load/store and value target, then
    // hidden item cleared, then counter increment, then original
    // body/cleanup.
    let HirStmt::Inst(item_load) = &body.stmts[0] else {
        panic!("expected item LoadLocal");
    };
    assert!(matches!(item_load.kind, HirInstKind::LoadLocal(LocalId(3))));
    let HirStmt::Inst(idx_load) = &body.stmts[1] else {
        panic!("expected index LoadLocal");
    };
    assert!(matches!(idx_load.kind, HirInstKind::LoadLocal(LocalId(2))));
    let HirStmt::Inst(idx_store) = &body.stmts[2] else {
        panic!("expected index StoreLocal");
    };
    assert!(matches!(
        idx_store.kind,
        HirInstKind::StoreLocal { local: LocalId(0), .. }
    ));
    let HirStmt::Inst(value_store) = &body.stmts[3] else {
        panic!("expected value StoreLocal");
    };
    assert!(matches!(
        value_store.kind,
        HirInstKind::StoreLocal { local: LocalId(1), .. }
    ));
    let HirStmt::Inst(clear_item) = &body.stmts[4] else {
        panic!("expected item clear");
    };
    assert!(matches!(
        clear_item.kind,
        HirInstKind::StoreLocal {
            local: LocalId(3),
            value: Operand::Const(_),
        }
    ));
    let HirStmt::Inst(counter_reload) = &body.stmts[5] else {
        panic!("expected counter reload");
    };
    assert!(matches!(
        counter_reload.kind,
        HirInstKind::LoadLocal(LocalId(2))
    ));
    let HirStmt::Inst(increment) = &body.stmts[6] else {
        panic!("expected increment");
    };
    assert!(matches!(
        increment.kind,
        HirInstKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ));
    let HirStmt::Inst(counter_store) = &body.stmts[7] else {
        panic!("expected counter store");
    };
    assert!(matches!(
        counter_store.kind,
        HirInstKind::StoreLocal { local: LocalId(2), .. }
    ));
    assert!(matches!(body.stmts[8], HirStmt::Cleanup(CleanupId(1))));
    assert!(matches!(
        &body.stmts[9],
        HirStmt::Inst(HirInst { line, .. }) if *line == Line::new(50)
    ));
    assert_eq!(
        cleanup_order(&function.body),
        vec![CleanupId(0), CleanupId(1), CleanupId(2)]
    );
    assert_eq!(function.cleanups, cleanups_before);
    assert_eq!(function.value_class(ValueId(0)), Some(ValueClass::Owned));
    // Synthetic values: index/counter scalar, loaded item conservative Owned.
    assert!(function.value_classes.keys().any(|id| id.0 > 0));
}

#[test]
fn default_parameters_lower_to_bound_parameter_prologue() {
    let mut function = function(
        vec![Value::int(1)],
        vec![HirStmt::Return { value: None, line: Line::new(2) }],
    );
    function.is_function = true;
    function.params = vec![ParamDecl {
        name: "x".into(),
        local: LocalId(0),
        has_default: true,
        default: Some(ParamDefault {
            region: Region::new(vec![value_inst(HirInstKind::Const(ConstId(0)), 0, 30)]),
            value: Operand::Value(ValueId(0)),
            line: Line::new(30),
        }),
    }];
    function.local_decls = vec![LocalDecl { name: "x".into() }];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    let params_before = function.params.clone();
    let locals_before = function.local_decls.clone();

    let stats = desugar_function(&mut function);
    assert_eq!(stats.default_prologues, 1);
    assert_eq!(stats.binds, 0);
    assert_eq!(function.params[0].default, None);
    assert_eq!(function.params[0].has_default, true);
    assert_eq!(function.local_decls, locals_before);
    assert_eq!(function.body.stmts.len(), 3);
    let HirStmt::Inst(bound) = &function.body.stmts[0] else {
        panic!("expected ParamBound inst");
    };
    assert!(matches!(bound.kind, HirInstKind::ParamBound(0)));
    assert_eq!(bound.line, Line::new(30));
    assert_eq!(bound.results.len(), 1);
    let HirStmt::If {
        line, cond, then_region, else_region,
    } = &function.body.stmts[1]
    else {
        panic!("expected bound-parameter branch");
    };
    assert_eq!(*line, Line::new(30));
    assert_eq!(*cond, Operand::Value(bound.results[0]));
    assert!(then_region.stmts.is_empty());
    assert_eq!(else_region.stmts.len(), 2);
    assert!(matches!(
        else_region.stmts[0],
        HirStmt::Inst(HirInst { kind: HirInstKind::Const(ConstId(0)), line, .. })
            if line == Line::new(30)
    ));
    assert!(matches!(
        else_region.stmts[1],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::StoreLocal { local: LocalId(0), value: Operand::Value(ValueId(0)) },
            line,
            ..
        }) if line == Line::new(30)
    ));
    assert!(matches!(function.body.stmts[2], HirStmt::Return { value: None, .. }));
    assert_eq!(function.params[0].name, params_before[0].name);
}

#[test]
fn normalize_function_pipeline_folds_constant_range_operands() {
    let mut function = function(
        vec![Value::int(1), Value::int(2), Value::int(4)],
        vec![
            value_inst(
                HirInstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Const(ConstId(0)),
                    rhs: Operand::Const(ConstId(1)),
                },
                0,
                6,
            ),
            HirStmt::Cleanup(CleanupId(0)),
            HirStmt::ForRange { line: Line::INTERNAL, iter_line: Line::INTERNAL,
                target: local(0),
                start: Operand::Value(ValueId(0)),
                stop: Operand::Const(ConstId(2)),
                step: None,
                body: Region::new(vec![HirStmt::Cleanup(CleanupId(1))]),
            },
        ],
    );
    function.local_decls = vec![LocalDecl { name: "i".into() }];
    function.cleanups = vec![
        CleanupPoint { line: Line::new(5), base: 0, end: 1 },
        CleanupPoint { line: Line::new(8), base: 0, end: 2 },
    ];
    let stats = crate::passes::normalize_function(&mut function);
    assert_eq!(stats.fold.folded_insts, 1);
    assert_eq!(stats.desugar.for_ranges, 1);
    assert!(!region_has(&function.body, |stmt| matches!(stmt, HirStmt::ForRange { .. })));
    assert!(matches!(function.body.stmts[0], HirStmt::Inst(HirInst { kind: HirInstKind::Const(_), line, .. }) if line == Line::new(6)));
    assert_eq!(
        cleanup_order(&function.body),
        vec![CleanupId(0), CleanupId(1)]
    );
}

#[test]
fn children_functions_are_desugared_independently() {
    let mut parent = function(Vec::new(), Vec::new());
    let mut child = function(
        vec![Value::int(1)],
        vec![inst(
            HirInstKind::AssignPlace {
                place: Place {
                    root: SlotRef::Local(LocalId(0)),
                    segments: Vec::new(),
                },
                value: Operand::Const(ConstId(0)),
                op: Some(BinaryOp::Mul),
            },
            Vec::new(),
            9,
        )],
    );
    child.local_decls = vec![LocalDecl { name: "x".into() }];
    parent.children.push(child);
    let stats = desugar_function(&mut parent);
    assert_eq!(stats.functions, 2);
    assert_eq!(stats.compound_assigns, 1);
    assert_eq!(parent.children[0].body.stmts.len(), 3);
}
