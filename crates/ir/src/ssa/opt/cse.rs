//! Value-numbering CSE/GVN for deterministic scalar SSA operations.
//!
//! Candidates are side-effect-free apart from possible deterministic errors
//! (`Pure` or `CanError` only), have a single `Scalar` result, and take only
//! constants or `Scalar` SSA values as operands. Such operations depend only
//! on immutable scalar SSA operands, so duplicate evaluations can be merged
//! within a block and across blocks dominated by the first evaluation. All
//! environment, allocation, call, ownership, marker, and linear-value
//! operations are never candidates; they remain in place and are not removed.

use super::super::{CFunction, Inst, InstKind, Terminator};
use super::super::super::*;
use super::util;
use levitas_core::ops::{BinaryOp, UnaryOp};
use std::collections::HashMap;

/// Summary of one CSE run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CseStats {
    pub eliminated_insts: usize,
    pub rewritten_uses: usize,
}

impl CseStats {
    pub fn changed(&self) -> bool {
        self.eliminated_insts != 0 || self.rewritten_uses != 0
    }

    pub fn add(&mut self, other: Self) {
        self.eliminated_insts += other.eliminated_insts;
        self.rewritten_uses += other.rewritten_uses;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CseKey {
    Const(ConstId),
    ParamBound(u16),
    Truthy(Operand),
    TestPattern { pattern: PatternId, value: Operand },
    Unary { op: u8, value: Operand },
    Binary { op: u8, lhs: Operand, rhs: Operand },
}

fn unary_tag(op: UnaryOp) -> u8 {
    match op {
        UnaryOp::Neg => 0,
        UnaryOp::Not => 1,
        UnaryOp::BitNot => 2,
        UnaryOp::Await => 3,
    }
}

fn binary_tag(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Add => 0,
        BinaryOp::Sub => 1,
        BinaryOp::Mul => 2,
        BinaryOp::Div => 3,
        BinaryOp::Rem => 4,
        BinaryOp::Pow => 5,
        BinaryOp::BitAnd => 6,
        BinaryOp::BitOr => 7,
        BinaryOp::BitXor => 8,
        BinaryOp::Shl => 9,
        BinaryOp::Shr => 10,
        BinaryOp::Eq => 11,
        BinaryOp::NotEq => 12,
        BinaryOp::Lt => 13,
        BinaryOp::LtEq => 14,
        BinaryOp::Gt => 15,
        BinaryOp::GtEq => 16,
        BinaryOp::In => 17,
        BinaryOp::And => 18,
        BinaryOp::Or => 19,
    }
}

fn pattern_operands_non_linear(function: &CFunction, pattern_id: PatternId) -> bool {
    let Some(pattern) = function.patterns.get(pattern_id.index()) else {
        return false;
    };
    let mut all = true;
    util::visit_pattern_operands(pattern, &mut |operand| {
        if !util::operand_is_non_linear(function, operand) {
            all = false;
        }
    });
    all
}

fn cse_key(
    function: &CFunction,
    inst: &Inst,
    const_canonical: &[ConstId],
) -> Option<CseKey> {
    let canonical = |operand: Operand| -> Operand {
        match operand {
            Operand::Const(id) => Operand::Const(
                const_canonical
                    .get(id.index())
                    .copied()
                    .unwrap_or(id),
            ),
            other => other,
        }
    };
    if inst.results.len() != 1 || inst.kind.result_count() != 1 {
        return None;
    }
    if function.value_class(inst.results[0]) != Some(ValueClass::Scalar) {
        return None;
    }
    let effects = inst.kind.effects();
    if !(effects == Effects::PURE || effects == Effects::CAN_ERROR) {
        return None;
    }
    match &inst.kind {
        InstKind::Const(const_id) => Some(CseKey::Const(*const_id)),
        InstKind::ParamBound(index) => Some(CseKey::ParamBound(*index)),
        InstKind::Truthy(operand)
            if util::operand_is_non_linear(function, *operand) =>
        {
            Some(CseKey::Truthy(canonical(*operand)))
        }
        InstKind::TestPattern { pattern, value }
            if util::operand_is_non_linear(function, *value)
                && pattern_operands_non_linear(function, *pattern) =>
        {
            Some(CseKey::TestPattern {
                pattern: *pattern,
                value: canonical(*value),
            })
        }
        InstKind::Unary { op, value }
            if *op != UnaryOp::Await
                && util::operand_is_non_linear(function, *value) =>
        {
            Some(CseKey::Unary {
                op: unary_tag(*op),
                value: canonical(*value),
            })
        }
        InstKind::Binary { op, lhs, rhs }
            if util::operand_is_non_linear(function, *lhs)
                && util::operand_is_non_linear(function, *rhs) =>
        {
            Some(CseKey::Binary {
                op: binary_tag(*op),
                lhs: canonical(*lhs),
                rhs: canonical(*rhs),
            })
        }
        _ => None,
    }
}

fn compute_predecessors(function: &CFunction) -> Vec<Vec<usize>> {
    let n = function.blocks.len();
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut push = |from: usize, target: BlockId| {
        if target.index() < n {
            preds[target.index()].push(from);
        }
    };
    for (bi, block) in function.blocks.iter().enumerate() {
        match &block.term {
            Terminator::Jump(target, _) => push(bi, *target),
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                push(bi, then_target.0);
                push(bi, else_target.0);
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    push(bi, case.target);
                }
                push(bi, default.0);
            }
            Terminator::Await {
                resume, error_edge, ..
            } => {
                push(bi, resume.0);
                if let Some(target) = error_edge {
                    push(bi, *target);
                }
            }
            Terminator::Return(_)
            | Terminator::Flow { .. }
            | Terminator::Throw { .. }
            | Terminator::Unreachable => {}
        }
        for inst in &block.insts {
            if let Some(target) = inst.error_edge {
                push(bi, target);
            }
        }
    }
    preds
}

/// Dominator-tree children indexed by block index.
fn dominator_children(function: &CFunction) -> Option<Vec<Vec<usize>>> {
    let n = function.blocks.len();
    let entry = function.entry.index();
    if n == 0 || entry >= n {
        return None;
    }
    let preds = compute_predecessors(function);
    // Initialize non-entry blocks to the universal dominator set so loops
    // converge to the correct greatest fixed point (starting from false
    // leaves blocks inside cycles without their entry dominator).
    let mut dom = vec![vec![true; n]; n];
    dom[entry].fill(false);
    dom[entry][entry] = true;
    let mut changed = true;
    while changed {
        changed = false;
        for b in 0..n {
            if b == entry {
                continue;
            }
            if preds[b].is_empty() {
                let before = dom[b].clone();
                dom[b].fill(false);
                dom[b][b] = true;
                if dom[b] != before {
                    changed = true;
                }
                continue;
            }
            for d in 0..n {
                let all = d == b || preds[b].iter().all(|&p| dom[p][d]);
                if dom[b][d] != all {
                    dom[b][d] = all;
                    changed = true;
                }
            }
        }
    }
    let mut children = vec![Vec::new(); n];
    for b in 0..n {
        if b == entry {
            continue;
        }
        let strict: Vec<usize> = (0..n).filter(|&d| d != b && dom[b][d]).collect();
        let mut best = None;
        for &d in &strict {
            if strict.iter().all(|&s| s == d || dom[d][s]) {
                best = Some(d);
                break;
            }
        }
        if let Some(parent) = best {
            children[parent].push(b);
        }
    }
    Some(children)
}

struct Frame {
    bi: usize,
    next_child: usize,
    entered: bool,
    inserted: Vec<CseKey>,
}

/// Constant equality for CSE canonicalization: numeric constants compare by
/// exact representation bits so -0.0 and +0.0 (and NaN payloads) stay
/// distinct even though Value's PartialEq uses numeric equality.
fn constants_cse_equal(left: &levitas_core::value::Value, right: &levitas_core::value::Value) -> bool {
    use levitas_core::value::Value;
    use levitas_core::Number;
    match (left, right) {
        (Value::Number(Number::Int(a)), Value::Number(Number::Int(b))) => a == b,
        (Value::Number(Number::Float(a)), Value::Number(Number::Float(b))) => {
            a.to_bits() == b.to_bits()
        }
        (Value::Number(_), Value::Number(_)) => false,
        (Value::List(a), Value::List(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b.iter())
                    .all(|(a, b)| constants_cse_equal(a, b))
        }
        (Value::Map(a), Value::Map(b)) => {
            a.len() == b.len()
                && a.pairs().iter().zip(b.pairs().iter()).all(|((ak, av), (bk, bv))| {
                    constants_cse_equal(ak, bk) && constants_cse_equal(av, bv)
                })
        }
        _ => left == right,
    }
}

/// Run CSE/GVN for deterministic scalar operations. Returns the number of
/// eliminated duplicate instructions and rewritten uses.
pub fn cse_function(function: &mut CFunction) -> CseStats {
    let mut stats = CseStats::default();
    if function.blocks.is_empty() {
        return stats;
    }
    let pattern_values = util::pattern_referenced_values(function);
    let Some(children) = dominator_children(function) else {
        return stats;
    };
    let mut const_canonical: Vec<ConstId> = Vec::with_capacity(function.constants.len());
    for index in 0..function.constants.len() {
        let mut canonical = ConstId(index as u32);
        for earlier in 0..index {
            if constants_cse_equal(&function.constants[earlier], &function.constants[index]) {
                canonical = const_canonical[earlier];
                break;
            }
        }
        const_canonical.push(canonical);
    }
    let entry = function.entry.index();
    let mut table: HashMap<CseKey, ValueId> = HashMap::new();
    let mut stack = vec![Frame {
        bi: entry,
        next_child: 0,
        entered: false,
        inserted: Vec::new(),
    }];

    while let Some(&Frame { bi, .. }) = stack.last() {
        let entered = stack.last().unwrap().entered;
        if !entered {
            let mut inserted: Vec<CseKey> = Vec::new();
            let mut index = 0usize;
            while index < function.blocks[bi].insts.len() {
                let (key, result) = {
                    let inst = &function.blocks[bi].insts[index];
                    match cse_key(function, inst, &const_canonical) {
                        Some(key) => (key, inst.results[0]),
                        None => {
                            index += 1;
                            continue;
                        }
                    }
                };
                if pattern_values.contains(&result) {
                    if !table.contains_key(&key) {
                        table.insert(key.clone(), result);
                        inserted.push(key);
                    }
                    index += 1;
                    continue;
                }
                if let Some(&previous) = table.get(&key) {
                    function.blocks[bi].insts.remove(index);
                    let mut replacements = HashMap::new();
                    replacements.insert(result, Operand::Value(previous));
                    stats.rewritten_uses += util::substitute_operands(function, &replacements);
                    stats.eliminated_insts += 1;
                } else {
                    table.insert(key.clone(), result);
                    inserted.push(key);
                    index += 1;
                }
            }
            let safe_export = !function.blocks[bi]
                .insts
                .iter()
                .any(|inst| inst.error_edge.is_some());
            if !safe_export {
                for key in &inserted {
                    table.remove(key);
                }
                inserted.clear();
            }
            let frame = stack.last_mut().unwrap();
            frame.entered = true;
            frame.inserted = inserted;
        } else if stack.last().unwrap().next_child < children[bi].len() {
            let child = children[bi][stack.last().unwrap().next_child];
            stack.last_mut().unwrap().next_child += 1;
            stack.push(Frame {
                bi: child,
                next_child: 0,
                entered: false,
                inserted: Vec::new(),
            });
        } else {
            let frame = stack.pop().unwrap();
            for key in frame.inserted {
                table.remove(&key);
            }
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::ssa::Terminator;
    use crate::LocalDecl;
    use levitas_core::value::Value;

    #[test]
    fn cses_identical_scalar_ops_within_a_block() {
        let mut f = test_function(vec![Value::int(1)]);
        f.entry = BlockId(0);
        for value in 0..4 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::Truthy(Operand::Const(ConstId(0))),
                    vec![ValueId(0)],
                    1,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Const(ConstId(0))),
                    vec![ValueId(1)],
                    2,
                ),
                test_inst(InstKind::ParamBound(0), vec![ValueId(2)], 3),
                test_inst(InstKind::ParamBound(0), vec![ValueId(3)], 4),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        )];
        f.param_decls = vec![crate::ParamDecl {
            name: "x".into(),
            local: LocalId(0),
            has_default: false,
            default: None,
        }];
        verify_ok(&f);

        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 2);
        assert_eq!(stats.rewritten_uses, 1);
        assert_eq!(f.blocks[0].insts.len(), 2);
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Value(ValueId(0))))
        );
    }

    #[test]
    fn cses_deterministic_scalar_binary_ops_across_blocks() {
        let mut f = test_function(vec![Value::int(4), Value::int(5)]);
        f.entry = BlockId(0);
        for value in 0..5 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        let add = |results: Vec<ValueId>, line: u32| {
            test_inst(
                InstKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Operand::Const(ConstId(0)),
                    rhs: Operand::Const(ConstId(1)),
                },
                results,
                line,
            )
        };
        f.blocks = vec![
            test_block(
                vec![],
                vec![add(vec![ValueId(0)], 1)],
                Terminator::Jump(BlockId(1), vec![]),
            ),
            test_block(
                vec![],
                vec![add(vec![ValueId(1)], 2)],
                Terminator::Return(Some(Operand::Value(ValueId(1)))),
            ),
        ];
        verify_ok(&f);
        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 1);
        assert_eq!(stats.rewritten_uses, 1);
        assert_eq!(
            f.blocks[1].term,
            Terminator::Return(Some(Operand::Value(ValueId(0))))
        );
    }

    #[test]
    fn cse_does_not_merge_signed_zero_constants() {
        let mut f = test_function(vec![Value::float(-0.0), Value::float(0.0)]);
        f.entry = BlockId(0);
        f.annotate_value(ValueId(0), ValueClass::Scalar);
        f.annotate_value(ValueId(1), ValueClass::Scalar);
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::Unary {
                        op: UnaryOp::Neg,
                        value: Operand::Const(ConstId(0)),
                    },
                    vec![ValueId(0)],
                    1,
                ),
                test_inst(
                    InstKind::Unary {
                        op: UnaryOp::Neg,
                        value: Operand::Const(ConstId(1)),
                    },
                    vec![ValueId(1)],
                    2,
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        )];
        verify_ok(&f);
        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 0);
    }

    #[test]
    fn does_not_cse_env_call_or_allocating_ops() {
        let mut f = test_function(vec![Value::int(1), Value::int(2)]);
        f.entry = BlockId(0);
        f.locals = vec![LocalDecl { name: "x".into() }];
        for value in 0..6 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(0)],
                    1,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(1)],
                    2,
                ),
                test_inst(
                    InstKind::Call {
                        callee: Operand::Const(ConstId(0)),
                        args: vec![Operand::Const(ConstId(0))],
                        kwargs: vec![],
                    },
                    vec![ValueId(2)],
                    3,
                ),
                test_inst(
                    InstKind::Call {
                        callee: Operand::Const(ConstId(0)),
                        args: vec![Operand::Const(ConstId(0))],
                        kwargs: vec![],
                    },
                    vec![ValueId(3)],
                    4,
                ),
            ],
            Terminator::Return(None),
        )];
        verify_ok(&f);
        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 0);
        assert_eq!(f.blocks[0].insts.len(), 4);
    }

    #[test]
    fn cses_scalar_ops_across_effecting_barriers() {
        let mut f = test_function(vec![Value::int(3)]);
        f.entry = BlockId(0);
        f.locals = vec![LocalDecl { name: "x".into() }];
        for value in 0..4 {
            f.annotate_value(ValueId(value), ValueClass::Scalar);
        }
        f.blocks = vec![test_block(
            vec![],
            vec![
                test_inst(
                    InstKind::Truthy(Operand::Const(ConstId(0))),
                    vec![ValueId(0)],
                    1,
                ),
                test_inst(
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(LocalId(0)),
                        value: Operand::Const(ConstId(0)),
                    },
                    vec![],
                    2,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Const(ConstId(0))),
                    vec![ValueId(1)],
                    3,
                ),
                test_inst(InstKind::Safepoint, vec![], 4),
                test_inst(
                    InstKind::Truthy(Operand::Const(ConstId(0))),
                    vec![ValueId(2)],
                    5,
                ),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        )];
        verify_ok(&f);
        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 2);
        assert_eq!(f.blocks[0].insts.len(), 3);
        assert!(f.blocks[0].insts.iter().any(|inst| matches!(inst.kind, InstKind::Safepoint)));
    }

    #[test]
    fn does_not_cse_ops_on_linear_operands() {
        let mut f = test_function(vec![]);
        f.entry = BlockId(0);
        f.params = vec![ValueId(0)];
        f.annotate_value(ValueId(0), ValueClass::Owned);
        f.annotate_value(ValueId(1), ValueClass::Scalar);
        f.annotate_value(ValueId(2), ValueClass::Scalar);
        f.blocks = vec![test_block(
            vec![ValueId(0)],
            vec![
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(1)],
                    1,
                ),
                test_inst(
                    InstKind::Truthy(Operand::Value(ValueId(0))),
                    vec![ValueId(2)],
                    2,
                ),
                test_inst(InstKind::Drop(Operand::Value(ValueId(0))), vec![], 2),
            ],
            Terminator::Return(Some(Operand::Value(ValueId(1)))),
        )];
        verify_ok(&f);
        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 0);
        assert_eq!(f.blocks[0].insts.len(), 3);
    }
}
