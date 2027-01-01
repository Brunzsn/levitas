use super::*;
use levitas_syntax::parse_source;

fn context_from_stmts(stmts: &[Stmt]) -> ModuleContext {
    let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(stmts)
        .into_iter()
        .collect();
    names.sort();
    let globals = names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.clone(), index as u32))
        .collect();
    ModuleContext {
        globals,
        ..Default::default()
    }
}

fn lower_source(source: &str) -> HirFunction {
    let stmts = parse_source(source).expect("parse");
    let module = context_from_stmts(&stmts);
    lower_program(&stmts, &module, RootOptions::default()).expect("lower")
}

fn try_lower_source(source: &str) -> LowerResult<HirFunction> {
    let stmts = parse_source(source).expect("parse");
    let module = context_from_stmts(&stmts);
    lower_program(&stmts, &module, RootOptions::default())
}

fn insts_in(region: &Region) -> Vec<&HirInst> {
    let mut out = Vec::new();
    fn walk<'a>(region: &'a Region, out: &mut Vec<&'a HirInst>) {
        for stmt in &region.stmts {
            match stmt {
                HirStmt::Inst(inst) => out.push(inst),
                HirStmt::Bind { value_insts, .. } => out.extend(value_insts.iter()),
                HirStmt::If {
                    then_region,
                    else_region,
                    ..
                } => {
                    walk(then_region, out);
                    walk(else_region, out);
                }
                HirStmt::While { body, .. }
                | HirStmt::For { body, .. }
                | HirStmt::ForRange { body, .. }
                | HirStmt::ForEnumerate { body, .. }
                | HirStmt::InlineRegion { body, .. } => walk(body, out),
                HirStmt::Match { arms, .. } => {
                    for arm in arms {
                        walk(&arm.body, out);
                    }
                }
                HirStmt::Try {
                    try_region,
                    catch_region,
                    finally_region,
                    ..
                } => {
                    walk(try_region, out);
                    if let Some(region) = catch_region {
                        walk(region, out);
                    }
                    if let Some(region) = finally_region {
                        walk(region, out);
                    }
                }
                HirStmt::Return { .. }
                | HirStmt::ReplResult { .. }
                | HirStmt::Break { .. }
                | HirStmt::Continue { .. }
                | HirStmt::Throw { .. }
                | HirStmt::Cleanup(_) => {}
            }
        }
    }
    walk(region, &mut out);
    out
}

#[test]
fn lower_function_entrypoint_and_root_options() {
    let source = "function f(a) {\n  return a\n}\n";
    let stmts = parse_source(source).expect("parse");
    let StmtKind::FnDef { params, body, .. } = &stmts[0].kind else {
        panic!("expected FnDef");
    };
    let function = lower_function(Some("f"), params, body, false, &ModuleContext::default())
        .expect("lower standalone function");
    assert!(function.is_function);
    assert_eq!(function.name, "f");
    assert_eq!(function.self_slot, Some(LocalId(0)));
    assert_eq!(
        function
            .local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["f", "a"]
    );
    assert_eq!(
        function.params,
        vec![ParamDecl { default: None,
            name: "a".to_string(),
            local: LocalId(1),
            has_default: false,
        }]
    );
    assert_eq!(function.body.stmts.len(), 2);
    assert!(matches!(
        function.body.stmts[1],
        HirStmt::Return { value: Some(Operand::Value(_)), .. }
    ));

    let root = lower_program(
        &[],
        &ModuleContext::default(),
        RootOptions {
            flow_line_zero: true,
            repl_result: true,
        },
    )
    .expect("lower empty root");
    assert!(!root.is_function);
    assert!(root.flow_line_zero);
    assert!(root.repl_result);
    assert!(root.body.stmts.is_empty());
}

#[test]
fn lowers_root_statements_with_lines_constants_and_classes() {
    let function = lower_source("x = 1\ny = \"hi\"\nz = [x, y]\nm = {\"k\": true}\n");
    assert!(!function.is_function);
    assert!(function.local_decls.is_empty());
    assert_eq!(function.body.stmts.len(), 8);

    let insts = insts_in(&function.body);
    let list = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::List(_)))
        .expect("list op");
    assert_eq!(list.line, Line::new(3));
    let list_value = list.results[0];
    assert_eq!(function.value_class(list_value), Some(ValueClass::Owned));
    match &list.kind {
        HirInstKind::List(items) => {
            assert_eq!(items.len(), 2);
            assert!(matches!(items[0], Operand::Value(_)));
            assert!(matches!(items[1], Operand::Value(_)));
        }
        _ => unreachable!(),
    }

    let map = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Map(_)))
        .expect("map op");
    assert_eq!(map.line, Line::new(4));
    assert_eq!(
        function.value_class(map.results[0]),
        Some(ValueClass::Owned)
    );
    match &map.kind {
        HirInstKind::Map(pairs) => {
            assert_eq!(pairs.len(), 1);
            assert!(matches!(pairs[0].0, Operand::Const(_)));
            assert!(matches!(pairs[0].1, Operand::Const(_)));
        }
        _ => unreachable!(),
    }

    let loads: Vec<_> = insts
        .iter()
        .filter(|inst| matches!(inst.kind, HirInstKind::LoadGlobal(_)))
        .collect();
    assert_eq!(loads.len(), 2);
    assert!(loads.iter().all(|inst| inst.line == Line::new(3)));
    for load in &loads {
        assert_eq!(
            function.value_class(load.results[0]),
            Some(ValueClass::Unknown)
        );
    }

    let stores: Vec<_> = function
        .body
        .stmts
        .iter()
        .filter_map(|stmt| match stmt {
            HirStmt::Inst(inst) => match &inst.kind {
                HirInstKind::StoreGlobal { .. } => Some(inst.line),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert_eq!(
        stores,
        vec![Line::new(1), Line::new(2), Line::new(3), Line::new(4)]
    );
    assert!(matches!(
        &function.constants[0],
        Value::Number(Number::Int(1))
    ));
}

#[test]
fn lowers_functions_locals_captures_and_children() {
    let function = lower_source(
        "g = 1\nfunction outer(a) {\n  local = a + g\n  function inner(b) {\n    return b + local + a\n  }\n  return inner\n}\n",
    );
    assert_eq!(function.children.len(), 1);
    let outer = &function.children[0];
    assert_eq!(outer.name, "outer");
    assert!(outer.is_function);
    assert!(!outer.is_async);
    assert_eq!(outer.self_slot, Some(LocalId(0)));
    assert_eq!(
        outer
            .local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["outer", "a", "inner", "local"]
    );
    assert_eq!(
        outer.params,
        vec![ParamDecl { default: None,
            name: "a".to_string(),
            local: LocalId(1),
            has_default: false,
        }]
    );
    assert!(outer.capture_sources.is_empty());
    assert_eq!(outer.children.len(), 1);

    let inner = &outer.children[0];
    assert_eq!(inner.name, "inner");
    assert_eq!(
        inner
            .local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["inner", "b"]
    );
    assert_eq!(inner.self_slot, Some(LocalId(0)));
    assert_eq!(
        inner.capture_sources,
        vec![
            CaptureSource::ParentLocal(LocalId(3)),
            CaptureSource::ParentLocal(LocalId(1)),
        ]
    );

    let outer_insts = insts_in(&outer.body);
    assert!(outer_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ) && inst.line == Line::new(3)));
    assert!(outer_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::StoreLocal { local, .. } if *local == LocalId(3)
    ) && inst.line == Line::new(3)));
    assert!(outer_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::LoadGlobal(GlobalSlot(0))
    ) && inst.line == Line::new(3)));

    let inner_insts = insts_in(&inner.body);
    let captures: Vec<_> = inner_insts
        .iter()
        .filter_map(|inst| match inst.kind {
            HirInstKind::LoadCapture(idx) => Some((idx, inst.line)),
            _ => None,
        })
        .collect();
    assert_eq!(
        captures,
        vec![(CaptureIdx(0), Line::new(5)), (CaptureIdx(1), Line::new(5)),]
    );
    assert!(inner_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::LoadLocal(local) if *local == LocalId(1)
    ) && inst.line == Line::new(5)));
    for inst in inner_insts {
        if !matches!(
            inst.kind,
            HirInstKind::StoreLocal { .. }
                | HirInstKind::LoadLocal(_)
                | HirInstKind::LoadCapture(_)
                | HirInstKind::LoadGlobal(_)
                | HirInstKind::Binary { .. }
                | HirInstKind::StoreGlobal { .. }
                | HirInstKind::AssignPlace { .. }
                | HirInstKind::BindPattern { .. }
                | HirInstKind::Raise { .. }
                | HirInstKind::Throw(_)
                | HirInstKind::NoMatch(_)
                | HirInstKind::Const(_)
                | HirInstKind::Call { .. }
                | HirInstKind::MethodCall { .. }
                | HirInstKind::MakeClosure(_)
                | HirInstKind::List(_)
                | HirInstKind::Map(_)
                | HirInstKind::Format(_)
                | HirInstKind::Slice { .. }
                | HirInstKind::Construct { .. }
                | HirInstKind::GetAttr { .. }
                | HirInstKind::Index { .. }
                | HirInstKind::Await(_)
                | HirInstKind::Unary { .. }
                | HirInstKind::Truthy(_)
                | HirInstKind::LoadImport { .. }
                | HirInstKind::LoadName(_)
                | HirInstKind::LoadUndefined(_)
                | HirInstKind::ReadPlace(_)
                | HirInstKind::TestPattern { .. }
                | HirInstKind::ResolveVariantHead { .. }
        ) {
            assert_eq!(inst.results.len(), 1);
            assert!(inner.value_class(inst.results[0]).is_some());
        }
    }
}

#[test]
fn lowers_control_flow_and_recomputes_while_condition_in_body() {
    let function = lower_source(
        "function f(n) {\n  if n > 0 {\n    return 1\n  }\n  i = 0\n  total = 1\n  while i < n {\n    total += i\n    i += 1\n  }\n  return total\n}\n",
    );
    let f = &function.children[0];
    assert_eq!(
        f.local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["f", "n", "i", "total"]
    );
    assert_eq!(f.body.stmts.len(), 8);
    let HirStmt::If {
        cond, then_region, ..
    } = &f.body.stmts[2]
    else {
        panic!("expected If, got {:?}", f.body.stmts[2]);
    };
    assert!(matches!(cond, Operand::Value(_)));
    assert!(matches!(
        then_region.stmts.as_slice(),
        [HirStmt::Return { value: Some(Operand::Const(_)), .. }]
    ));
    assert!(matches!(
        f.body.stmts[3],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::StoreLocal { local: LocalId(2), .. },
            line,
            ..
        }) if line == Line::new(5)
    ));
    assert!(matches!(
        f.body.stmts[4],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::StoreLocal { local: LocalId(3), .. },
            line,
            ..
        }) if line == Line::new(6)
    ));

    let HirStmt::While { cond, body, ..} = &f.body.stmts[5] else {
        panic!("expected While, got {:?}", f.body.stmts[5]);
    };
    let true_id = cond
        .as_const()
        .expect("while wrapper condition is constant true");
    assert_eq!(f.constants[true_id.index()], Value::Bool(true));
    assert!(matches!(
        body.stmts[0],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::LoadLocal(LocalId(2)),
            line,
            ..
        }) if line == Line::new(7)
    ));
    assert!(matches!(
        body.stmts[1],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::LoadLocal(LocalId(1)),
            line,
            ..
        }) if line == Line::new(7)
    ));
    assert!(matches!(
        body.stmts[2],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::Binary { op: BinaryOp::Lt, .. },
            line,
            ..
        }) if line == Line::new(7)
    ));
    let HirStmt::If {
        then_region,
        else_region,
        ..
    } = &body.stmts[3]
    else {
        panic!("expected inner If");
    };
    assert!(matches!(else_region.stmts.as_slice(), [HirStmt::Break { .. }]));
    let then_insts = insts_in(then_region);
    assert!(then_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::AssignPlace { place, op: Some(BinaryOp::Add), .. }
            if place.root == SlotRef::Local(LocalId(3))
    ) && inst.line == Line::new(8)));
    assert!(then_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::AssignPlace { place, op: Some(BinaryOp::Add), .. }
            if place.root == SlotRef::Local(LocalId(2))
    ) && inst.line == Line::new(9)));
}

fn contains_flow(region: &Region, want_continue: bool) -> bool {
    region.stmts.iter().any(|stmt| match stmt {
        HirStmt::Continue { .. } => want_continue,
        HirStmt::Break { .. } => !want_continue,
        HirStmt::If {
            then_region,
            else_region,
            ..
        } => {
            contains_flow(then_region, want_continue)
                || contains_flow(else_region, want_continue)
        }
        _ => false,
    })
}

#[test]
fn lowers_for_loops_with_direct_and_destructured_patterns() {
    let function = lower_source(
        "function loops(xs) {\n  for x in xs {\n    if x == 2 {\n      continue\n    }\n    if x == 3 {\n      break\n    }\n  }\n  for [a, b] in xs {\n    print(a, b)\n  }\n}\n",
    );
    let loops = &function.children[0];
    assert_eq!(
        loops
            .local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["loops", "xs", "a", "b", "x"]
    );
    let HirStmt::For {
        pattern,
        iter,
        body,
        ..
    } = &loops.body.stmts[1]
    else {
        panic!("expected first For, got {:?}", loops.body.stmts[1]);
    };
    assert!(matches!(iter, Operand::Value(_)));
    assert_eq!(
        loops.patterns[pattern.index()],
        Pattern::Bind(ValueTarget::Local(LocalId(4)))
    );
    let first_insts = insts_in(body);
    assert!(first_insts.iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::Binary {
            op: BinaryOp::Eq,
            ..
        }
    ) && inst.line == Line::new(3)));
    assert!(
        first_insts
            .iter()
            .any(|inst| matches!(inst.kind, HirInstKind::LoadLocal(LocalId(4))))
    );
    assert!(contains_flow(body, true));
    assert!(contains_flow(body, false));

    let HirStmt::For { pattern, body, .. } = &loops.body.stmts[3] else {
        panic!("expected second For, got {:?}", loops.body.stmts[3]);
    };
    assert_eq!(
        loops.patterns[pattern.index()],
        Pattern::List(vec![
            Pattern::Bind(ValueTarget::Local(LocalId(2))),
            Pattern::Bind(ValueTarget::Local(LocalId(3))),
        ])
    );
    let call = insts_in(body)
        .into_iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
        .expect("print call");
    assert_eq!(call.line, Line::new(11));
    match &call.kind {
        HirInstKind::Call { callee, args, .. } => {
            let Operand::Const(const_id) = callee else {
                panic!("print should resolve to a static builtin constant");
            };
            assert_eq!(
                loops.constants[const_id.index()],
                Value::BuiltinRef("print")
            );
            assert_eq!(args.len(), 2);
        }
        _ => unreachable!(),
    }
}

#[test]
fn resolves_static_builtins_imports_globals_and_namespace_exports() {
    let source = "from m import foo\nimport ns\ng = 1\nfunction f(x) {\n  y = foo(x, k=2)\n  z = length(y)\n  w = g + ns.answer\n  return w\n}\n";
    let stmts = parse_source(source).expect("parse");
    let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(&stmts)
        .into_iter()
        .collect();
    names.sort();
    let globals = names
        .iter()
        .enumerate()
        .map(|(index, name)| (name.clone(), index as u32))
        .collect();
    let mut imports = HashSet::new();
    imports.insert("foo".to_string());
    imports.insert("ns".to_string());
    let mut import_slots = HashMap::new();
    import_slots.insert("foo".to_string(), 1);
    import_slots.insert("ns".to_string(), 2);
    let mut namespace_imports = HashMap::new();
    namespace_imports.insert("ns".to_string(), 7usize);
    let mut module_export_slots = HashMap::new();
    let mut exports = HashMap::new();
    exports.insert("answer".to_string(), 3u32);
    module_export_slots.insert(7usize, exports);
    let module = ModuleContext {
        module_identity: String::new(),
        globals,
        imports,
        import_slots,
        namespace_imports,
        module_export_slots,
        dynamic: false,
        mutable_globals: false,
    };
    let root = lower_program(&stmts, &module, RootOptions::default()).expect("lower");
    assert_eq!(root.body.stmts.len(), 3);
    assert_eq!(root.children.len(), 1);
    let f = &root.children[0];
    assert_eq!(
        f.local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["f", "x", "w", "y", "z"]
    );

    let insts = insts_in(&f.body);
    let foo_load = insts
        .iter()
        .find(|inst| {
            matches!(
                inst.kind,
                HirInstKind::LoadImport {
                    slot: ImportSlot(1),
                    ..
                }
            )
        })
        .expect("foo import load");
    assert_eq!(foo_load.line, Line::new(5));
    let call = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
        .expect("foo call");
    assert_eq!(call.line, Line::new(5));
    match &call.kind {
        HirInstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            assert_eq!(callee, &Operand::Value(foo_load.results[0]));
            assert_eq!(args.len(), 1);
            assert_eq!(kwargs.len(), 1);
            assert_eq!(f.names[kwargs[0].0.index()], "k");
        }
        _ => unreachable!(),
    }

    let length_call = insts
        .iter()
        .filter(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
        .nth(1)
        .expect("length call");
    assert_eq!(length_call.line, Line::new(6));
    match &length_call.kind {
        HirInstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            assert!(kwargs.is_empty());
            assert_eq!(args.len(), 1);
            let Operand::Const(const_id) = callee else {
                panic!("length callee should be a builtin constant");
            };
            assert_eq!(f.constants[const_id.index()], Value::BuiltinRef("length"));
        }
        _ => unreachable!(),
    }

    let get_attr = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::GetAttr { .. }))
        .expect("namespace export read");
    match &get_attr.kind {
        HirInstKind::GetAttr { attr, export, .. } => {
            assert_eq!(f.names[attr.index()], "answer");
            assert_eq!(*export, Some(ExportSlot(3)));
        }
        _ => unreachable!(),
    }
    assert_eq!(get_attr.line, Line::new(7));
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::LoadGlobal(GlobalSlot(_))
    ) && inst.line == Line::new(7)));
    assert!(insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ) && inst.line == Line::new(7)));
    assert!(insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::StoreLocal { local, .. } if *local == LocalId(2)
    ) && inst.line == Line::new(7)));
}

#[test]
fn lowers_maps_and_numeric_constant_subtypes() {
    let function = lower_source("a = 1\nb = 1\nc = 2.0\nd = 2\ne = {\"k\": true}\n");
    let int_1 = function
        .constants
        .iter()
        .filter(|value| matches!(value, Value::Number(Number::Int(1))))
        .count();
    assert_eq!(int_1, 1);
    let int_2 = function
        .constants
        .iter()
        .filter(|value| matches!(value, Value::Number(Number::Int(2))))
        .count();
    let float_2 = function
        .constants
        .iter()
        .filter(|value| {
            matches!(
                value,
                Value::Number(Number::Float(value))
                    if value.to_bits() == 2.0f64.to_bits()
            )
        })
        .count();
    assert_eq!((int_2, float_2), (1, 1));
    let map = insts_in(&function.body)
        .into_iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Map(_)))
        .expect("map op");
    assert_eq!(map.line, Line::new(5));
    assert_eq!(
        function.value_class(map.results[0]),
        Some(ValueClass::Owned)
    );
}

#[test]
fn lowers_method_calls_with_place_receivers_and_method_metadata() {
    let function = lower_source("function f(xs) {\n  return xs.length()\n}\n");
    let f = &function.children[0];
    let insts = insts_in(&f.body);
    let call = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::MethodCall { .. }))
        .expect("method call");
    assert_eq!(call.line, Line::new(2));
    match &call.kind {
        HirInstKind::MethodCall {
            receiver,
            method,
            method_id,
            method_flags,
            args,
            kwargs,
            export,
        } => {
            assert_eq!(
                receiver,
                &MethodReceiver::Place(Place {
                    root: SlotRef::Local(LocalId(1)),
                    segments: Vec::new(),
                })
            );
            assert_eq!(f.names[method.index()], "length");
            assert_eq!(*method_id, MethodId::Length);
            assert!(method_flags.contains(levitas_core::ops::MethodFlags::READ_ONLY));
            assert!(args.is_empty());
            assert!(kwargs.is_empty());
            assert_eq!(*export, None);
        }
        _ => unreachable!(),
    }

    let mutating = lower_source("function f(xs) {\n  xs.append(1)\n}\n");
    let f = &mutating.children[0];
    let call_insts = insts_in(&f.body);
    let call = call_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::MethodCall { .. }))
        .expect("mutating place method call");
    assert_eq!(call.line, Line::new(2));
    match &call.kind {
        HirInstKind::MethodCall {
            receiver,
            method,
            method_id,
            method_flags,
            args,
            ..
        } => {
            assert_eq!(
                receiver,
                &MethodReceiver::Place(Place {
                    root: SlotRef::Local(LocalId(1)),
                    segments: Vec::new(),
                })
            );
            assert_eq!(f.names[method.index()], "append");
            assert_eq!(*method_id, MethodId::Append);
            assert!(method_flags.contains(levitas_core::ops::MethodFlags::MUTATING_NAME));
            assert_eq!(args.len(), 1);
        }
        _ => unreachable!(),
    }

    let temp = lower_source("function f(xs) {\n  return (xs).append(1)\n}\n");
    let f = &temp.children[0];
    let call_insts = insts_in(&f.body);
    let call = call_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::MethodCall { .. }))
        .expect("parenthesized temporary method call");
    match &call.kind {
        HirInstKind::MethodCall { receiver, .. } => {
            assert!(matches!(receiver, MethodReceiver::Value(_)));
        }
        _ => unreachable!(),
    }
}


#[test]
fn lowers_record_enum_declarations_constructs_and_dotted_heads() {
    let function = lower_source(
        "record Point { x, y }\nenum Color { Red, Blue { x } }\np = Point { x: 1, y: 2 }\nc = Color.Red\n",
    );
    let insts = insts_in(&function.body);
    let record_const = insts
        .iter()
        .find(|inst| match &inst.kind {
            HirInstKind::Const(id) => {
                matches!(function.constants[id.index()], Value::RecordType(_))
            }
            _ => false,
        })
        .expect("record type const");
    assert_eq!(record_const.line, Line::new(1));
    let enum_const = insts
        .iter()
        .find(|inst| match &inst.kind {
            HirInstKind::Const(id) => {
                matches!(function.constants[id.index()], Value::EnumType(_))
            }
            _ => false,
        })
        .expect("enum type const");
    assert_eq!(enum_const.line, Line::new(2));
    let construct = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Construct { .. }))
        .expect("construct");
    assert_eq!(construct.line, Line::new(3));
    assert_eq!(
        function.value_class(construct.results[0]),
        Some(ValueClass::Owned)
    );
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::CheckConstructHead(_)
    )));
    match &construct.kind {
        HirInstKind::Construct { head, fields } => {
            assert!(matches!(head, ConstructHead::Value(Operand::Value(_))));
            assert_eq!(fields.len(), 2);
            assert_eq!(function.names[fields[0].0.index()], "x");
            assert_eq!(function.names[fields[1].0.index()], "y");
        }
        _ => unreachable!(),
    }
    let get_attr = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::GetAttr { .. }))
        .expect("nullary enum variant read");
    assert_eq!(get_attr.line, Line::new(4));
    match &get_attr.kind {
        HirInstKind::GetAttr { attr, export, .. } => {
            assert_eq!(function.names[attr.index()], "Red");
            assert_eq!(*export, None);
        }
        _ => unreachable!(),
    }

    let dotted = lower_source("record Point { x, y }\nns = Point\nq = ns.Point { x: 1 }\n");
    let dotted_insts = insts_in(&dotted.body);
    let prepare = dotted_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::PrepareConstructHead { .. }))
        .expect("dotted head prepare");
    assert_eq!(prepare.line, Line::new(3));
    assert_eq!(prepare.results.len(), 2);
    let construct = dotted_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Construct { .. }))
        .expect("dotted construct");
    match &construct.kind {
        HirInstKind::Construct {
            head:
                ConstructHead::Dotted {
                    variant_selected,
                    ..
                },
            ..
        } => {
            assert_eq!(
                *variant_selected,
                Operand::Value(prepare.results[1])
            );
        }
        other => panic!("expected dotted construct, got {other:?}"),
    }
}

#[test]
fn lowers_match_patterns_and_dynamic_guards() {
    let function = lower_source(
        "function describe(v) {\n  return match v {\n    0 => \"zero\"\n    n if true => f\"n={n}\"\n    _ => \"other\"\n  }\n}\n",
    );
    let describe = &function.children[0];
    assert_eq!(
        describe
            .local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["describe", "v", "n", "<temp:3:match>"]
    );
    assert_eq!(describe.patterns.len(), 3);
    assert!(matches!(
        describe.patterns[0],
        Pattern::Literal(id)
            if matches!(describe.constants[id.index()], Value::Number(Number::Int(0)))
    ));
    assert_eq!(
        describe.patterns[1],
        Pattern::Bind(ValueTarget::Local(LocalId(2)))
    );
    assert_eq!(describe.patterns[2], Pattern::Wildcard);

    let HirStmt::Match { scrutinee, arms, ..} = &describe.body.stmts[1] else {
        panic!("expected Match, got {:?}", describe.body.stmts[1]);
    };
    assert!(matches!(scrutinee, Operand::Value(_)));
    assert_eq!(arms.len(), 3);
    assert!(arms[0].guard.is_none());
    let guard = arms[1].guard.as_ref().expect("constant guard preserved");
    let Some(guard_id) = guard.value.as_const() else {
        panic!("constant guard should be an operand constant");
    };
    assert_eq!(describe.constants[guard_id.index()], Value::Bool(true));
    assert!(matches!(arms[1].result, Some(Operand::Value(_))));
    assert!(matches!(arms[2].result, Some(Operand::Const(_))));
    assert!(matches!(
        describe.body.stmts[2],
        HirStmt::Inst(HirInst {
            kind: HirInstKind::LoadLocal(LocalId(3)),
            line,
            ..
        }) if line == Line::new(2)
    ));
    assert!(matches!(
        describe.body.stmts[3],
        HirStmt::Inst(HirInst { kind: HirInstKind::StoreLocal { local: LocalId(3), .. }, .. })
    ));
    assert!(matches!(
        describe.body.stmts[4],
        HirStmt::Return { value: Some(Operand::Value(_)), .. }
    ));

    let dynamic = lower_source(
        "function f(v) {\n  return match v {\n    n if n > 0 => n\n    _ => 0\n  }\n}\n",
    );
    let f = &dynamic.children[0];
    let HirStmt::Match { arms, .. } = &f.body.stmts[1] else {
        panic!("expected match");
    };
    let guard = arms[0].guard.as_ref().expect("dynamic guard preserved");
    assert_eq!(guard.line, Line::new(3));
    let guard_insts = insts_in(&guard.region);
    assert!(guard_insts.iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::Binary {
            op: BinaryOp::Gt,
            ..
        }
    ) && inst.line == Line::new(3)));
}

#[test]
fn lowers_match_statement_and_block_arm_without_result_temp() {
    let function = lower_source(
        "function g(v) {\n  match v {\n    _ => {\n      print(v)\n    }\n  }\n}\n",
    );
    let g = &function.children[0];
    assert_eq!(
        g.local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["g", "v"]
    );
    assert_eq!(g.body.stmts.len(), 2);
    let HirStmt::Match { arms, .. } = &g.body.stmts[1] else {
        panic!("expected Match statement");
    };
    assert_eq!(arms.len(), 1);
    assert!(arms[0].result.is_none());
    let call = insts_in(&arms[0].body)
        .into_iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
        .expect("print call in block arm");
    assert_eq!(call.line, Line::new(4));
}

#[test]
fn lowers_slices_formats_unary_binary_if_expr_and_short_circuit() {
    let function = lower_source(
        "function calc(a, b) {\n  s = f\"a={a}, b={b}\"\n  part = [1, 2, 3][a:b]\n  x = -a + (if a > 0 { b } else { 2 })\n  y = a and b or not a\n  return [s, part, x, y]\n}\n",
    );
    let calc = &function.children[0];
    let local_names: Vec<_> = calc
        .local_decls
        .iter()
        .map(|decl| decl.name.as_str())
        .collect();
    assert_eq!(
        &local_names[..7],
        &["calc", "a", "b", "part", "s", "x", "y"]
    );
    assert_eq!(local_names.len(), 10);
    assert!(
        local_names[7..]
            .iter()
            .all(|name| name.starts_with("<temp:"))
    );

    let insts = insts_in(&calc.body);
    let format = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Format(_)))
        .expect("format");
    assert_eq!(format.line, Line::new(2));
    assert_eq!(calc.value_class(format.results[0]), Some(ValueClass::Owned));
    match &format.kind {
        HirInstKind::Format(parts) => {
            assert_eq!(parts.len(), 4);
            assert!(matches!(&parts[0], FormatPart::Text(text) if text == "a="));
            assert!(matches!(&parts[1], FormatPart::Value(Operand::Value(_))));
            assert!(matches!(&parts[2], FormatPart::Text(text) if text == ", b="));
            assert!(matches!(&parts[3], FormatPart::Value(Operand::Value(_))));
        }
        _ => unreachable!(),
    }

    let slice = insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Slice { .. }))
        .expect("slice");
    assert_eq!(slice.line, Line::new(3));
    assert_eq!(calc.value_class(slice.results[0]), Some(ValueClass::Owned));
    match &slice.kind {
        HirInstKind::Slice { bounds, .. } => {
            assert!(bounds.start.is_some());
            assert!(bounds.stop.is_some());
            assert!(bounds.step.is_none());
        }
        _ => unreachable!(),
    }

    let unary = insts
        .iter()
        .find(|inst| {
            matches!(
                inst.kind,
                HirInstKind::Unary {
                    op: UnaryOp::Neg,
                    ..
                }
            )
        })
        .expect("negation");
    assert_eq!(unary.line, Line::new(4));
    assert_eq!(calc.value_class(unary.results[0]), Some(ValueClass::Scalar));
    let truthy_count = insts
        .iter()
        .filter(|inst| matches!(inst.kind, HirInstKind::Truthy(_)))
        .count();
    assert_eq!(truthy_count, 2, "and and or RHS truthiness conversions");
    let logical_if = calc
        .body
        .stmts
        .iter()
        .filter(|stmt| matches!(stmt, HirStmt::If { .. }))
        .count();
    assert!(
        logical_if >= 3,
        "if-expr, and, and or each use structured If"
    );
    let returns = calc
        .body
        .stmts
        .iter()
        .filter(|stmt| matches!(stmt, HirStmt::Return { value: Some(_), .. }))
        .count();
    assert_eq!(returns, 1);
    assert!(
        calc.value_classes
            .values()
            .any(|class| *class == ValueClass::Owned)
    );
    assert!(
        calc.value_classes
            .values()
            .any(|class| *class == ValueClass::Scalar)
    );
}

#[test]
fn lowers_try_catch_finally_throw_and_await() {
    let function = lower_source(
        "async function h(x) {\n  try {\n    y = await x\n    if y == 0 {\n      throw \"zero\"\n    }\n    return y\n  } catch e {\n    return f\"err:{e}\"\n  } finally {\n    print(\"done\")\n  }\n}\n",
    );
    let h = &function.children[0];
    assert!(h.is_function);
    assert!(h.is_async);
    assert_eq!(
        h.local_decls
            .iter()
            .map(|decl| decl.name.as_str())
            .collect::<Vec<_>>(),
        vec!["h", "x", "e", "y"]
    );
    assert_eq!(h.body.stmts.len(), 1);
    let HirStmt::Try {
        try_region,
        catch_binding,
        catch_region,
        finally_region, ..} = &h.body.stmts[0]
    else {
        panic!("expected Try, got {:?}", h.body.stmts[0]);
    };
    assert_eq!(
        catch_binding,
        &Some(BindTarget::Slot(ValueTarget::Local(LocalId(2))))
    );
    let try_insts = insts_in(try_region);
    let await_inst = try_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Await(_)))
        .expect("await");
    assert_eq!(await_inst.line, Line::new(3));
    assert_eq!(
        h.value_class(await_inst.results[0]),
        Some(ValueClass::Unknown)
    );
    assert!(!try_insts.iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::Unary {
            op: UnaryOp::Await,
            ..
        }
    )));
    let throw = try_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Throw(_)))
        .expect("throw");
    assert_eq!(throw.line, Line::new(5));
    assert!(throw.results.is_empty());

    let catch_insts = insts_in(catch_region.as_ref().expect("catch region"));
    let catch_format = catch_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Format(_)))
        .expect("catch format");
    assert_eq!(catch_format.line, Line::new(9));
    assert!(
        catch_region
            .as_ref()
            .unwrap()
            .stmts
            .iter()
            .any(|stmt| matches!(stmt, HirStmt::Return { value: Some(Operand::Value(_)), .. }))
    );

    let finally_insts = insts_in(finally_region.as_ref().expect("finally region"));
    let print_call = finally_insts
        .iter()
        .find(|inst| matches!(inst.kind, HirInstKind::Call { .. }))
        .expect("print in finally");
    assert_eq!(print_call.line, Line::new(11));
}

#[test]
fn lowers_default_parameter_metadata_and_allows_slot_collision() {
    let function =
        lower_source("function greet(name = \"world\", times = 2) {\n  return name\n}\n");
    let greet = &function.children[0];
    assert_eq!(greet.params.len(), 2);
    assert!(greet.params.iter().all(|param| param.has_default));
    assert_eq!(greet.params[0].local, LocalId(1));
    assert_eq!(greet.params[1].local, LocalId(2));
    assert_eq!(greet.body.stmts.len(), 2);
    for index in 0..2 {
        let default = greet.params[index]
            .default
            .as_ref()
            .expect("default expression region preserved");
        assert_eq!(default.line, Line::new(1));
        assert!(matches!(default.value, Operand::Const(_)));
    }

    let with_param_default = lower_source("function add(a, b = a + 1) {\n  return b\n}\n");
    let add = &with_param_default.children[0];
    let default = add.params[1]
        .default
        .as_ref()
        .expect("dependent default preserved");
    let default_insts = insts_in(&default.region);
    assert!(
        default_insts
            .iter()
            .any(|inst| matches!(inst.kind, HirInstKind::LoadLocal(LocalId(1))))
    );
    assert!(default_insts.iter().any(|inst| matches!(
        &inst.kind,
        HirInstKind::Binary {
            op: BinaryOp::Add,
            ..
        }
    ) && inst.line == Line::new(1)));

    // A default colliding with the self slot is representable through the
    // bound-parameter check (no probe-based collision workaround).
    let dup = lower_source("function dup(dup = 1) {\n  return dup\n}\n");
    let dup_fn = &dup.children[0];
    assert_eq!(dup_fn.params[0].local, LocalId(0));
    assert!(dup_fn.params[0].default.is_some());
}

#[test]
fn resolves_dynamic_and_undefined_names_and_import_assignment() {
    let source = "function f() {\n  x = missing\n  y = maybe\n  z = foo\n}\n";
    let stmts = parse_source(source).expect("parse");
    let mut globals = HashMap::new();
    globals.insert("f".to_string(), 0);
    let mut imports = HashSet::new();
    imports.insert("foo".to_string());
    let mut import_slots = HashMap::new();
    import_slots.insert("foo".to_string(), 4);
    let module = ModuleContext {
        globals,
        imports,
        import_slots,
        dynamic: false,
        ..Default::default()
    };
    let function = lower_program(&stmts, &module, RootOptions::default()).expect("lower");
    let f = &function.children[0];
    let insts = insts_in(&f.body);
    assert!(
        insts
            .iter()
            .any(|inst| matches!(inst.kind, HirInstKind::LoadUndefined(_))
                && inst.line == Line::new(2))
    );
    assert!(insts.iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::LoadImport {
            slot: ImportSlot(4),
            ..
        }
    ) && inst.line == Line::new(4)));

    // Dynamic modules use name-based lookup for unresolved names.
    let dynamic_module = ModuleContext {
        globals: HashMap::new(),
        dynamic: true,
        ..Default::default()
    };
    let source = "missing\n";
    let stmts = parse_source(source).expect("parse");
    let root =
        lower_program(&stmts, &dynamic_module, RootOptions::default()).expect("lower dynamic");
    assert!(matches!(
        root.body.stmts.as_slice(),
        [HirStmt::Inst(HirInst { kind: HirInstKind::LoadName(_), line, .. })]
            if *line == Line::new(1)
    ));

    let assign_import = lower_source("function f() {\n  foo = 1\n}\n");
    // `foo` is a local in f because bare assignment makes it function-wide local.
    assert!(matches!(
        insts_in(&assign_import.children[0].body)
            .iter()
            .find(|inst| inst.line == Line::new(2))
            .unwrap()
            .kind,
        HirInstKind::StoreLocal { .. }
    ));

    let source = "foo = 1\n";
    let stmts = parse_source(source).expect("parse");
    let mut imports = HashSet::new();
    imports.insert("foo".to_string());
    let mut import_slots = HashMap::new();
    import_slots.insert("foo".to_string(), 3);
    let module = ModuleContext {
        imports,
        import_slots,
        dynamic: false,
        ..Default::default()
    };
    let root =
        lower_program(&stmts, &module, RootOptions::default()).expect("lower import assign");
    let inst = match &root.body.stmts[0] {
        HirStmt::Inst(inst) => inst,
        _ => panic!("expected import assignment inst"),
    };
    assert_eq!(inst.line, Line::new(1));
    match &inst.kind {
        HirInstKind::AssignPlace {
            place, op: None, ..
        } => {
            assert_eq!(
                place.root,
                SlotRef::Import {
                    slot: ImportSlot(3),
                    name: NameId(0),
                }
            );
            assert!(place.segments.is_empty());
        }
        other => panic!("expected import AssignPlace, got {other:?}"),
    }
}

#[test]
fn explicit_type_test_lowering_emits_test_pattern_descriptor() {
    let function = try_lower_source("x = 1 is int\n").expect("type-test lowering");
    assert!(insts_in(&function.body).iter().any(|inst| matches!(
        inst.kind,
        HirInstKind::TestPattern { .. }
    )));
    assert!(function
        .patterns
        .iter()
        .any(|p| matches!(p, Pattern::TypeTest(TypeTestDesc::Int))));
    let prelude = try_lower_source("x = 1 is Pair<int, string>\n").expect("prelude type-test");
    assert!(prelude.patterns.iter().any(|p| matches!(
        p,
        Pattern::TypeTest(TypeTestDesc::Nominal { root: PatternHeadRoot::Const(_), .. })
    )));
}

#[test]
fn typed_match_patterns_lower_to_type_tests_and_binds() {
    let function = try_lower_source("match 42 { v: int => v }\n").expect("typed pattern lower");
    assert!(function.patterns.iter().any(|p| matches!(
        p,
        Pattern::TypedBind {
            target: ValueTarget::Global(_),
            ty: TypeTestDesc::Int,
        }
    )));
    let nested = try_lower_source(
        "enum E { V { x } }\ne = E.V { x: 42 }\nmatch e { E.V { x: s: int } => s }\n",
    )
    .expect("nested typed pattern lower");
    fn contains_typed_bind(pattern: &Pattern) -> bool {
        match pattern {
            Pattern::TypedBind { ty: TypeTestDesc::Int, .. } => true,
            Pattern::List(items) => items.iter().any(contains_typed_bind),
            Pattern::Variant { fields, .. } => {
                fields.iter().any(|(_, p)| contains_typed_bind(p))
            }
            _ => false,
        }
    }
    assert!(nested.patterns.iter().any(contains_typed_bind));
    let wildcard = try_lower_source("match 42 { _: string => 1 }\n").expect("typed wildcard lower");
    assert!(wildcard
        .patterns
        .iter()
        .any(|p| matches!(p, Pattern::TypeTest(TypeTestDesc::String))));
}


#[test]
fn generic_type_parameter_type_test_lowering_is_rejected() {
    for source in [
        "function f<T>(x: T) -> bool { return x is T }\n",
        "function f<T>(xs: list<T>) -> bool { return xs is list<T> }\n",
        "function f<T>(x: T) -> none { match x { v: T => print(v) } }\n",
    ] {
        let err = try_lower_source(source).expect_err("generic type test must not lower");
        assert!(
            err.message.contains("generic or unknown type"),
            "source {source:?}: {err}"
        );
    }
}


#[test]
fn runtime_type_tests_reject_generic_parameters_inside_structured_types() {
    let cases = [
        "record Box<T> { value: T }\nfunction f<T>(x) { return x is Box<T> }\n",
        "record Maybe<T> { value: T }\nfunction f<T>(x) { return x is Maybe<T>? }\n",
        "function f<T>(x) { return x is list<Maybe<T>> }\n",
        "function f<T>(x) { return x is (a: T) -> none }\n",
        "function f<T>(x) { return match x { v: list<T> => v } }\n",
        "record Box<T> { value: T }\nx = 1\ny = x is Box<T>\n",
        "record T { x }\nfunction outer<T>() { return function(v) { return v is T } }\n",
        "record T { x }\nfunction outer<T>() { function inner(v) { return v is T }\n return inner }\n",
    ];
    for source in cases {
        let err = try_lower_source(source).expect_err("generic runtime type test must be rejected");
        let text = format!("{err:?}");
        assert!(
            text.contains("type-test") || text.contains("generic"),
            "unexpected error for {source:?}: {text}"
        );
    }
}
