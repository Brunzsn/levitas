use super::super::test_support::*;
use super::*;
use crate::hir::HirFunction;
use crate::passes::normalize_function;
use crate::ssa::opt::optimize_function;
use crate::ssa::{InstKind, Terminator, build_function, verify_function};
use crate::{
    BlockId, ConstId, LocalDecl, LocalId, ModuleContext, Operand, RootOptions, SlotRef, ValueClass,
    ValueId,
};
use levitas_core::value::Value;
use levitas_syntax::ast::Stmt;
use levitas_syntax::parse_source;

fn compile_and_optimize(source: &str) -> Vec<CFunction> {
    let stmts: Vec<Stmt> = parse_source(source).expect("parse");
    let mut names: Vec<String> = levitas_analysis::bindings::collect_bindings(&stmts)
        .into_iter()
        .collect();
    names.sort();
    let globals = names
        .into_iter()
        .enumerate()
        .map(|(index, name)| (name, index as u32))
        .collect();
    let module = ModuleContext {
        globals,
        ..Default::default()
    };
    let mut hir = crate::hir::from_ast::lower_program(&stmts, &module, RootOptions::default())
        .expect("AST -> HIR");
    normalize_function(&mut hir);

    fn optimize_tree(hir: &HirFunction, out: &mut Vec<CFunction>) {
        let mut function = build_function(hir)
            .unwrap_or_else(|error| panic!("HIR -> SSA failed for '{}': {error:?}", hir.name));
        assert_eq!(
            verify_function(&function),
            Ok(()),
            "built function '{}' must verify",
            hir.name
        );
        optimize_function(&mut function)
            .unwrap_or_else(|error| panic!("optimize failed for '{}': {error}", hir.name));
        assert_eq!(
            verify_function(&function),
            Ok(()),
            "optimized function '{}' must verify",
            hir.name
        );
        out.push(function);
        for child in &hir.children {
            optimize_tree(child, out);
        }
    }

    let mut out = Vec::new();
    optimize_tree(&hir, &mut out);
    out
}

fn assert_returns_number(function: &CFunction, expected: i64) {
    let Terminator::Return(Some(Operand::Const(id))) = function.blocks[0].term else {
        panic!(
            "expected '{}' to return a constant, got {:?}",
            function.name, function.blocks[0].term
        );
    };
    assert_eq!(function.constants[id.index()], Value::int(expected));
}

#[test]
fn forwarding_scalar_loads_resolves_chained_replacements() {
    // Regression test for issue #233: the dataflow state records raw store
    // operands, so forwarding a load through a local that stored another
    // forwarded load must resolve the replacement chain instead of leaving a
    // use pointing at the deleted load.
    let functions = compile_and_optimize(
        "function _f(c) {\n  y = 5\n  if c { y = 5 }\n  x = y\n  x = y\n  if c {}\n  return x\n}\n",
    );
    let f = functions
        .iter()
        .find(|function| function.name == "_f")
        .expect("_f function");
    assert_returns_number(f, 5);
}

#[test]
fn promote_local_resolves_stored_load_chain() {
    // A local stored from its own load must either promote through the
    // already-resolved value or leave the load intact; it may never leave a
    // use pointing at a removed load.
    let functions = compile_and_optimize("function _g() {\n  x = 1\n  x = x\n  return x\n}\n");
    let g = functions
        .iter()
        .find(|function| function.name == "_g")
        .expect("_g function");
    assert_returns_number(g, 1);
}

#[test]
fn forward_pass_resolves_in_state_chain_to_constant() {
    // Direct pass test: block 1 consumes the raw in-state operand recorded
    // from the load forwarded in block 0.
    let mut f = test_function(vec![Value::int(5)]);
    f.locals = vec![
        LocalDecl { name: "y".into() },
        LocalDecl { name: "x".into() },
    ];
    f.annotate_value(ValueId(0), ValueClass::Scalar);
    f.annotate_value(ValueId(1), ValueClass::Scalar);
    f.blocks = vec![
        test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Const(ConstId(0)),
                    },
                    vec![],
                    1,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(0)],
                    2,
                ),
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(1)),
                        value: Operand::Value(ValueId(0)),
                    },
                    vec![],
                    3,
                ),
            ],
            Terminator::Jump(BlockId(1), vec![]),
        ),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::LoadSlot(SlotRef::Local(LocalId(1))),
                vec![ValueId(1)],
                4,
            )],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        ),
    ];
    verify_ok(&f);
    let stats = forward_scalar_local_loads(&mut f, &[true, true]);
    verify_ok(&f);
    assert!(
        !f.blocks[1]
            .insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::LoadSlot(SlotRef::Local(_))))
    );
    assert_eq!(
        f.blocks[1].term,
        Terminator::Return(Some(Operand::Const(ConstId(0))))
    );
    assert_eq!(stats.loads, 2);
}

#[test]
fn forward_pass_canonicalizes_replacements_discovered_out_of_order() {
    // The consumer block is index 0 while the entry block is index 1, so the
    // replacement for the load consumed in block 0 is only discovered after
    // block 0 was rewritten. The final replacement map must still collapse
    // the chain instead of leaving the use pointing at the removed load.
    let mut f = test_function(vec![Value::int(5)]);
    f.entry = BlockId(1);
    f.locals = vec![
        LocalDecl { name: "y".into() },
        LocalDecl { name: "x".into() },
    ];
    f.annotate_value(ValueId(0), ValueClass::Scalar);
    f.annotate_value(ValueId(1), ValueClass::Scalar);
    f.blocks = vec![
        test_block(
            vec![],
            vec![test_inst(
                InstKind::LoadSlot(SlotRef::Local(LocalId(1))),
                vec![ValueId(1)],
                3,
            )],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        ),
        test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Const(ConstId(0)),
                    },
                    vec![],
                    1,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(0)],
                    2,
                ),
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(1)),
                        value: Operand::Value(ValueId(0)),
                    },
                    vec![],
                    2,
                ),
            ],
            Terminator::Jump(BlockId(0), vec![]),
        ),
    ];
    verify_ok(&f);
    let stats = forward_scalar_local_loads(&mut f, &[true, true]);
    verify_ok(&f);
    assert_eq!(
        f.blocks[0].term,
        Terminator::Return(Some(Operand::Const(ConstId(0))))
    );
    assert_eq!(stats.loads, 2);
}

#[test]
fn scalar_clone_removal_resolves_chained_clone_replacements() {
    let mut f = test_function(vec![Value::int(1)]);
    f.locals = vec![LocalDecl { name: "x".into() }];
    for value in 0..4 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![test_block(
        vec![],
        vec![
            test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1),
            test_inst(
                InstKind::Clone(Operand::Value(ValueId(0))),
                vec![ValueId(1)],
                2,
            ),
            test_inst(
                InstKind::Clone(Operand::Value(ValueId(1))),
                vec![ValueId(2)],
                3,
            ),
            test_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(LocalId(0)),
                    value: Operand::Const(ConstId(0)),
                },
                vec![],
                4,
            ),
            test_inst(
                InstKind::Truthy(Operand::Value(ValueId(2))),
                vec![ValueId(3)],
                5,
            ),
        ],
        Terminator::Return(Some(Operand::Value(ValueId(3)))),
    )];
    verify_ok(&f);
    let stats = optimize_scalars(&mut f);
    verify_ok(&f);
    assert_eq!(stats.clones_eliminated, 2);
    assert!(
        !f.blocks[0]
            .insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::Clone(_)))
    );
    assert!(
        f.blocks[0]
            .insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::Truthy(Operand::Value(ValueId(0)))))
    );
}

#[test]
fn canonical_replacements_flattens_long_transitive_chains() {
    let mut replacements = HashMap::new();
    for value in 0..100u32 {
        let target = if value == 99 {
            Operand::Const(ConstId(0))
        } else {
            Operand::Value(ValueId(value + 1))
        };
        replacements.insert(ValueId(value), target);
    }
    let canonical = canonical_replacements(&replacements);
    for value in 0..100u32 {
        assert_eq!(
            canonical.get(&ValueId(value)),
            Some(&Operand::Const(ConstId(0)))
        );
    }
}

#[test]
fn pruning_removes_error_bridge_orphaned_by_removed_load() {
    let mut function = test_function(vec![Value::int(1)]);
    function.locals = vec![LocalDecl { name: "x".into() }];
    function.annotate_value(ValueId(0), ValueClass::Scalar);
    function.annotate_value(ValueId(1), ValueClass::Scalar);
    function.annotate_value(ValueId(2), ValueClass::Scalar);
    function.annotate_value(ValueId(3), ValueClass::Scalar);
    let mut duplicate_load = test_inst(
        InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
        vec![ValueId(2)],
        2,
    );
    duplicate_load.error_edge = Some(BlockId(1));
    function.blocks = vec![
        test_block(
            Vec::new(),
            vec![
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Const(ConstId(0)),
                    },
                    Vec::new(),
                    1,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(1)],
                    2,
                ),
                duplicate_load,
            ],
            Terminator::Return(None),
        ),
        test_block(vec![ValueId(3)], Vec::new(), Terminator::Return(None)),
    ];
    let stats = optimize_scalars(&mut function);
    assert!(stats.loads_eliminated >= 1);
    assert_eq!(
        function.blocks.len(),
        1,
        "orphaned error bridge should be pruned"
    );
    verify_ok(&function);
}

#[test]
fn issue_232_self_assignment_repro_returns_value() {
    // Exact issue #232 repro: `x = x` stores a LoadSlot result back into the
    // local. Promotion must resolve the chain and preserve the return value
    // without leaving a dangling value reference.
    let functions = compile_and_optimize("function _f() {\n  x = 5\n  x = x\n  return x\n}\n");
    let f = functions
        .iter()
        .find(|function| function.name == "_f")
        .expect("_f function");
    assert_returns_number(f, 5);
    assert!(f.blocks.iter().all(|block| block
        .insts
        .iter()
        .all(|inst| !matches!(
            inst.kind,
            InstKind::LoadSlot(SlotRef::Local(_))
                | InstKind::StoreSlot {
                    slot: SlotRef::Local(_),
                    ..
                }
        ))));
}

#[test]
fn promotes_hidden_local_edge_args_with_resolved_values() {
    // The local is a compiler-hidden temporary so promotion across a
    // multi-predecessor join emits a block parameter and edge arguments. The
    // then-block stores a LoadSlot result of the same local (`x = x`), so the
    // raw end-value is a load result that promotion deletes; edge arguments must
    // be resolved through replacements before they are pushed.
    let mut f = test_function(vec![Value::Bool(true), Value::int(1), Value::int(2)]);
    f.entry = BlockId(0);
    f.locals = vec![LocalDecl {
        name: "<temp>".into(),
    }];
    for value in 0..3 {
        f.annotate_value(ValueId(value), ValueClass::Scalar);
    }
    f.blocks = vec![
        test_block(
            vec![],
            vec![test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1)],
            Terminator::Branch {
                cond: Operand::Value(ValueId(0)),
                then_target: (BlockId(1), vec![]),
                else_target: (BlockId(2), vec![]),
            },
        ),
        test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Const(ConstId(1)),
                    },
                    vec![],
                    2,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(1)],
                    3,
                ),
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Value(ValueId(1)),
                    },
                    vec![],
                    4,
                ),
            ],
            Terminator::Jump(BlockId(3), vec![]),
        ),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(LocalId(0)),
                    value: Operand::Const(ConstId(2)),
                },
                vec![],
                5,
            )],
            Terminator::Jump(BlockId(3), vec![]),
        ),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                vec![ValueId(2)],
                6,
            )],
            Terminator::Return(Some(Operand::Value(ValueId(2)))),
        ),
    ];
    verify_ok(&f);

    let stats = optimize_scalars(&mut f);
    verify_ok(&f);
    assert_eq!(stats.locals_promoted, 1);
    assert_eq!(stats.block_params_added, 1);
    assert_eq!(
        f.blocks[1].term,
        Terminator::Jump(BlockId(3), vec![Operand::Const(ConstId(1))])
    );
    assert_eq!(
        f.blocks[2].term,
        Terminator::Jump(BlockId(3), vec![Operand::Const(ConstId(2))])
    );
}

#[test]
fn single_store_self_load_is_not_promoted() {
    // Defensive guard for the single-store path: a store whose value is itself
    // a LoadSlot result of the same local must not produce a self replacement
    // (which would leave the load result dangling once the load is deleted).
    let mut f = test_function(vec![]);
    f.entry = BlockId(0);
    f.locals = vec![LocalDecl { name: "x".into() }];
    f.annotate_value(ValueId(0), ValueClass::Scalar);
    f.blocks = vec![
        test_block(vec![], vec![], Terminator::Jump(BlockId(1), vec![])),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::StoreSlot {
                    slot: SlotRef::Local(LocalId(0)),
                    value: Operand::Value(ValueId(0)),
                },
                vec![],
                1,
            )],
            Terminator::Jump(BlockId(2), vec![]),
        ),
        test_block(
            vec![],
            vec![test_inst(
                InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                vec![ValueId(0)],
                2,
            )],
            Terminator::Jump(BlockId(1), vec![]),
        ),
    ];
    assert!(
        promote_local(&mut f, LocalId(0)).is_none(),
        "single-store self-load must not be promoted"
    );
}
