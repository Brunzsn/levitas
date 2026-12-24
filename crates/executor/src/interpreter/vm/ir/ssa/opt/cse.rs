//! Intra-block CSE/GVN for pure scalar SSA operations.
//!
//! Only variants that are `Pure` (no observable effect, cannot error, do not
//! allocate, and do not touch environment state) with a single `Scalar`
//! result are candidates. All operands must be constants or `Scalar` values,
//! so eliminating a duplicate cannot alter linear ownership (`Clone`/`Drop`),
//! cleanup, or safepoint behavior.
//!
//! Every non-candidate instruction is an ordering barrier that clears the
//! local value table: effecting, erroring, allocating, environment, call,
//! ownership, and marker instructions are never CSE'd and no expression is
//! merged across them.

use super::super::{CFunction, Inst, InstKind};
use super::super::super::*;
use super::util;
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

fn cse_key(function: &CFunction, inst: &Inst) -> Option<CseKey> {
    if inst.error_edge.is_some() {
        return None;
    }
    if !inst.kind.effects().is_pure() {
        return None;
    }
    if inst.results.len() != 1 || inst.kind.result_count() != 1 {
        return None;
    }
    if function.value_class(inst.results[0]) != Some(ValueClass::Scalar) {
        return None;
    }
    match &inst.kind {
        InstKind::Const(const_id) => Some(CseKey::Const(*const_id)),
        InstKind::ParamBound(index) => Some(CseKey::ParamBound(*index)),
        InstKind::Truthy(operand)
            if util::operand_is_non_linear(function, *operand) =>
        {
            Some(CseKey::Truthy(*operand))
        }
        InstKind::TestPattern { pattern, value }
            if util::operand_is_non_linear(function, *value)
                && pattern_operands_non_linear(function, *pattern) =>
        {
            Some(CseKey::TestPattern {
                pattern: *pattern,
                value: *value,
            })
        }
        _ => None,
    }
}

/// Run intra-block CSE for pure scalar operations. Returns the number of
/// eliminated duplicate instructions and rewritten uses.
pub fn cse_function(function: &mut CFunction) -> CseStats {
    let mut stats = CseStats::default();
    let pattern_values = util::pattern_referenced_values(function);
    for bi in 0..function.blocks.len() {
        let mut table: HashMap<CseKey, ValueId> = HashMap::new();
        let mut index = 0usize;
        while index < function.blocks[bi].insts.len() {
            let (key, result) = {
                let inst = &function.blocks[bi].insts[index];
                match cse_key(function, inst) {
                    Some(key) => (key, inst.results[0]),
                    None => {
                        // Ordering barrier: never CSE across effects,
                        // ownership operations, markers, or erroring ops.
                        table.clear();
                        index += 1;
                        continue;
                    }
                }
            };
            if pattern_values.contains(&result) {
                // Pattern table metadata references this result; keep its
                // definition, but allow later duplicates to reuse it.
                table.entry(key).or_insert(result);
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
                table.insert(key, result);
                index += 1;
            }
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::interpreter::vm::ir::ssa::Terminator;
    use crate::interpreter::vm::ir::LocalDecl;
    use levitas_core::value::Value;

    #[test]
    fn cses_identical_pure_scalar_ops_within_a_block() {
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
        f.param_decls = vec![crate::interpreter::vm::ir::ParamDecl {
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
    fn does_not_cse_erroring_env_call_or_allocating_ops() {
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
                    InstKind::Binary {
                        op: levitas_core::ops::BinaryOp::Add,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    vec![ValueId(0)],
                    1,
                ),
                test_inst(
                    InstKind::Binary {
                        op: levitas_core::ops::BinaryOp::Add,
                        lhs: Operand::Const(ConstId(0)),
                        rhs: Operand::Const(ConstId(1)),
                    },
                    vec![ValueId(1)],
                    2,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(2)],
                    3,
                ),
                test_inst(
                    InstKind::LoadSlot(SlotRef::Local(LocalId(0))),
                    vec![ValueId(3)],
                    4,
                ),
                test_inst(
                    InstKind::Call {
                        callee: Operand::Const(ConstId(0)),
                        args: vec![Operand::Const(ConstId(0))],
                        kwargs: vec![],
                    },
                    vec![ValueId(4)],
                    5,
                ),
                test_inst(
                    InstKind::Call {
                        callee: Operand::Const(ConstId(0)),
                        args: vec![Operand::Const(ConstId(0))],
                        kwargs: vec![],
                    },
                    vec![ValueId(5)],
                    6,
                ),
            ],
            Terminator::Return(None),
        )];
        verify_ok(&f);
        let stats = cse_function(&mut f);
        verify_ok(&f);
        assert_eq!(stats.eliminated_insts, 0);
        assert_eq!(f.blocks[0].insts.len(), 6);
    }

    #[test]
    fn does_not_cse_across_barriers() {
        let mut f = test_function(vec![Value::int(3)]);
        f.entry = BlockId(0);
        f.locals = vec![LocalDecl { name: "x".into() }];
        for value in 0..3 {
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
        assert_eq!(stats.eliminated_insts, 0);
        assert_eq!(f.blocks[0].insts.len(), 5);
    }

    #[test]
    fn does_not_cse_pure_ops_on_linear_operands() {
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