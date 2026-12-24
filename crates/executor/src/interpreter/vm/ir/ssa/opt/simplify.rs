//! SSA simplification pass (IR.md "SSA optimization passes" step 4).
//!
//! Conservative and verifier-safe rewrites:
//! - Constant propagation/folding for scalar constants (`Number`, `Bool`,
//!   `None`) only. Every fold uses the shared `levitas_core` operator
//!   semantics and only succeeds when runtime evaluation would succeed with
//!   the identical value and no diagnostic. Failing/potentially failing
//!   operations stay runtime operations with their original line.
//! - Scalar copy propagation via single-incoming-edge scalar block parameters.
//!   `Owned`, `Unknown`, and `SharedHandle` values are never propagated.
//! - Truthiness elimination when the operand is known to be a boolean value,
//!   and branch simplification for constant conditions / identical targets.
//! - Dead pure scalar instruction removal (preserving `Clone`, `Drop`,
//!   `Guard`, `CleanupPoint`, `ClearRange`, `Safepoint`, effecting/erroring
//!   operations, and linear operands) and unreachable block removal.
//!
//! Source lines, result ids, ownership classes, and descriptor tables are
//! preserved; folded constants are appended to the constant table.

use super::super::{CFunction, Inst, InstKind, Terminator};
use super::super::super::*;
use super::cfg;
use super::util;
use levitas_core::ops::{BinaryOp, UnaryOp, apply_binary, apply_unary};
use levitas_core::value::Value;
use std::collections::{HashMap, HashSet};

const MAX_SIMPLIFY_ITERATIONS: usize = 32;

/// Summary of one simplification run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SimplifyStats {
    pub constants_folded: usize,
    pub constant_uses_propagated: usize,
    pub scalar_params_forwarded: usize,
    pub truthy_eliminated: usize,
    pub branches_simplified: usize,
    pub dead_insts_removed: usize,
    pub unreachable_blocks_removed: usize,
}

impl SimplifyStats {
    pub fn changed(&self) -> bool {
        self.constants_folded != 0
            || self.constant_uses_propagated != 0
            || self.scalar_params_forwarded != 0
            || self.truthy_eliminated != 0
            || self.branches_simplified != 0
            || self.dead_insts_removed != 0
            || self.unreachable_blocks_removed != 0
    }

    pub fn add(&mut self, other: Self) {
        self.constants_folded += other.constants_folded;
        self.constant_uses_propagated += other.constant_uses_propagated;
        self.scalar_params_forwarded += other.scalar_params_forwarded;
        self.truthy_eliminated += other.truthy_eliminated;
        self.branches_simplified += other.branches_simplified;
        self.dead_insts_removed += other.dead_insts_removed;
        self.unreachable_blocks_removed += other.unreachable_blocks_removed;
    }
}

/// Run all SSA simplification rewrites to a fixed point (bounded iteration
/// count; each successful rewrite strictly decreases instructions, blocks,
/// parameters, or non-constant uses).
pub fn simplify_function(function: &mut CFunction) -> SimplifyStats {
    let mut total = SimplifyStats::default();
    for _ in 0..MAX_SIMPLIFY_ITERATIONS {
        let mut iteration = SimplifyStats::default();

        let (folded, propagated) = fold_and_propagate_scalars(function);
        iteration.constants_folded = folded;
        iteration.constant_uses_propagated = propagated;

        iteration.truthy_eliminated = simplify_truthy_values(function);
        iteration.branches_simplified = simplify_branches(function);
        iteration.unreachable_blocks_removed = cfg::prune_unreachable(function);
        iteration.scalar_params_forwarded = cfg::forward_scalar_block_params(function);
        iteration.dead_insts_removed = eliminate_dead_pure_insts(function);

        let changed = iteration.changed();
        total.add(iteration);
        if !changed {
            break;
        }
    }
    total
}

fn is_scalar_value(value: &Value) -> bool {
    matches!(value, Value::Number(_) | Value::Bool(_) | Value::None)
}

fn collect_scalar_const_defs(function: &CFunction) -> HashMap<ValueId, ConstId> {
    let mut defs = HashMap::new();
    for block in &function.blocks {
        for inst in &block.insts {
            let InstKind::Const(const_id) = inst.kind else {
                continue;
            };
            if inst.results.len() != 1 {
                continue;
            }
            let result = inst.results[0];
            if function.value_class(result) != Some(ValueClass::Scalar) {
                continue;
            }
            if function
                .constants
                .get(const_id.index())
                .is_some_and(is_scalar_value)
            {
                defs.insert(result, const_id);
            }
        }
    }
    defs
}

fn resolve_scalar_operand(
    operand: Operand,
    constants: &[Value],
    const_defs: &HashMap<ValueId, ConstId>,
) -> Option<Value> {
    let const_id = match operand {
        Operand::Const(id) => id,
        Operand::Value(value) => *const_defs.get(&value)?,
    };
    let value = constants.get(const_id.index())?;
    is_scalar_value(value).then(|| value.clone())
}

fn try_fold_inst(
    function: &CFunction,
    inst: &Inst,
    const_defs: &HashMap<ValueId, ConstId>,
) -> Option<Value> {
    if inst.results.len() != 1 || inst.kind.result_count() != 1 {
        return None;
    }
    if function.value_class(inst.results[0]) != Some(ValueClass::Scalar) {
        return None;
    }
    let line = inst.line.get() as usize;
    let folded = match &inst.kind {
        InstKind::Truthy(value) => resolve_scalar_operand(*value, &function.constants, const_defs)
            .map(|value| Value::Bool(value.truthy())),
        InstKind::Unary { op, value } => {
            if matches!(op, UnaryOp::Await) {
                None
            } else {
                let value = resolve_scalar_operand(*value, &function.constants, const_defs)?;
                apply_unary(*op, &value, line).ok()
            }
        }
        InstKind::Binary { op, lhs, rhs } => {
            let left = resolve_scalar_operand(*lhs, &function.constants, const_defs)?;
            let right = resolve_scalar_operand(*rhs, &function.constants, const_defs)?;
            match op {
                BinaryOp::And => Some(Value::Bool(if left.truthy() {
                    right.truthy()
                } else {
                    false
                })),
                BinaryOp::Or => Some(Value::Bool(if left.truthy() {
                    true
                } else {
                    right.truthy()
                })),
                _ => apply_binary(*op, &left, &right, line).ok(),
            }
        }
        _ => None,
    };
    folded.filter(is_scalar_value)
}

fn fold_instructions(function: &mut CFunction) -> usize {
    let mut const_defs = collect_scalar_const_defs(function);
    let mut folded = 0usize;
    for bi in 0..function.blocks.len() {
        for ii in 0..function.blocks[bi].insts.len() {
            let Some(value) = try_fold_inst(function, &function.blocks[bi].insts[ii], &const_defs)
            else {
                continue;
            };
            let const_id = ConstId(function.constants.len() as u32);
            function.constants.push(value);
            let inst = &mut function.blocks[bi].insts[ii];
            let result = inst.results[0];
            inst.kind = InstKind::Const(const_id);
            // A folded operation provably succeeds, so it cannot take an
            // exceptional edge anymore.
            inst.error_edge = None;
            const_defs.insert(result, const_id);
            folded += 1;
        }
    }
    folded
}

fn fold_and_propagate_scalars(function: &mut CFunction) -> (usize, usize) {
    let mut folded_total = 0usize;
    let mut propagated_total = 0usize;
    loop {
        let const_defs = collect_scalar_const_defs(function);
        let replacements: HashMap<ValueId, Operand> = const_defs
            .iter()
            .map(|(&value, &const_id)| (value, Operand::Const(const_id)))
            .collect();
        let propagated = util::substitute_operands(function, &replacements);
        let folded = fold_instructions(function);
        propagated_total += propagated;
        folded_total += folded;
        if propagated == 0 && folded == 0 {
            break;
        }
    }
    (folded_total, propagated_total)
}

fn collect_known_bool_values(function: &CFunction) -> HashSet<ValueId> {
    let mut values = HashSet::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if inst.results.len() != 1 {
                continue;
            }
            let result = inst.results[0];
            if function.value_class(result) != Some(ValueClass::Scalar) {
                continue;
            }
            let produces_bool = match &inst.kind {
                InstKind::Const(const_id) => function
                    .constants
                    .get(const_id.index())
                    .is_some_and(|value| matches!(value, Value::Bool(_))),
                InstKind::Truthy(_)
                | InstKind::ParamBound(_)
                | InstKind::TestPattern { .. } => true,
                InstKind::Unary {
                    op: UnaryOp::Not, ..
                } => true,
                InstKind::Binary { op, .. } => matches!(
                    op,
                    BinaryOp::Eq
                        | BinaryOp::NotEq
                        | BinaryOp::Lt
                        | BinaryOp::LtEq
                        | BinaryOp::Gt
                        | BinaryOp::GtEq
                        | BinaryOp::In
                        | BinaryOp::And
                        | BinaryOp::Or
                ),
                _ => false,
            };
            if produces_bool {
                values.insert(result);
            }
        }
    }
    values
}

/// `Truthy(v)` where `v` is already a `Bool` value is identical to `v`.
fn simplify_truthy_values(function: &mut CFunction) -> usize {
    let known_bools = collect_known_bool_values(function);
    let pattern_values = util::pattern_referenced_values(function);
    let mut eliminated = 0usize;
    for bi in 0..function.blocks.len() {
        for ii in 0..function.blocks[bi].insts.len() {
            let action = {
                let inst = &function.blocks[bi].insts[ii];
                if inst.results.len() != 1 {
                    None
                } else {
                    let result = inst.results[0];
                    if function.value_class(result) != Some(ValueClass::Scalar)
                        || pattern_values.contains(&result)
                    {
                        None
                    } else if let InstKind::Truthy(Operand::Value(value)) = &inst.kind {
                        if *value != result && known_bools.contains(value) {
                            Some((result, *value))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
            };
            if let Some((result, value)) = action {
                let mut replacements = HashMap::new();
                replacements.insert(result, Operand::Value(value));
                if util::substitute_operands(function, &replacements) > 0 {
                    eliminated += 1;
                }
            }
        }
    }
    eliminated
}

fn branch_args_are_non_linear(
    function: &CFunction,
    then_target: &(BlockId, Vec<Operand>),
    else_target: &(BlockId, Vec<Operand>),
) -> bool {
    then_target
        .1
        .iter()
        .chain(else_target.1.iter())
        .all(|&operand| util::operand_is_non_linear(function, operand))
}

/// Simplify `Branch` terminators:
/// - a constant truthy/falsy condition selects the corresponding target when
///   doing so cannot change ownership consumption (all branch arguments are
///   non-linear);
/// - both edges to the same target with identical arguments become a `Jump`.
fn simplify_branches(function: &mut CFunction) -> usize {
    let mut simplified = 0usize;
    for bi in 0..function.blocks.len() {
        let replacement = {
            match &function.blocks[bi].term {
                Terminator::Branch {
                    cond,
                    then_target,
                    else_target,
                } => {
                    if then_target == else_target {
                        Some(Terminator::Jump(
                            then_target.0,
                            then_target.1.clone(),
                        ))
                    } else if let Operand::Const(const_id) = *cond {
                        if branch_args_are_non_linear(function, then_target, else_target) {
                            function.constants.get(const_id.index()).map(|value| {
                                let (target, args) = if value.truthy() {
                                    (then_target.0, then_target.1.clone())
                                } else {
                                    (else_target.0, else_target.1.clone())
                                };
                                Terminator::Jump(target, args)
                            })
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if let Some(term) = replacement {
            function.blocks[bi].term = term;
            simplified += 1;
        }
    }
    simplified
}

fn compute_use_counts(function: &CFunction) -> HashMap<ValueId, usize> {
    let mut uses = HashMap::new();
    // Pattern metadata references are preserved; keep their definitions alive.
    for value in util::pattern_referenced_values(function) {
        *uses.entry(value).or_insert(0) += 1;
    }
    for block in &function.blocks {
        for inst in &block.insts {
            util::visit_inst_operands(&inst.kind, |operand| {
                if let Operand::Value(value) = operand {
                    *uses.entry(value).or_insert(0) += 1;
                }
            });
        }
        util::visit_terminator_operands(&block.term, |operand| {
            if let Operand::Value(value) = operand {
                *uses.entry(value).or_insert(0) += 1;
            }
        });
    }
    uses
}

fn is_dead_removable(
    function: &CFunction,
    inst: &Inst,
    uses: &HashMap<ValueId, usize>,
) -> bool {
    if inst.results.is_empty() || inst.error_edge.is_some() {
        return false;
    }
    if !inst.kind.effects().is_pure() {
        return false;
    }
    if matches!(
        &inst.kind,
        InstKind::Clone(_)
            | InstKind::Drop(_)
            | InstKind::Guard(_)
            | InstKind::CleanupPoint(_)
            | InstKind::ClearRange { .. }
            | InstKind::Safepoint
            | InstKind::SafepointWaived
    ) {
        return false;
    }
    if !inst
        .results
        .iter()
        .all(|&result| function.value_class(result) == Some(ValueClass::Scalar))
    {
        return false;
    }
    if !util::inst_operands_all_non_linear(function, &inst.kind) {
        return false;
    }
    inst.results
        .iter()
        .all(|result| uses.get(result).copied().unwrap_or(0) == 0)
}

fn eliminate_dead_pure_insts(function: &mut CFunction) -> usize {
    let mut removed_total = 0usize;
    loop {
        let uses = compute_use_counts(function);
        let mut removed_any = false;
        let mut bi = 0;
        while bi < function.blocks.len() {
            let mut ii = 0;
            while ii < function.blocks[bi].insts.len() {
                let removable =
                    is_dead_removable(function, &function.blocks[bi].insts[ii], &uses);
                if removable {
                    function.blocks[bi].insts.remove(ii);
                    removed_any = true;
                    removed_total += 1;
                } else {
                    ii += 1;
                }
            }
            bi += 1;
        }
        if !removed_any {
            break;
        }
    }
    removed_total
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::interpreter::vm::ir::ssa::{BlockId, InstKind, Terminator};
    use crate::interpreter::vm::ir::{
        CleanupId, CleanupPoint, ConstId, Line, LocalDecl, Operand, SlotRef, ValueClass, ValueId,
    };
    use levitas_core::ops::BinaryOp;
    use levitas_core::value::Value;

    #[test]
    fn folds_and_propagates_scalar_constants_preserving_lines() {
        // constants: 1, 2, 0
        let mut f = test_function(vec![Value::int(1), Value::int(2), Value::int(0)]);
        f.entry = BlockId(0);
        for value in 0..4 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::Binary {
                        op: BinaryOp::Add,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    vec![ValueId(0)],
                    10,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(1)],
                    11,
                ),
                test_inst(
                    InstKind::Binary {
                        op: BinaryOp::Div,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(2)),
                    },
                    vec![ValueId(2)],
                    12,
                ),
                test_inst(
                    InstKind::Binary {
                        op: BinaryOp::Sub,
                        lhs: Operand::Const(ConstId(1)),
                        rhs: Operand::Const(ConstId(0)),
                    },
                    vec![ValueId(3)],
                    13,
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(0)))),
        )];
        verify_ok(&f);

        let (folded, propagated) = fold_and_propagate_scalars(&mut f);
        verify_ok(&f);
        assert_eq!(folded, 3);
        assert!(propagated >= 1);

        // Add folded to Const at its original line, preserving the result id
        // and ownership class.
        let add = &f.blocks[0].insts[0];
        let InstKind::Const(add_const) = add.kind else {
            panic!("expected folded Add constant");
        };
        assert_eq!(add.results, vec![ValueId(0)]);
        assert_eq!(add.line, Line::new(10));
        assert_eq!(f.constants[add_const.index()], Value::int(3));
        assert_eq!(f.value_class(ValueId(0)), Some(ValueClass::Scalar));

        let truthy = &f.blocks[0].insts[1];
        let InstKind::Const(truthy_const) = truthy.kind else {
            panic!("expected folded Truthy constant");
        };
        assert_eq!(truthy.line, Line::new(11));
        assert_eq!(f.constants[truthy_const.index()], Value::Bool(true));

        // 1 / 0 remains a runtime Binary with its original line.
        let div = &f.blocks[0].insts[2];
        assert!(matches!(
            div.kind,
            InstKind::Binary {
                op: BinaryOp::Div,
                ..
            }
        ));
        assert_eq!(div.line, Line::new(12));

        let sub = &f.blocks[0].insts[3];
        let InstKind::Const(sub_const) = sub.kind else {
            panic!("expected folded Sub constant");
        };
        assert_eq!(f.constants[sub_const.index()], Value::int(1));
        assert_eq!(sub.line, Line::new(13));
        // Propagation forwards the folded constant into the Return while
        // keeping the folded definition alive for any remaining uses.
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Const(add_const)))
        );
    }

    #[test]
    fn simplify_propagates_scalar_block_params_and_removes_dead_pure_ops() {
        let mut f = test_function(vec![Value::int(7)]);
        f.entry = BlockId(0);
        for value in 0..3 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        f.blocks = vec![
            test_block(
                vec![],
                vec![test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1)],
                Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
            ),
            test_block(
                vec![ValueId(1)],
                vec![test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(1))),
                    vec![ValueId(2)],
                    2,
                )],
                Terminator::Return(Some(Operand::Value(ValueId(2)))),
            ),
        ];
        verify_ok(&f);

        let stats = simplify_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.scalar_params_forwarded, 1);
        assert_eq!(stats.constants_folded, 1);
        assert_eq!(stats.dead_insts_removed, 2);

        assert!(f.blocks[0].insts.is_empty());
        assert!(f.blocks[1].insts.is_empty());
        assert_eq!(f.blocks[1].params, Vec::new());
        assert_eq!(f.blocks[0].term, Terminator::Jump(BlockId(1), Vec::new()));
        let Terminator::Return(Some(Operand::Const(const_id))) = f.blocks[1].term else {
            panic!("expected folded truthy constant return");
        };
        assert_eq!(f.constants[const_id.index()], Value::Bool(true));
        // Constant table only grows; original constant is preserved.
        assert_eq!(f.constants[0], Value::int(7));
    }

    #[test]
    fn never_propagates_owned_or_shared_values() {
        // Owned block parameter is not forwarded by scalar copy propagation.
        let mut owned = test_function(vec![]);
        owned.entry = BlockId(0);
        owned.params = vec![ValueId(0)];
        owned.annotate_value(ValueId(0), ValueClass::Owned);
        owned.annotate_value(ValueId(1), ValueClass::Owned);
        owned.blocks = vec![
            test_block(
                vec![ValueId(0)],
                vec![],
                Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
            ),
            test_block(
                vec![ValueId(1)],
                vec![test_inst(
                    InstKind::Drop(Operand::Value(ValueId(1))),
                    vec![],
                    2,
                )],
                Terminator::Return(None),
            ),
        ];
        verify_ok(&owned);
        let stats = simplify_function(&mut owned);
        verify_ok(&owned);
        assert_eq!(stats.scalar_params_forwarded, 0);
        assert_eq!(owned.blocks[1].params, vec![ValueId(1)]);
        assert_eq!(
            owned.blocks[0].term,
            Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))])
        );
        assert!(matches!(
            owned.blocks[1].insts[0].kind,
            InstKind::Drop(Operand::Value(ValueId(1)))
        ));

        // SharedHandle block parameter is also never forwarded.
        let mut shared = test_function(vec![]);
        shared.entry = BlockId(0);
        shared.params = vec![ValueId(0)];
        shared.annotate_value(ValueId(0), ValueClass::SharedHandle);
        shared.annotate_value(ValueId(1), ValueClass::SharedHandle);
        shared.blocks = vec![
            test_block(
                vec![ValueId(0)],
                vec![],
                Terminator::Jump(BlockId(1), vec![Operand::Value(ValueId(0))]),
            ),
            test_block(
                vec![ValueId(1)],
                vec![test_inst(
                    InstKind::Drop(Operand::Value(ValueId(1))),
                    vec![],
                    2,
                )],
                Terminator::Return(None),
            ),
        ];
        verify_ok(&shared);
        let stats = simplify_function(&mut shared);
        verify_ok(&shared);
        assert_eq!(stats.scalar_params_forwarded, 0);
        assert_eq!(shared.blocks[1].params, vec![ValueId(1)]);
        assert!(matches!(
            shared.blocks[1].insts[0].kind,
            InstKind::Drop(Operand::Value(ValueId(1)))
        ));

        // An Owned constant result is not propagated into its uses.
        let mut owned_const = test_function(vec![Value::str("owned")]);
        owned_const.entry = BlockId(0);
        owned_const.annotate_value(ValueId(0), ValueClass::Owned);
        owned_const.annotate_value(ValueId(1), ValueClass::Owned);
        owned_const.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(InstKind::Const(ConstId(0)), vec![ValueId(0)], 1),
                test_inst(
                    InstKind::Clone(Operand::Value(ValueId(0))),
                    vec![ValueId(1)],
                    2,
                ),
                test_inst(InstKind::Drop(Operand::Value(ValueId(1))), vec![], 2),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(0)))),
        )];
        verify_ok(&owned_const);
        let stats = simplify_function(&mut owned_const);
        verify_ok(&owned_const);
        assert_eq!(stats.constant_uses_propagated, 0);
        assert_eq!(stats.dead_insts_removed, 0);
        assert_eq!(
            owned_const.blocks[0].term,
            Terminator::Return(Some(Operand::Value(ValueId(0))))
        );
        assert!(matches!(
            owned_const.blocks[0].insts[1].kind,
            InstKind::Clone(Operand::Value(ValueId(0)))
        ));
    }

    #[test]
    fn dead_code_elimination_preserves_drops_cleanups_effects_and_clones() {
        let mut f = test_function(vec![Value::int(1), Value::int(2), Value::int(0)]);
        f.entry = BlockId(0);
        f.params = vec![ValueId(0)];
        f.cleanups = vec![CleanupPoint {
            line: Line::new(3),
            base: 0,
            end: 4,
        }];
        f.locals = vec![LocalDecl { name: "x".into() }];
        f.annotate_value(ValueId(0), ValueClass::Owned);
        for value in 1..=5 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        f.blocks = vec![test_block(
            vec![ValueId(0)],
            vec![
                // Dead pure scalar constant and dead Truthy of a scalar load.
                test_inst(InstKind::Const(ConstId(0)), vec![ValueId(1)], 1),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(crate::interpreter::vm::ir::LocalId(
                        0,
                    ))),
                    vec![ValueId(4)],
                    1,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(4))),
                    vec![ValueId(2)],
                    2,
                ),
                // Markers and ownership/effecting/erroring ops must survive.
                test_inst(InstKind::CleanupPoint(CleanupId(0)), vec![], 3),
                test_inst(InstKind::ClearRange { base: 0, end: 4 }, vec![], 3),
                test_inst(InstKind::Safepoint, vec![], 4),
                test_inst(InstKind::Clone(Operand::Const(ConstId(0))), vec![ValueId(3)], 4),
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(crate::interpreter::vm::ir::LocalId(0)),
                        value: Operand::Const(ConstId(1)),
                    },
                    vec![],
                    5,
                ),
                test_inst(
                    InstKind::Binary {
                        op: BinaryOp::Div,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(2)),
                    },
                    vec![ValueId(5)],
                    6,
                ),
                test_inst(InstKind::Drop(Operand::Value(ValueId(0))), vec![], 7),
            ],
            Terminator::Return(None),
        )];
        verify_ok(&f);

        let stats = simplify_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.dead_insts_removed, 2);
        assert_eq!(stats.constants_folded, 0);

        let insts = &f.blocks[0].insts;
        assert!(!insts.iter().any(|inst| inst.results.contains(&ValueId(1))));
        assert!(!insts.iter().any(|inst| inst.results.contains(&ValueId(2))));
        assert!(insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::CleanupPoint(CleanupId(0)))));
        assert!(insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::ClearRange { base: 0, end: 4 })));
        assert!(insts.iter().any(|inst| matches!(inst.kind, InstKind::Safepoint)));
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::Clone(Operand::Const(ConstId(0)))
        )));
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::LoadSlot(SlotRef::Local(crate::interpreter::vm::ir::LocalId(0)))
        )));
        assert!(insts
            .iter()
            .any(|inst| matches!(inst.kind, InstKind::StoreSlot { .. })));
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::Binary {
                op: BinaryOp::Div,
                ..
            }
        )));
        assert!(insts.iter().any(|inst| matches!(
            inst.kind,
            InstKind::Drop(Operand::Value(ValueId(0)))
        )));
    }

    #[test]
    fn branch_simplification_selects_constant_target_and_prunes_unreachable() {
        let mut f = test_function(vec![Value::Bool(true), Value::int(5)]);
        f.entry = BlockId(0);
        f.annotate_value(ValueId(0), ValueClass::Scalar);
        f.blocks = vec![
            test_block(
                vec![],
                vec![test_inst(
                    InstKind::Truthy(Operand::Const(ConstId(0))),
                    vec![ValueId(0)],
                    1,
                )],
                Terminator::Branch {
                    cond: Operand::Value(ValueId(0)),
                    then_target: (BlockId(1), vec![]),
                    else_target: (BlockId(2), vec![]),
                },
            ),
            test_block(
                vec![],
                vec![],
                Terminator::Return(Some(Operand::Const(ConstId(1)))),
            ),
            test_block(
                vec![],
                vec![],
                Terminator::Return(Some(Operand::Const(ConstId(1)))),
            ),
        ];
        verify_ok(&f);

        let stats = simplify_function(&mut f);
        verify_ok(&f);
        assert!(stats.branches_simplified >= 1);
        assert!(stats.unreachable_blocks_removed >= 1);
        assert!(stats.constants_folded >= 1);
        assert_eq!(f.blocks.len(), 2);
        assert_eq!(f.blocks[0].term, Terminator::Jump(BlockId(1), vec![]));
        assert_eq!(
            f.blocks[1].term,
            Terminator::Return(Some(Operand::Const(ConstId(1))))
        );
        assert_eq!(f.constants[1], Value::int(5));
    }

    #[test]
    fn branch_simplification_preserves_linear_arguments() {
        let mut f = test_function(vec![Value::Bool(true)]);
        f.entry = BlockId(0);
        f.params = vec![ValueId(0)];
        f.annotate_value(ValueId(0), ValueClass::Owned);
        f.annotate_value(ValueId(1), ValueClass::Owned);
        f.blocks = vec![
            test_block(
                vec![ValueId(0)],
                vec![],
                Terminator::Branch {
                    cond: Operand::Const(ConstId(0)),
                    then_target: (BlockId(1), vec![Operand::Value(ValueId(0))]),
                    else_target: (BlockId(2), vec![]),
                },
            ),
            test_block(
                vec![ValueId(1)],
                vec![test_inst(
                    InstKind::Drop(Operand::Value(ValueId(1))),
                    vec![],
                    2,
                )],
                Terminator::Return(None),
            ),
            test_block(vec![], vec![], Terminator::Return(None)),
        ];
        verify_ok(&f);

        let stats = simplify_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.branches_simplified, 0);
        assert!(matches!(f.blocks[0].term, Terminator::Branch { .. }));
        assert_eq!(f.blocks.len(), 3);
    }
}