//! HIR constant folding/evaluation pass (IR.md §HIR normalization).
//!
//! Recursively evaluates pure literal/scalar/container expressions using the
//! shared `levitas_core` value/operator semantics:
//!
//! - literal `Const` values (scalar, bytes, string) and nested `List`/`Map`
//!   containers;
//! - pure `Unary`, `Binary`, `Truthy`, `Index`, and `Slice` operations whose
//!   operands are compile-time literal values.
//!
//! Folding is applied only when runtime evaluation would succeed with the same
//! value and no observable diagnostic. `Map` construction uses
//! `levitas_core::value::Value::map` (duplicate equal keys keep the first key
//! and last value, NaN keys are rejected), binary/unary operations use
//! `levitas_core::ops::{apply_binary, apply_unary}` (exact number/equality
//! rules), and indexing/slicing use `index_value`/`index_slice`. Any operation
//! that could error stays in the HIR as its original instruction with its
//! original line, so runtime error kind/message/line are untouched.
//!
//! The pass replaces only the instruction kind with `Const` while preserving
//! the instruction's result ids, source line, and ownership annotations.
//! Constant/cleanup/name/pattern tables are never shrunk or rewritten; folded
//! values are appended to the function constant table.

use super::super::hir::{HirFunction, HirInst, HirInstKind, HirStmt, Region};
use super::super::{ConstId, Operand, ValueId};
use levitas_core::ops::{apply_binary, apply_unary, index_slice, index_value, BinaryOp, UnaryOp};
use levitas_core::value::Value;
use levitas_stdlib::{call_builtin_id_pure_borrowed, BuiltinId};
use std::collections::HashMap;

/// Summary of one constant-folding run over a function tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FoldStats {
    /// Number of HIR instructions replaced with `Const`.
    pub folded_insts: usize,
    /// Number of `HirFunction` nodes visited (including children).
    pub functions: usize,
}

/// Fold pure literal/scalar/container expressions throughout `function` and
/// its nested child functions.
pub fn fold_function(function: &mut HirFunction) -> FoldStats {
    let mut stats = FoldStats::default();
    fold_function_inner(function, &mut stats);
    stats
}

fn fold_function_inner(function: &mut HirFunction, stats: &mut FoldStats) {
    stats.functions += 1;
    {
        let constants = &mut function.constants;
        for param_index in 0..function.params.len() {
            if let Some(default) = function.params[param_index].default.as_mut() {
                let mut known = HashMap::new();
                fold_region(&mut default.region, constants, &mut known, stats);
            }
        }
        let mut known = HashMap::new();
        let body = &mut function.body;
        fold_region(body, constants, &mut known, stats);
    }
    for child in &mut function.children {
        fold_function_inner(child, stats);
    }
}

fn fold_region(
    region: &mut Region,
    constants: &mut Vec<Value>,
    known: &mut HashMap<ValueId, Value>,
    stats: &mut FoldStats,
) {
    for stmt in &mut region.stmts {
        match stmt {
            HirStmt::Inst(inst) => fold_inst(inst, constants, known, stats),
            HirStmt::Bind { value_insts, .. } => {
                for inst in value_insts {
                    fold_inst(inst, constants, known, stats);
                }
            }
            HirStmt::If {
                then_region,
                else_region,
                ..
            } => {
                let mut then_known = known.clone();
                fold_region(then_region, constants, &mut then_known, stats);
                let mut else_known = known.clone();
                fold_region(else_region, constants, &mut else_known, stats);
            }
            HirStmt::While { body, .. } => {
                let mut body_known = known.clone();
                fold_region(body, constants, &mut body_known, stats);
            }
            HirStmt::For { body, .. } => {
                let mut body_known = known.clone();
                fold_region(body, constants, &mut body_known, stats);
            }
            HirStmt::ForRange { body, .. } => {
                let mut body_known = known.clone();
                fold_region(body, constants, &mut body_known, stats);
            }
            HirStmt::ForEnumerate { body, .. } => {
                let mut body_known = known.clone();
                fold_region(body, constants, &mut body_known, stats);
            }
            HirStmt::Match { arms, .. } => {
                for arm in arms {
                    if let Some(guard) = &mut arm.guard {
                        let mut guard_known = known.clone();
                        fold_region(&mut guard.region, constants, &mut guard_known, stats);
                    }
                    let mut arm_known = known.clone();
                    fold_region(&mut arm.body, constants, &mut arm_known, stats);
                }
            }
            HirStmt::Try {
                try_region,
                catch_region,
                finally_region,
                ..
            } => {
                {
                    let mut region_known = known.clone();
                    fold_region(try_region, constants, &mut region_known, stats);
                }
                if let Some(catch_region) = catch_region {
                    let mut region_known = known.clone();
                    fold_region(catch_region, constants, &mut region_known, stats);
                }
                if let Some(finally_region) = finally_region {
                    let mut region_known = known.clone();
                    fold_region(finally_region, constants, &mut region_known, stats);
                }
            }
            HirStmt::InlineRegion { body, .. } => {
                let mut body_known = known.clone();
                fold_region(body, constants, &mut body_known, stats);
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

fn fold_inst(
    inst: &mut HirInst,
    constants: &mut Vec<Value>,
    known: &mut HashMap<ValueId, Value>,
    stats: &mut FoldStats,
) {
    if let HirInstKind::Const(id) = &inst.kind {
        if inst.results.len() == 1 {
            if let Some(value) = constants.get(id.index()) {
                if is_foldable_literal(value) {
                    known.insert(inst.results[0], value.clone());
                }
            }
        }
        return;
    }

    if inst.kind.result_count() != 1 || inst.results.len() != 1 {
        return;
    }

    let line = inst.line.get() as usize;
    let folded = match &inst.kind {
        HirInstKind::List(items) => {
            let mut values = Vec::with_capacity(items.len());
            let mut all = true;
            for item in items {
                if let Some(value) = resolve_operand(item, constants, known) {
                    values.push(value);
                } else {
                    all = false;
                    break;
                }
            }
            all.then(|| Value::list(values))
        }
        HirInstKind::Map(pairs) => {
            let mut values = Vec::with_capacity(pairs.len());
            let mut all = true;
            for (key, value) in pairs {
                match (
                    resolve_operand(key, constants, known),
                    resolve_operand(value, constants, known),
                ) {
                    (Some(key), Some(value)) => values.push((key, value)),
                    _ => {
                        all = false;
                        break;
                    }
                }
            }
            if all {
                // Rejected maps (NaN-containing keys) stay as runtime Map
                // operations so their error kind/message/line are unchanged.
                Value::map(values).ok().filter(is_foldable_literal)
            } else {
                None
            }
        }
        HirInstKind::Unary { op, value } => {
            if matches!(op, UnaryOp::Await) {
                None
            } else {
                resolve_operand(value, constants, known)
                    .and_then(|value| apply_unary(*op, &value, line).ok())
                    .filter(is_foldable_literal)
            }
        }
        HirInstKind::Binary { op, lhs, rhs } => {
            let left = resolve_operand(lhs, constants, known);
            let right = resolve_operand(rhs, constants, known);
            match (left, right) {
                (Some(left), Some(right)) => match op {
                    BinaryOp::And => {
                        Some(Value::Bool(if left.truthy() { right.truthy() } else { false }))
                    }
                    BinaryOp::Or => {
                        Some(Value::Bool(if left.truthy() { true } else { right.truthy() }))
                    }
                    op => apply_binary(*op, &left, &right, line)
                        .ok()
                        .filter(is_foldable_literal),
                },
                _ => None,
            }
        }
        HirInstKind::Truthy(value) => {
            resolve_operand(value, constants, known).map(|value| Value::Bool(value.truthy()))
        }
        HirInstKind::Call { callee, args, kwargs } => {
            fold_builtin_call(callee, args, kwargs, constants, known, line)
        }
        HirInstKind::Index { base, key } => {
            let base_value = resolve_operand(base, constants, known);
            let key_value = resolve_operand(key, constants, known);
            match (base_value, key_value) {
                (Some(base), Some(key)) => index_value(&base, &key, line)
                    .ok()
                    .filter(is_foldable_literal),
                _ => None,
            }
        }
        HirInstKind::Slice { base, bounds } => {
            match (
                resolve_operand(base, constants, known),
                resolve_optional_operand(&bounds.start, constants, known),
                resolve_optional_operand(&bounds.stop, constants, known),
                resolve_optional_operand(&bounds.step, constants, known),
            ) {
                (Some(base), Some(start), Some(stop), Some(step)) => index_slice(
                    &base,
                    start.as_ref(),
                    stop.as_ref(),
                    step.as_ref(),
                    line,
                )
                .ok()
                .filter(is_foldable_literal),
                _ => None,
            }
        }
        _ => None,
    };

    let Some(value) = folded else {
        return;
    };

    let id = ConstId(constants.len() as u32);
    constants.push(value.clone());
    inst.kind = HirInstKind::Const(id);
    known.insert(inst.results[0], value);
    stats.folded_insts += 1;
}

fn fold_builtin_call(
    callee: &Operand,
    args: &[Operand],
    kwargs: &[(crate::NameId, Operand)],
    constants: &[Value],
    known: &HashMap<ValueId, Value>,
    line: usize,
) -> Option<Value> {
    if !kwargs.is_empty() {
        return None;
    }
    let callee_value = match callee {
        Operand::Const(id) => constants.get(id.index())?,
        _ => return None,
    };
    let name = match callee_value {
        Value::BuiltinRef(name) => *name,
        Value::Builtin(name) => name.as_str(),
        _ => return None,
    };
    let id = BuiltinId::from_name(name)?;
    if !id.is_foldable() {
        return None;
    }
    let mut values = Vec::with_capacity(args.len());
    for arg in args {
        values.push(resolve_operand(arg, constants, known)?);
    }
    let refs: Vec<&Value> = values.iter().collect();
    call_builtin_id_pure_borrowed(id, &refs, line)
        .ok()
        .filter(is_foldable_literal)
}

fn resolve_optional_operand(
    operand: &Option<Operand>,
    constants: &[Value],
    known: &HashMap<ValueId, Value>,
) -> Option<Option<Value>> {
    match operand {
        None => Some(None),
        Some(operand) => resolve_operand(operand, constants, known).map(Some),
    }
}

fn resolve_operand(
    operand: &Operand,
    constants: &[Value],
    known: &HashMap<ValueId, Value>,
) -> Option<Value> {
    let value = match operand {
        Operand::Const(id) => constants.get(id.index())?,
        Operand::Value(id) => known.get(id)?,
    };
    is_foldable_literal(value).then(|| value.clone())
}

/// Values that originate from pure literals/scalars/containers and can be
/// duplicated into the constant table without changing any non-literal
/// identity, handle, or resource semantics.
fn is_foldable_literal(value: &Value) -> bool {
    match value {
        Value::Number(_) | Value::Bool(_) | Value::None | Value::Str(_) | Value::Bytes(_) => true,
        Value::List(items) => items.iter().all(is_foldable_literal),
        Value::Map(map) => map
            .pairs()
            .iter()
            .all(|(key, value)| is_foldable_literal(key) && is_foldable_literal(value)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::hir::BindTarget;
    use super::super::super::Effects;
    use super::*;
    use crate::hir::HirStmt::Inst;
    use crate::{Line, SliceBounds, ValueClass, ValueTarget, LocalId};
    use levitas_core::number::Number;
    use levitas_core::value::Value;

    fn inst(kind: HirInstKind, result: u32, line: u32) -> HirStmt {
        HirStmt::Inst(HirInst::new(kind, vec![ValueId(result)], Line::new(line)))
    }

    fn function_with(constants: Vec<Value>, stmts: Vec<HirStmt>) -> HirFunction {
        let mut function = HirFunction::new("test");
        function.constants = constants;
        function.body = Region::new(stmts);
        function
    }

    fn folded_value(function: &HirFunction, stmt_idx: usize) -> Value {
        let Inst(inst) = &function.body.stmts[stmt_idx] else {
            panic!("expected Inst at {stmt_idx}");
        };
        let HirInstKind::Const(id) = inst.kind else {
            panic!("expected folded Const, got {:?}", inst.kind);
        };
        function.constants[id.index()].clone()
    }

    fn folded_bool(function: &HirFunction, stmt_idx: usize) -> bool {
        match folded_value(function, stmt_idx) {
            Value::Bool(value) => value,
            other => panic!("expected bool, got {other:?}"),
        }
    }

    #[test]
    fn folds_recursive_scalars_lists_and_maps_with_lines_preserved() {
        let mut function = function_with(
            vec![
                Value::int(1),
                Value::int(2),
                Value::int(10),
                Value::int(20),
                Value::float(1.0),
            ],
            vec![
                inst(HirInstKind::Const(ConstId(0)), 0, 1),
                inst(HirInstKind::Const(ConstId(1)), 1, 1),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Value(ValueId(0)),
                        rhs: Operand::Value(ValueId(1)),
                    },
                    2,
                    9,
                ),
                inst(
                    HirInstKind::List(vec![
                        Operand::Value(ValueId(2)),
                        Operand::Const(ConstId(0)),
                    ]),
                    3,
                    12,
                ),
                inst(
                    HirInstKind::Map(vec![
                        (Operand::Const(ConstId(0)), Operand::Const(ConstId(2))),
                        // Split numeric keys: int 1 and float 1.0 are distinct
                        // keys and both entries are retained.
                        (Operand::Const(ConstId(4)), Operand::Const(ConstId(3))),
                    ]),
                    4,
                    14,
                ),
            ],
        );
        function.annotate_value(ValueId(2), ValueClass::Scalar);
        function.annotate_value(ValueId(3), ValueClass::Owned);
        function.annotate_value(ValueId(4), ValueClass::Owned);
        function.cleanups.push(crate::CleanupPoint {
            line: Line::new(14),
            base: 0,
            end: 4,
        });
        let cleanup_before = function.cleanups.clone();

        let stats = fold_function(&mut function);
        assert_eq!(stats.folded_insts, 3);
        assert_eq!(stats.functions, 1);

        let Inst(add_inst) = &function.body.stmts[2] else {
            panic!("expected Inst");
        };
        assert!(matches!(add_inst.kind, HirInstKind::Const(_)));
        assert_eq!(add_inst.results, vec![ValueId(2)]);
        assert_eq!(add_inst.line, Line::new(9));
        assert_eq!(folded_value(&function, 2), Value::int(3));

        let Inst(list_inst) = &function.body.stmts[3] else {
            panic!("expected Inst");
        };
        assert!(matches!(list_inst.kind, HirInstKind::Const(_)));
        assert_eq!(list_inst.line, Line::new(12));
        assert_eq!(
            folded_value(&function, 3),
            Value::list(vec![Value::int(3), Value::int(1)])
        );

        let Inst(map_inst) = &function.body.stmts[4] else {
            panic!("expected Inst");
        };
        assert!(matches!(map_inst.kind, HirInstKind::Const(_)));
        assert_eq!(map_inst.line, Line::new(14));
        let Value::Map(map) = folded_value(&function, 4) else {
            panic!("expected map constant");
        };
        let pairs = map.pairs();
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0].0, Value::Number(Number::Int(1)));
        assert_eq!(pairs[0].1, Value::int(10));
        assert_eq!(pairs[1].0, Value::Number(Number::Float(1.0)));
        assert_eq!(pairs[1].1, Value::int(20));

        // Ownership annotations and cleanup table are preserved verbatim.
        assert_eq!(function.value_class(ValueId(2)), Some(ValueClass::Scalar));
        assert_eq!(function.value_class(ValueId(3)), Some(ValueClass::Owned));
        assert_eq!(function.value_class(ValueId(4)), Some(ValueClass::Owned));
        assert_eq!(function.cleanups, cleanup_before);

        // Untouched original const instruction at line 1 is not rewritten.
        let Inst(orig_const) = &function.body.stmts[0] else {
            panic!("expected Inst");
        };
        assert_eq!(orig_const.kind, HirInstKind::Const(ConstId(0)));
        assert_eq!(orig_const.line, Line::new(1));
    }

    #[test]
    fn preserves_error_operations_and_original_lines() {
        let mut function = function_with(
            vec![
                Value::int(1),
                Value::int(0),
                Value::int(i64::MAX),
                Value::float(f64::NAN),
            ],
            vec![
                // 1 / 0 -> zero_division runtime error stays.
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Div,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    0,
                    21,
                ),
                // i64::MAX + 1 -> integer overflow stays.
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Const(ConstId(2)),
                        rhs: Operand::Const(ConstId(0)),
                    },
                    1,
                    22,
                ),
                // NaN map key rejected by Value::map stays runtime Map.
                inst(
                    HirInstKind::Map(vec![(
                        Operand::Const(ConstId(3)),
                        Operand::Const(ConstId(0)),
                    )]),
                    2,
                    23,
                ),
                // List containing an unfolded map result stays runtime.
                inst(HirInstKind::List(vec![Operand::Value(ValueId(2))]), 3, 24),
                // Out-of-bounds index and zero-step slice stay runtime.
                inst(
                    HirInstKind::Index {
                        base: Operand::Const(ConstId(0)),
                        key: Operand::Const(ConstId(0)),
                    },
                    4,
                    25,
                ),
                inst(
                    HirInstKind::Slice {
                        base: Operand::Const(ConstId(0)),
                        bounds: SliceBounds {
                            start: None,
                            stop: None,
                            step: Some(Operand::Const(ConstId(1))),
                        },
                    },
                    5,
                    26,
                ),
                // Await is a suspension, never a foldable unary operation.
                inst(
                    HirInstKind::Unary {
                        op: UnaryOp::Await,
                        value: Operand::Const(ConstId(0)),
                    },
                    6,
                    27,
                ),
            ],
        );
        let before_constants = function.constants.len();
        let stats = fold_function(&mut function);
        assert_eq!(stats.folded_insts, 0);
        assert_eq!(function.constants.len(), before_constants);
        for (stmt_idx, line) in [(0, 21), (1, 22), (2, 23), (3, 24), (4, 25), (5, 26), (6, 27)] {
            let Inst(inst) = &function.body.stmts[stmt_idx] else {
                panic!("expected Inst");
            };
            assert!(!matches!(inst.kind, HirInstKind::Const(_)));
            assert_eq!(inst.line, Line::new(line));
            if stmt_idx == 3 {
                // The list itself is infallible but cannot fold while its
                // operand (the failed Map) is not a constant value.
                assert_eq!(inst.effects(), Effects::ALLOCATES);
            } else {
                assert!(inst.effects().can_error());
            }
        }
        let Inst(map_inst) = &function.body.stmts[2] else {
            panic!("expected Inst");
        };
        assert!(matches!(map_inst.kind, HirInstKind::Map(_)));
        let Inst(index_inst) = &function.body.stmts[4] else {
            panic!("expected Inst");
        };
        assert!(matches!(index_inst.kind, HirInstKind::Index { .. }));
        let Inst(slice_inst) = &function.body.stmts[5] else {
            panic!("expected Inst");
        };
        assert!(matches!(slice_inst.kind, HirInstKind::Slice { .. }));
    }

    #[test]
    fn exact_number_equality_membership_and_truthiness_are_folded() {
        let huge = 9_007_199_254_740_993i64;
        let other_float = 9_007_199_254_740_992.0f64;
        let mut function = function_with(
            vec![
                Value::int(1),
                Value::float(1.0),
                Value::float(f64::NAN),
                Value::float(-0.0),
                Value::float(0.0),
                Value::int(huge),
                Value::float(other_float),
                Value::None,
                Value::list(vec![Value::int(1), Value::int(2)]),
                Value::map(vec![(Value::int(1), Value::int(2))]).unwrap(),
            ],
            vec![
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    0,
                    1,
                ),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Operand::Const(ConstId(5)),
                        rhs: Operand::Const(ConstId(6)),
                    },
                    1,
                    2,
                ),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Operand::Const(ConstId(2)),
                        rhs: Operand::Const(ConstId(2)),
                    },
                    2,
                    3,
                ),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::NotEq,
                        lhs: Operand::Const(ConstId(2)),
                        rhs: Operand::Const(ConstId(2)),
                    },
                    3,
                    4,
                ),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Eq,
                        lhs: Operand::Const(ConstId(3)),
                        rhs: Operand::Const(ConstId(4)),
                    },
                    4,
                    5,
                ),
                inst(HirInstKind::Truthy(Operand::Const(ConstId(7))), 5, 6),
                inst(HirInstKind::Truthy(Operand::Const(ConstId(8))), 6, 7),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::In,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(8)),
                    },
                    7,
                    8,
                ),
                // NaN map membership is a runtime error, so must not fold.
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::In,
                        lhs: Operand::Const(ConstId(2)),
                        rhs: Operand::Const(ConstId(9)),
                    },
                    8,
                    9,
                ),
            ],
        );
        let stats = fold_function(&mut function);
        assert_eq!(stats.folded_insts, 8);

        assert!(!folded_bool(&function, 0)); // 1 == 1.0 is false (split types)
        assert!(!folded_bool(&function, 1)); // huge int != rounded float
        assert!(!folded_bool(&function, 2)); // NaN == NaN is false
        assert!(folded_bool(&function, 3)); // NaN != NaN is true
        assert!(folded_bool(&function, 4)); // -0.0 == 0.0 is true
        assert!(!folded_bool(&function, 5)); // none is falsy
        assert!(folded_bool(&function, 6)); // even [] is truthy
        assert!(folded_bool(&function, 7)); // 1 in [1,2]
        let Inst(inst) = &function.body.stmts[8] else {
            panic!("expected Inst");
        };
        assert!(matches!(
            inst.kind,
            HirInstKind::Binary {
                op: BinaryOp::In,
                ..
            }
        ));
        assert_eq!(inst.line, Line::new(9));
    }

    #[test]
    fn folds_unary_index_and_slice_but_leaves_index_errors() {
        let mut function = function_with(
            vec![
                Value::int(5),
                Value::int(0),
                Value::str("aé"),
                Value::int(1),
                Value::list(vec![Value::int(10), Value::int(20)]),
                Value::None,
                Value::int(0),
            ],
            vec![
                inst(
                    HirInstKind::Unary {
                        op: UnaryOp::Neg,
                        value: Operand::Const(ConstId(0)),
                    },
                    0,
                    2,
                ),
                inst(
                    HirInstKind::Unary {
                        op: UnaryOp::Not,
                        value: Operand::Const(ConstId(5)),
                    },
                    1,
                    3,
                ),
                inst(
                    HirInstKind::Unary {
                        op: UnaryOp::BitNot,
                        value: Operand::Const(ConstId(1)),
                    },
                    2,
                    4,
                ),
                inst(
                    HirInstKind::Index {
                        base: Operand::Const(ConstId(2)),
                        key: Operand::Const(ConstId(3)),
                    },
                    3,
                    5,
                ),
                inst(
                    HirInstKind::Index {
                        base: Operand::Const(ConstId(4)),
                        key: Operand::Const(ConstId(6)),
                    },
                    4,
                    6,
                ),
                inst(
                    HirInstKind::Slice {
                        base: Operand::Const(ConstId(4)),
                        bounds: SliceBounds {
                            start: Some(Operand::Const(ConstId(3))),
                            stop: None,
                            step: None,
                        },
                    },
                    5,
                    7,
                ),
                // Out-of-bounds stays a runtime Index with its line.
                inst(
                    HirInstKind::Index {
                        base: Operand::Const(ConstId(4)),
                        key: Operand::Const(ConstId(0)),
                    },
                    6,
                    8,
                ),
            ],
        );
        let stats = fold_function(&mut function);
        assert_eq!(stats.folded_insts, 6);

        assert_eq!(folded_value(&function, 0), Value::int(-5));
        assert_eq!(folded_value(&function, 1), Value::Bool(true));
        assert_eq!(folded_value(&function, 2), Value::int(-1));
        assert_eq!(folded_value(&function, 3), Value::str("é"));
        assert_eq!(folded_value(&function, 4), Value::int(10));
        assert_eq!(
            folded_value(&function, 5),
            Value::list(vec![Value::int(20)])
        );
        let Inst(inst) = &function.body.stmts[6] else {
            panic!("expected Inst");
        };
        assert!(matches!(inst.kind, HirInstKind::Index { .. }));
        assert_eq!(inst.line, Line::new(8));
        assert_eq!(inst.effects(), Effects::CAN_ERROR);
    }

    #[test]
    fn folds_nested_children_and_branch_local_constants_without_leaking() {
        let mut function = function_with(
            vec![Value::int(1)],
            vec![HirStmt::If { line: Line::INTERNAL,
                cond: Operand::Const(ConstId(0)),
                then_region: Region::new(vec![
                    inst(HirInstKind::Const(ConstId(0)), 0, 4),
                    inst(
                        HirInstKind::Unary {
                            op: UnaryOp::Neg,
                            value: Operand::Value(ValueId(0)),
                        },
                        1,
                        5,
                    ),
                ]),
                else_region: Region::default(),
            }],
        );
        let mut child = HirFunction::new("child");
        child.constants = vec![Value::int(2), Value::int(3)];
        child.body = Region::new(vec![inst(
            HirInstKind::Binary {
                op: BinaryOp::Mul,
                lhs: Operand::Const(ConstId(0)),
                rhs: Operand::Const(ConstId(1)),
            },
            0,
            8,
        )]);
        function.children.push(child);

        let stats = fold_function(&mut function);
        assert_eq!(stats.folded_insts, 2);
        assert_eq!(stats.functions, 2);
        let HirStmt::If { then_region, .. } = &function.body.stmts[0] else {
            panic!("expected If");
        };
        let Inst(inst) = &then_region.stmts[1] else {
            panic!("expected Inst");
        };
        assert!(matches!(inst.kind, HirInstKind::Const(_)));
        assert_eq!(inst.line, Line::new(5));
        let Inst(child_inst) = &function.children[0].body.stmts[0] else {
            panic!("expected Inst");
        };
        let HirInstKind::Const(id) = child_inst.kind else {
            panic!("expected folded child Const");
        };
        assert_eq!(function.children[0].constants[id.index()], Value::int(6));
    }

    #[test]
    fn binds_and_control_regions_are_visited_and_and_or_fold() {
        let mut function = function_with(
            vec![Value::Bool(false), Value::Bool(true), Value::int(2)],
            vec![
                HirStmt::Bind { line: Line::INTERNAL,
                    target: BindTarget::Slot(ValueTarget::Local(LocalId(0))),
                    value_insts: vec![HirInst::new(
                        HirInstKind::Unary {
                            op: UnaryOp::Neg,
                            value: Operand::Const(ConstId(2)),
                        },
                        vec![ValueId(0)],
                        Line::new(11),
                    )],
                },
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::And,
                        lhs: Operand::Const(ConstId(1)),
                        rhs: Operand::Value(ValueId(0)),
                    },
                    1,
                    12,
                ),
                inst(
                    HirInstKind::Binary {
                        op: BinaryOp::Or,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    2,
                    13,
                ),
            ],
        );
        assert_eq!(fold_function(&mut function).folded_insts, 3);
        let HirStmt::Bind { value_insts, .. } = &function.body.stmts[0] else {
            panic!("expected Bind");
        };
        assert!(matches!(value_insts[0].kind, HirInstKind::Const(_)));
        assert_eq!(value_insts[0].line, Line::new(11));
        assert!(folded_bool(&function, 1));
        assert!(folded_bool(&function, 2));
    }

    #[test]
    fn does_not_fold_time_dependent_now_builtin() {
        let mut function = function_with(
            vec![
                Value::BuiltinRef("now"),
                Value::BuiltinRef("abs"),
                Value::int(-3),
                Value::BuiltinRef("range"),
                Value::int(3),
            ],
            vec![
                inst(
                    HirInstKind::Call {
                        callee: Operand::Const(ConstId(0)),
                        args: vec![],
                        kwargs: vec![],
                    },
                    0,
                    31,
                ),
                inst(
                    HirInstKind::Call {
                        callee: Operand::Const(ConstId(1)),
                        args: vec![Operand::Const(ConstId(2))],
                        kwargs: vec![],
                    },
                    1,
                    32,
                ),
                inst(
                    HirInstKind::Call {
                        callee: Operand::Const(ConstId(3)),
                        args: vec![Operand::Const(ConstId(4))],
                        kwargs: vec![],
                    },
                    2,
                    33,
                ),
            ],
        );
        function.annotate_value(ValueId(0), ValueClass::Scalar);
        function.annotate_value(ValueId(1), ValueClass::Scalar);
        function.annotate_value(ValueId(2), ValueClass::Owned);
        let stats = fold_function(&mut function);
        assert_eq!(stats.folded_insts, 1);
        let Inst(now_call) = &function.body.stmts[0] else {
            panic!("expected Inst");
        };
        assert!(matches!(now_call.kind, HirInstKind::Call { .. }));
        assert_eq!(now_call.line, Line::new(31));
        assert_eq!(folded_value(&function, 1), Value::int(3));
        let Inst(range_call) = &function.body.stmts[2] else {
            panic!("expected Inst");
        };
        assert!(matches!(range_call.kind, HirInstKind::Call { .. }));
        assert_eq!(range_call.line, Line::new(33));
    }
}
