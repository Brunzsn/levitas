//! SSA-to-LIR lowering plan (frame layout and control-flow prepass).
//!
//! Prepared once from a verified `CFunction` before any LIR is emitted:
//! deterministic frame register assignment, loop/handler/await plans,
//! scalar-local inference, initialized-local dataflow, and resolved pattern
//! descriptors.

use crate::*;
use crate::analysis::*;
use crate::error::LowerError;
use levitas_ir::ssa::{CFunction, InstKind, Terminator};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone)]
pub(crate) struct ParamBoundInfo {
    pub(crate) block: BlockId,
    pub(crate) index: u16,
    pub(crate) line: Line,
    pub(crate) uses: usize,
    pub(crate) branch_condition: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct NextPlan {
    pub(crate) base: Register,
    pub(crate) item: Register,
    pub(crate) next_state: Option<Register>,
    pub(crate) done_label: LabelId,
    pub(crate) then_target: BlockId,
    pub(crate) then_args: Vec<Operand>,
    pub(crate) else_target: BlockId,
    pub(crate) else_args: Vec<Operand>,
    pub(crate) range_next: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct HandlerPlan {
    pub(crate) try_id: LirTryId,
    pub(crate) trampoline: LabelId,
    pub(crate) landing: LabelId,
    pub(crate) param_reg: Register,
    pub(crate) landing_block: BlockId,
}

pub(crate) struct LoweringPlan {
    pub(crate) value_regs: HashMap<ValueId, Register>,
    pub(crate) local_count: Register,
    pub(crate) temp_base: Register,
    pub(crate) copy_scratch_local: Option<LocalId>,
    pub(crate) scratch_base: Register,
    pub(crate) block_labels: Vec<LabelId>,
    pub(crate) labels: Vec<Option<u32>>,
    pub(crate) patterns: Vec<PatternDesc>,
    pub(crate) param_bounds: HashMap<ValueId, ParamBoundInfo>,
    pub(crate) param_bound_branches: HashMap<BlockId, (u16, Line)>,
    pub(crate) iter_loop_bases: HashMap<LocalId, Register>,
    pub(crate) range_loop_bases: HashMap<ValueId, Register>,
    pub(crate) range_state_locals: HashMap<LocalId, Register>,
    pub(crate) range_next_bases: HashMap<(BlockId, usize), Register>,
    pub(crate) next_plans: Vec<NextPlan>,
    pub(crate) block_next_plan: HashMap<BlockId, usize>,
    pub(crate) handlers: BTreeMap<BlockId, HandlerPlan>,
    pub(crate) await_labels: HashMap<BlockId, LabelId>,
    pub(crate) await_spills: HashMap<BlockId, Vec<Register>>,
    pub(crate) block_init_in: Vec<u64>,
    pub(crate) init_words: usize,
    pub(crate) scalar_locals: HashSet<Register>,
}

impl LoweringPlan {
    pub(crate) fn build(function: &CFunction) -> Result<Self, LowerError> {
        if function.entry.index() >= function.blocks.len() {
            // SSA verification should have caught this; render it explicitly.
            return Err(LowerError::SsaVerificationFailed(vec![
                levitas_ir::ssa::VerifyError::EntryBlockOutOfRange(function.entry),
            ]));
        }
        let entry_params = function.blocks[function.entry.index()].params.clone();

        // Entry block parameters are lexical parameter slots when possible.
        let mut value_regs: HashMap<ValueId, Register> = HashMap::new();
        let mut used_local_slots: BTreeSet<u16> = BTreeSet::new();
        let mut entry_param_locals: HashMap<ValueId, LocalId> = HashMap::new();
        for (index, &value) in entry_params.iter().enumerate() {
            let Some(decl) = function.param_decls.get(index) else {
                continue;
            };
            if decl.local.index() < function.locals.len() && used_local_slots.insert(decl.local.0) {
                value_regs.insert(value, decl.local.0);
                entry_param_locals.insert(value, decl.local);
            }
        }

        // Reserve the copy-scratch local only when lowering needs a
        // non-destructive register copy.
        let mut need_scratch = false;
        for block in &function.blocks {
            for inst in &block.insts {
                match &inst.kind {
                    InstKind::Clone(Operand::Value(value))
                        if !entry_param_locals.contains_key(value) =>
                    {
                        need_scratch = true;
                    }
                    InstKind::IterPrepare {
                        iter: Operand::Value(value),
                        ..
                    } if !entry_param_locals.contains_key(value)
                        && function
                            .value_class(*value)
                            .is_none_or(|class| !class.is_linear()) =>
                    {
                        need_scratch = true;
                    }
                    _ => {}
                }
            }
            let mut check_edge_args = |args: &[Operand]| {
                let mut counts: HashMap<ValueId, usize> = HashMap::new();
                for arg in args {
                    if let Operand::Value(value) = arg {
                        if !entry_param_locals.contains_key(value) {
                            *counts.entry(*value).or_insert(0) += 1;
                        }
                    }
                }
                if counts.values().any(|&count| count > 1) {
                    need_scratch = true;
                }
            };
            match &block.term {
                Terminator::Jump(_, args) => check_edge_args(args),
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    check_edge_args(&then_target.1);
                    check_edge_args(&else_target.1);
                }
                Terminator::Switch { cases, default, .. } => {
                    for case in cases {
                        check_edge_args(&case.args);
                    }
                    check_edge_args(&default.1);
                }
                Terminator::Return(_)
                | Terminator::Flow { .. }
                | Terminator::Throw { .. }
                | Terminator::Await { .. }
                | Terminator::Unreachable => {}
            }
        }

        let local_count_u32 = function.locals.len() as u32 + u32::from(need_scratch);
        let local_count =
            u16::try_from(local_count_u32).map_err(|_| LowerError::RegisterOverflow)?;
        let copy_scratch_local = need_scratch.then(|| LocalId(function.locals.len() as u16));

        // Assign one deterministic frame temp register per remaining defined
        // SSA value (ValueId order). Dense seen bits avoid a node allocation
        // per SSA value.
        let mut max_defined: Option<u32> = None;
        for block in &function.blocks {
            for &value in &block.params {
                max_defined = Some(max_defined.map_or(value.0, |max| max.max(value.0)));
            }
            for inst in &block.insts {
                for &value in &inst.results {
                    max_defined = Some(max_defined.map_or(value.0, |max| max.max(value.0)));
                }
            }
        }
        let mut defined_values = vec![false; max_defined.map_or(0, |max| max as usize + 1)];
        for block in &function.blocks {
            for &value in &block.params {
                defined_values[value.index()] = true;
            }
            for inst in &block.insts {
                for &value in &inst.results {
                    defined_values[value.index()] = true;
                }
            }
        }
        let mut next_register = local_count;
        for (index, is_defined) in defined_values.iter().enumerate() {
            if !*is_defined {
                continue;
            }
            let value = ValueId(index as u32);
            if value_regs.contains_key(&value) {
                continue;
            }
            if next_register == u16::MAX {
                return Err(LowerError::RegisterOverflow);
            }
            value_regs.insert(value, next_register);
            next_register += 1;
        }

        // Loop block allocation (4 consecutive registers per iteration loop).
        let mut iter_loop_bases: HashMap<LocalId, Register> = HashMap::new();
        let mut range_loop_bases: HashMap<ValueId, Register> = HashMap::new();
        let mut range_state_locals: HashMap<LocalId, Register> = HashMap::new();
        let mut range_next_bases: HashMap<(BlockId, usize), Register> = HashMap::new();

        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::IterPrepare { slot, .. } = &inst.kind {
                    if !iter_loop_bases.contains_key(slot) {
                        let base = alloc_fixed_block(&mut next_register)?;
                        iter_loop_bases.insert(*slot, base);
                    }
                }
            }
        }
        let mut value_def_kind: HashMap<ValueId, (BlockId, usize)> = HashMap::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            for (ii, inst) in block.insts.iter().enumerate() {
                for &result in &inst.results {
                    value_def_kind.insert(result, (BlockId(bi as u32), ii));
                }
            }
        }
        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::RangePrepare { .. } = &inst.kind {
                    let base = alloc_fixed_block(&mut next_register)?;
                    if let Some(&result) = inst.results.first() {
                        range_loop_bases.insert(result, base);
                    }
                }
            }
        }
        for block in &function.blocks {
            for inst in &block.insts {
                if let InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value: Operand::Value(value),
                } = &inst.kind
                {
                    if let Some(&base) = range_loop_bases.get(value) {
                        range_state_locals.insert(*local, base);
                    }
                }
            }
        }
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            for (ii, inst) in block.insts.iter().enumerate() {
                match &inst.kind {
                    InstKind::IterPrepare { slot, .. } => {
                        if !iter_loop_bases.contains_key(slot) {
                            return Err(LowerError::UnresolvedIterStateSlot { slot: *slot });
                        }
                    }
                    InstKind::IterNext { slot } => {
                        if !iter_loop_bases.contains_key(slot) {
                            return Err(LowerError::UnresolvedIterStateSlot { slot: *slot });
                        }
                    }
                    InstKind::RangeNext { state } => {
                        let Operand::Value(value) = *state else {
                            return Err(LowerError::UnresolvedRangeLoop {
                                block: block_id,
                                value: ValueId(0),
                            });
                        };
                        let base = if let Some(&base) = range_loop_bases.get(&value) {
                            base
                        } else if let Some(&(def_block, def_index)) = value_def_kind.get(&value) {
                            let def_inst = &function.blocks[def_block.index()].insts[def_index];
                            match &def_inst.kind {
                                InstKind::LoadSlot(SlotRef::Local(local)) => {
                                    match range_state_locals.get(local) {
                                        Some(&base) => base,
                                        None => {
                                            return Err(LowerError::UnresolvedRangeLoop {
                                                block: block_id,
                                                value,
                                            });
                                        }
                                    }
                                }
                                _ => {
                                    return Err(LowerError::UnresolvedRangeLoop {
                                        block: block_id,
                                        value,
                                    });
                                }
                            }
                        } else {
                            return Err(LowerError::UnresolvedRangeLoop {
                                block: block_id,
                                value,
                            });
                        };
                        range_next_bases.insert((block_id, ii), base);
                    }
                    _ => {}
                }
            }
        }

        let fixed_max = next_register;
        let temp_base = local_count;

        // Labels for SSA blocks and return/branch targets.
        let mut labels: Vec<Option<u32>> = Vec::new();
        let mut block_labels = Vec::with_capacity(function.blocks.len());
        for _ in &function.blocks {
            block_labels.push(new_label(&mut labels)?);
        }

        // Collect exception handler targets (inst error edges + await error
        // edges) and allocate try-state ids/trampoline labels in BlockId order.
        let mut error_targets: BTreeSet<BlockId> = BTreeSet::new();
        for block in &function.blocks {
            for inst in &block.insts {
                if let Some(target) = inst.error_edge {
                    error_targets.insert(target);
                }
            }
            if let Terminator::Await { error_edge, .. } = &block.term {
                if let Some(target) = error_edge {
                    error_targets.insert(*target);
                }
            }
        }
        let mut handlers = BTreeMap::new();
        for (order, target) in error_targets.into_iter().enumerate() {
            let try_id_u16 = u16::try_from(order).map_err(|_| LowerError::TryIdOverflow)?;
            let try_id = LirTryId(try_id_u16);
            let Some(target_block) = function.blocks.get(target.index()) else {
                return Err(LowerError::SsaVerificationFailed(vec![
                    levitas_ir::ssa::VerifyError::InvalidErrorEdgeTarget {
                        block: BlockId(0),
                        target,
                    },
                ]));
            };
            if target_block.params.len() != 1 {
                return Err(LowerError::BlockParamArityMismatch {
                    block: BlockId(0),
                    target,
                    expected: 1,
                    found: target_block.params.len(),
                });
            }
            let param_value = target_block.params[0];
            let param_reg = *value_regs
                .get(&param_value)
                .ok_or(LowerError::MissingValueRegister(param_value))?;
            let trampoline = new_label(&mut labels)?;
            let landing = block_labels[target.index()];
            handlers.insert(
                target,
                HandlerPlan {
                    try_id,
                    trampoline,
                    landing,
                    param_reg,
                    landing_block: target,
                },
            );
        }

        // Await labels and spill metadata.
        let mut await_labels = HashMap::new();
        let mut await_spills = HashMap::new();
        let has_await = function
            .blocks
            .iter()
            .any(|block| matches!(block.term, Terminator::Await { .. }));
        let live_in = if has_await {
            compute_live_in(&function)
        } else {
            Vec::new()
        };
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            if let Terminator::Await {
                resume, error_edge, ..
            } = &block.term
            {
                let label = new_label(&mut labels)?;
                await_labels.insert(block_id, label);
                let mut live = live_in.get(resume.0.index()).cloned().unwrap_or_default();
                if let Some(target) = error_edge {
                    live.extend(live_in.get(target.index()).into_iter().flatten().copied());
                }
                let mut slots: BTreeSet<Register> = BTreeSet::new();
                for value in live {
                    let class = function.value_class(value).unwrap_or(ValueClass::Scalar);
                    if class.is_linear() {
                        if let Some(&reg) = value_regs.get(&value) {
                            slots.insert(reg);
                        }
                    }
                }
                await_spills.insert(block_id, slots.into_iter().collect());
            }
        }

        // ParamBound use analysis.
        let mut use_counts: HashMap<ValueId, usize> = HashMap::new();
        for block in &function.blocks {
            for inst in &block.insts {
                visit_inst_operands(&inst.kind, &mut |operand| {
                    if let Operand::Value(value) = operand {
                        *use_counts.entry(value).or_insert(0) += 1;
                    }
                });
                visit_pattern_id_operands(&inst.kind, &function.patterns, &mut |operand| {
                    if let Operand::Value(value) = operand {
                        *use_counts.entry(value).or_insert(0) += 1;
                    }
                });
            }
            visit_terminator_operands(&block.term, &mut |operand| {
                if let Operand::Value(value) = operand {
                    *use_counts.entry(value).or_insert(0) += 1;
                }
            });
        }
        let mut param_bounds: HashMap<ValueId, ParamBoundInfo> = HashMap::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            for inst in &block.insts {
                if let InstKind::ParamBound(index) = inst.kind {
                    let Some(&value) = inst.results.first() else {
                        continue;
                    };
                    let uses = use_counts.get(&value).copied().unwrap_or(0);
                    let branch_condition = matches!(
                        &block.term,
                        Terminator::Branch {
                            cond: Operand::Value(cond),
                            ..
                        } if *cond == value
                    );
                    let info = ParamBoundInfo {
                        block: block_id,
                        index,
                        line: inst.line,
                        uses,
                        branch_condition,
                    };
                    if uses > 0 && !(uses == 1 && branch_condition) {
                        return Err(LowerError::UnsupportedParamBoundUse {
                            value,
                            block: block_id,
                        });
                    }
                    param_bounds.insert(value, info);
                }
            }
        }
        let mut param_bound_branches = HashMap::new();
        for info in param_bounds.values() {
            if info.uses == 1 && info.branch_condition {
                param_bound_branches.insert(info.block, (info.index, info.line));
            }
        }

        // Iteration branch plans: IterNext/RangeNext must be the final
        // instruction of a block whose terminator branches on has_next.
        let mut next_plans: Vec<NextPlan> = Vec::new();
        let mut block_next_plan: HashMap<BlockId, usize> = HashMap::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            let block_id = BlockId(bi as u32);
            let Some(last_index) = block.insts.len().checked_sub(1) else {
                continue;
            };
            let inst = &block.insts[last_index];
            let is_iter_next = matches!(inst.kind, InstKind::IterNext { .. });
            let is_range_next = matches!(inst.kind, InstKind::RangeNext { .. });
            if !is_iter_next && !is_range_next {
                continue;
            }
            let (item_value, has_next_value, next_state_value) = match &inst.kind {
                InstKind::IterNext { .. } => {
                    if inst.results.len() != 2 {
                        return Err(LowerError::UnsupportedIterationShape {
                            block: block_id,
                            reason: "IterNext needs item and has_next results",
                        });
                    }
                    (inst.results[0], inst.results[1], None)
                }
                InstKind::RangeNext { .. } => {
                    if inst.results.len() != 3 {
                        return Err(LowerError::UnsupportedIterationShape {
                            block: block_id,
                            reason: "RangeNext needs item, has_next and next_state results",
                        });
                    }
                    (inst.results[0], inst.results[1], Some(inst.results[2]))
                }
                _ => unreachable!(),
            };
            let (has_next_uses, branch_shape) = {
                let mut uses = 0usize;
                for other in &function.blocks {
                    for other_inst in &other.insts {
                        visit_inst_operands(&other_inst.kind, &mut |operand| {
                            if operand == Operand::Value(has_next_value) {
                                uses += 1;
                            }
                        });
                        visit_pattern_id_operands(
                            &other_inst.kind,
                            &function.patterns,
                            &mut |operand| {
                                if operand == Operand::Value(has_next_value) {
                                    uses += 1;
                                }
                            },
                        );
                    }
                    visit_terminator_operands(&other.term, &mut |operand| {
                        if operand == Operand::Value(has_next_value) {
                            uses += 1;
                        }
                    });
                }
                let shape = match &block.term {
                    Terminator::Branch {
                        cond: Operand::Value(cond),
                        then_target,
                        else_target,
                    } if *cond == has_next_value => Some((
                        then_target.0,
                        then_target.1.clone(),
                        else_target.0,
                        else_target.1.clone(),
                    )),
                    _ => None,
                };
                (uses, shape)
            };
            let Some((then_target, then_args, else_target, else_args)) = branch_shape else {
                return Err(LowerError::UnsupportedIterationShape {
                    block: block_id,
                    reason: "iteration must be followed by a direct Branch on has_next",
                });
            };
            if has_next_uses != 1 {
                return Err(LowerError::UnsupportedIterationShape {
                    block: block_id,
                    reason: "has_next result has uses other than the branch condition",
                });
            }
            let item_reg = *value_regs
                .get(&item_value)
                .ok_or(LowerError::MissingValueRegister(item_value))?;
            let next_state = match next_state_value {
                Some(value) => Some(
                    *value_regs
                        .get(&value)
                        .ok_or(LowerError::MissingValueRegister(value))?,
                ),
                None => None,
            };
            let base = match &inst.kind {
                InstKind::IterNext { slot } => *iter_loop_bases
                    .get(slot)
                    .ok_or(LowerError::UnresolvedIterStateSlot { slot: *slot })?,
                InstKind::RangeNext { .. } => *range_next_bases
                    .get(&(block_id, last_index))
                    .ok_or(LowerError::UnresolvedRangeLoop {
                        block: block_id,
                        value: ValueId(0),
                    })?,
                _ => unreachable!(),
            };
            let done_label = if else_args.is_empty() {
                block_labels[else_target.index()]
            } else {
                new_label(&mut labels)?
            };
            let plan = NextPlan {
                base,
                item: item_reg,
                next_state,
                done_label,
                then_target,
                then_args,
                else_target,
                else_args,
                range_next: is_range_next,
            };
            let plan_index = next_plans.len();
            next_plans.push(plan);
            block_next_plan.insert(block_id, plan_index);
        }

        let init_words = function.locals.len().div_ceil(64).max(1);
        let block_init_in = compute_block_initialized_locals(&function, init_words);

        // Convert patterns with register/slot bindings resolved.
        let mut patterns = Vec::with_capacity(function.patterns.len());
        for pattern in &function.patterns {
            patterns.push(convert_pattern(pattern, &value_regs)?);
        }

        let scalar_locals = infer_scalar_local_registers(&function);
        Ok(Self {
            value_regs,
            local_count,
            temp_base,
            copy_scratch_local,
            scratch_base: fixed_max,
            block_labels,
            labels,
            patterns,
            param_bounds,
            param_bound_branches,
            iter_loop_bases,
            range_loop_bases,
            range_state_locals,
            range_next_bases,
            next_plans,
            block_next_plan,
            handlers,
            await_labels,
            await_spills,
            block_init_in,
            init_words,
            scalar_locals,
        })
    }
}

pub(crate) fn new_label(labels: &mut Vec<Option<u32>>) -> Result<LabelId, LowerError> {
    let index = u32::try_from(labels.len()).map_err(|_| LowerError::DescriptorOverflow)?;
    labels.push(None);
    Ok(LabelId(index))
}

pub(crate) fn alloc_fixed_block(next_register: &mut Register) -> Result<Register, LowerError> {
    if (*next_register as u32) + 4 > u16::MAX as u32 {
        return Err(LowerError::RegisterOverflow);
    }
    let base = *next_register;
    *next_register += 4;
    Ok(base)
}
