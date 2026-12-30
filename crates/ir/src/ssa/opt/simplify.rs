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

use super::super::{Block, CFunction, Inst, InstKind, Terminator};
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
    pub clone_drops_folded: usize,
    pub propagated_branch_values: usize,
    pub dead_const_drops: usize,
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
            || self.clone_drops_folded != 0
            || self.propagated_branch_values != 0
            || self.dead_const_drops != 0
    }

    pub fn add(&mut self, other: Self) {
        self.constants_folded += other.constants_folded;
        self.constant_uses_propagated += other.constant_uses_propagated;
        self.scalar_params_forwarded += other.scalar_params_forwarded;
        self.truthy_eliminated += other.truthy_eliminated;
        self.branches_simplified += other.branches_simplified;
        self.dead_insts_removed += other.dead_insts_removed;
        self.unreachable_blocks_removed += other.unreachable_blocks_removed;
        self.clone_drops_folded += other.clone_drops_folded;
        self.propagated_branch_values += other.propagated_branch_values;
        self.dead_const_drops += other.dead_const_drops;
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

        let known_bools = collect_known_bool_values(function);
        iteration.truthy_eliminated = simplify_truthy_values(function, &known_bools);
        iteration.propagated_branch_values =
            propagate_bool_branch_values(function, &known_bools);
        iteration.branches_simplified =
            simplify_branches(function) + simplify_not_branches(function);
        iteration.dead_insts_removed += remove_redundant_construct_checks(function);
        iteration.unreachable_blocks_removed = cfg::prune_unreachable(function);
        iteration.scalar_params_forwarded = cfg::forward_scalar_block_params(function);
        iteration.dead_insts_removed = eliminate_dead_pure_insts(function);
        iteration.dead_insts_removed += forward_adjacent_local_store_loads(function);
        iteration.dead_insts_removed += forward_branch_temp_stores(function);
        iteration.clone_drops_folded = fold_clone_drop(function);
        iteration.dead_const_drops = fold_dead_const_drops(function);
        iteration.truthy_eliminated += unfold_scalar_branch_truthy(function);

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

    // A scalar block parameter is known boolean when every explicit incoming
    // argument is a known boolean (or the parameter itself on a loop
    // back-edge). Implicit error/await edges have fixed contracts and are
    // never inferred here.
    let implicit = implicit_incoming_blocks(function);
    let entry = function.entry.index();
    let mut candidates: HashSet<ValueId> = HashSet::new();
    for (bi, block) in function.blocks.iter().enumerate() {
        if bi == entry || implicit.get(bi).copied().unwrap_or(true) {
            continue;
        }
        for &param in &block.params {
            if function.value_class(param) == Some(ValueClass::Scalar) {
                candidates.insert(param);
            }
        }
    }
    if candidates.is_empty() {
        return values;
    }
    let mut incoming: Vec<Vec<Vec<Operand>>> = function
        .blocks
        .iter()
        .map(|block| vec![Vec::new(); block.params.len()])
        .collect();
    let record = |incoming: &mut Vec<Vec<Vec<Operand>>>,
                  target: BlockId,
                  args: &[Operand]| {
        if let Some(slots) = incoming.get_mut(target.index()) {
            for (pi, slot) in slots.iter_mut().enumerate() {
                if let Some(&arg) = args.get(pi) {
                    slot.push(arg);
                }
            }
        }
    };
    for block in &function.blocks {
        match &block.term {
            Terminator::Jump(target, args) => record(&mut incoming, *target, args),
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                record(&mut incoming, then_target.0, &then_target.1);
                record(&mut incoming, else_target.0, &else_target.1);
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    record(&mut incoming, case.target, &case.args);
                }
                record(&mut incoming, default.0, &default.1);
            }
            Terminator::Return(_)
            | Terminator::Flow { .. }
            | Terminator::Throw { .. }
            | Terminator::Await { .. }
            | Terminator::Unreachable => {}
        }
    }
    loop {
        let mut remove = Vec::new();
        for (bi, block) in function.blocks.iter().enumerate() {
            for (pi, &param) in block.params.iter().enumerate() {
                if !candidates.contains(&param) {
                    continue;
                }
                let args = &incoming[bi][pi];
                let has_base = args.iter().any(|&arg| arg != Operand::Value(param));
                let all_bool = !args.is_empty()
                    && has_base
                    && args.iter().all(|&arg| match arg {
                        Operand::Const(id) => function
                            .constants
                            .get(id.index())
                            .is_some_and(|value| matches!(value, Value::Bool(_))),
                        Operand::Value(value) => {
                            values.contains(&value) || candidates.contains(&value)
                        }
                    });
                if !all_bool {
                    remove.push(param);
                }
            }
        }
        if remove.is_empty() {
            break;
        }
        for value in remove {
            candidates.remove(&value);
        }
    }
    values.extend(candidates);
    values
}

/// `Truthy(v)` where `v` is already a `Bool` value is identical to `v`.
fn simplify_truthy_values(
    function: &mut CFunction,
    known_bools: &HashSet<ValueId>,
) -> usize {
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


fn implicit_incoming_blocks(function: &CFunction) -> Vec<bool> {
    let n = function.blocks.len();
    let mut implicit = vec![false; n];
    for block in &function.blocks {
        for inst in &block.insts {
            if let Some(target) = inst.error_edge {
                if let Some(flag) = implicit.get_mut(target.index()) {
                    *flag = true;
                }
            }
        }
        if let Terminator::Await {
            resume, error_edge, ..
        } = &block.term
        {
            if let Some(flag) = implicit.get_mut(resume.0.index()) {
                *flag = true;
            }
            if let Some(target) = error_edge {
                if let Some(flag) = implicit.get_mut(target.index()) {
                    *flag = true;
                }
            }
        }
    }
    implicit
}

/// Blocks reachable from entry without traversing the blocked block.
/// A block is dominated by `blocked` iff it is unreachable this way.
fn reachable_without_block(function: &CFunction, blocked: usize) -> Vec<bool> {
    let n = function.blocks.len();
    let mut seen = vec![false; n];
    let entry = function.entry.index();
    if entry >= n || entry == blocked {
        return seen;
    }
    let mut stack = vec![entry];
    while let Some(bi) = stack.pop() {
        if bi >= n || bi == blocked || seen[bi] {
            continue;
        }
        seen[bi] = true;
        let block = &function.blocks[bi];
        let mut push = |target: BlockId| {
            if target.index() < n && !seen[target.index()] {
                stack.push(target.index());
            }
        };
        match &block.term {
            Terminator::Jump(t, _) => push(*t),
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                push(then_target.0);
                push(else_target.0);
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    push(case.target);
                }
                push(default.0);
            }
            Terminator::Await {
                resume, error_edge, ..
            } => {
                push(resume.0);
                if let Some(t) = error_edge {
                    push(*t);
                }
            }
            _ => {}
        }
        for inst in &block.insts {
            if let Some(t) = inst.error_edge {
                push(t);
            }
        }
    }
    seen
}

fn intern_bool_const(function: &mut CFunction, value: bool) -> ConstId {
    if let Some(index) = function
        .constants
        .iter()
        .position(|constant| matches!(constant, Value::Bool(flag) if *flag == value))
    {
        return ConstId(index as u32);
    }
    let id = ConstId(function.constants.len() as u32);
    function.constants.push(Value::Bool(value));
    id
}

/// Propagate a known-boolean block-parameter branch condition into branch
/// successors that have a single predecessor (the branching block). On the
/// taken then/else edge the parameter is exactly true/false, so dominated
/// uses can be replaced with that constant. This exposes foldable conditions
/// in match/if decision chains and lets existing CFG threading remove the
/// now-redundant branch blocks.
fn propagate_bool_branch_values(
    function: &mut CFunction,
    known_bools: &HashSet<ValueId>,
) -> usize {
    if known_bools.is_empty() {
        return 0;
    }
    let n = function.blocks.len();
    let has_candidate_branch = function.blocks.iter().any(|block| {
        matches!(
            &block.term,
            Terminator::Branch {
                cond: Operand::Value(param),
                then_target,
                else_target,
            } if then_target.0 != else_target.0
                && block.params.contains(param)
                && function.value_class(*param) == Some(ValueClass::Scalar)
                && known_bools.contains(param)
        )
    });
    if !has_candidate_branch {
        return 0;
    }
    let pattern_values = util::pattern_referenced_values(function);
    let implicit = implicit_incoming_blocks(function);
    let entry = function.entry.index();
    let mut rewritten_total = 0usize;

    // Precompute explicit predecessor edge counts/owners in one pass instead
    // of scanning every terminator for each candidate branch.
    let mut pred_count = vec![0usize; n];
    let mut pred_block = vec![usize::MAX; n];
    let mut record_pred = |target: BlockId, from: usize| {
        let tid = target.index();
        if tid < n {
            pred_count[tid] += 1;
            if pred_count[tid] == 1 {
                pred_block[tid] = from;
            } else {
                pred_block[tid] = usize::MAX;
            }
        }
    };
    for (bi, block) in function.blocks.iter().enumerate() {
        match &block.term {
            Terminator::Jump(next, _) => record_pred(*next, bi),
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                record_pred(then_target.0, bi);
                record_pred(else_target.0, bi);
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    record_pred(case.target, bi);
                }
                record_pred(default.0, bi);
            }
            _ => {}
        }
    }

    let mut true_const: Option<ConstId> = None;
    let mut false_const: Option<ConstId> = None;

    for bi in 0..n {
        let branch = match &function.blocks[bi].term {
            Terminator::Branch {
                cond: Operand::Value(param),
                then_target,
                else_target,
            } => (*param, then_target.0, else_target.0),
            _ => continue,
        };
        let (param, then_target, else_target) = branch;
        if then_target == else_target {
            continue;
        }
        if !function.blocks[bi].params.contains(&param)
            || function.value_class(param) != Some(ValueClass::Scalar)
            || !known_bools.contains(&param)
            || pattern_values.contains(&param)
        {
            continue;
        }
        for (target, is_true) in [(then_target, true), (else_target, false)] {
            let tid = target.index();
            if tid >= n || tid == bi || tid == entry || implicit[tid] {
                continue;
            }
            if pred_count[tid] != 1 || pred_block[tid] != bi {
                continue;
            }
            // A target that dominates the branch block would make the
            // substitution path-unsound across the loop back-edge.
            let reachable = reachable_without_block(function, tid);
            if !reachable[bi] {
                continue;
            }
            let const_id = if is_true {
                if let Some(id) = true_const {
                    id
                } else {
                    let id = intern_bool_const(function, true);
                    true_const = Some(id);
                    id
                }
            } else if let Some(id) = false_const {
                id
            } else {
                let id = intern_bool_const(function, false);
                false_const = Some(id);
                id
            };
            let dominated: Vec<usize> = (0..n)
                .filter(|&d| d != bi && !reachable[d])
                .collect();
            if dominated.is_empty() {
                continue;
            }
            let from = Operand::Value(param);
            let to = Operand::Const(const_id);
            let mut rewritten = 0usize;
            for d in dominated {
                let block = &mut function.blocks[d];
                for inst in &mut block.insts {
                    util::map_inst_operands(&mut inst.kind, |operand| {
                        if operand == from {
                            rewritten += 1;
                            to
                        } else {
                            operand
                        }
                    });
                }
                util::map_terminator_operands(&mut block.term, |operand| {
                    if operand == from {
                        rewritten += 1;
                        to
                    } else {
                        operand
                    }
                });
            }
            rewritten_total += rewritten;
        }
    }
    rewritten_total
}

fn is_inert_constant_value(value: &Value) -> bool {
    matches!(
        value,
        Value::Str(_)
            | Value::Bytes(_)
            | Value::List(_)
            | Value::Map(_)
            | Value::VmFunction(_)
            | Value::EnumType(_)
            | Value::EnumValue(_)
            | Value::RecordType(_)
            | Value::Record(_)
            | Value::Error(_)
    )
}

/// Remove dead Const + Drop pairs for inert owned constants. Folding
/// nested literals can leave unused constant materializations behind; a
/// constant clone that is immediately dropped has no observable effect.
fn fold_dead_const_drops(function: &mut CFunction) -> usize {
    let mut has_const = false;
    let mut has_drop = false;
    for block in &function.blocks {
        for inst in &block.insts {
            match inst.kind {
                InstKind::Const(_) => has_const = true,
                InstKind::Drop(_) => has_drop = true,
                _ => {}
            }
            if has_const && has_drop {
                break;
            }
        }
        if has_const && has_drop {
            break;
        }
    }
    if !has_const || !has_drop {
        return 0;
    }
    let uses = compute_use_counts(function);
    // Index unique non-error Drop sites by value once; repeated drops are
    // ambiguous and deliberately skipped, matching the single-candidate rule.
    let mut drop_sites: HashMap<ValueId, Option<(usize, usize)>> = HashMap::new();
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            if let InstKind::Drop(Operand::Value(value)) = &inst.kind {
                if inst.error_edge.is_none() {
                    match drop_sites.get_mut(value) {
                        Some(slot) => *slot = None,
                        None => {
                            drop_sites.insert(*value, Some((bi, ii)));
                        }
                    }
                }
            }
        }
    }
    let mut removals: Vec<(usize, usize)> = Vec::new();
    for (bi, block) in function.blocks.iter().enumerate() {
        for (ii, inst) in block.insts.iter().enumerate() {
            let InstKind::Const(const_id) = &inst.kind else {
                continue;
            };
            if inst.results.len() != 1 || inst.error_edge.is_some() {
                continue;
            }
            let result = inst.results[0];
            if function.value_class(result) == Some(ValueClass::Scalar) {
                continue;
            }
            let Some(value) = function.constants.get(const_id.index()) else {
                continue;
            };
            if !is_inert_constant_value(value) {
                continue;
            }
            if uses.get(&result).copied().unwrap_or(0) != 1 {
                continue;
            }
            let Some(Some((dbi, dii))) = drop_sites.get(&result) else {
                continue;
            };
            removals.push((bi, ii));
            removals.push((*dbi, *dii));
        }
    }
    if removals.is_empty() {
        return 0;
    }
    let removed = removals.len() / 2;
    removals.sort_unstable_by(|a, b| b.cmp(a));
    let mut last: Option<(usize, usize)> = None;
    for (bi, ii) in removals {
        if last == Some((bi, ii)) {
            continue;
        }
        last = Some((bi, ii));
        function.blocks[bi].insts.remove(ii);
    }
    removed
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

/// Fold an ownership-repair clone immediately followed by the original's
/// drop into direct ownership transfer:
/// `r = Clone(v); Drop(v); ... uses(r)` where `r` is only used later in the
/// same block and all other uses of `v` are earlier in that block. The clone
/// and drop cancel; `v` flows directly into `r`'s consumers.
fn fold_clone_drop(function: &mut CFunction) -> usize {
    let pattern_values = util::pattern_referenced_values(function);
    let mut folded = 0usize;
    let n = function.blocks.len();
    for bi in 0..n {
        let mut index = 0usize;
        while index + 1 < function.blocks[bi].insts.len() {
            let candidate = {
                let insts = &function.blocks[bi].insts;
                match (&insts[index].kind, &insts[index + 1].kind) {
                    (
                        InstKind::Clone(Operand::Value(v)),
                        InstKind::Drop(Operand::Value(dropped)),
                    ) if insts[index].results.len() == 1 && v == dropped => {
                        Some((insts[index].results[0], *v))
                    }
                    _ => None,
                }
            };
            let Some((r, v)) = candidate else {
                index += 1;
                continue;
            };
            let class = function.value_class(v);
            if !matches!(class, Some(ValueClass::Owned) | Some(ValueClass::Unknown))
                || pattern_values.contains(&r)
                || pattern_values.contains(&v)
            {
                index += 1;
                continue;
            }
            // Validate use positions on the whole function.
            let mut ok = true;
            let mut r_uses = 0usize;
            for (other_bi, block) in function.blocks.iter().enumerate() {
                for (ii, inst) in block.insts.iter().enumerate() {
                    let mut check_operand = |operand: Operand| {
                        if operand == Operand::Value(r) {
                            if other_bi != bi || ii <= index + 1 {
                                ok = false;
                            } else {
                                r_uses += 1;
                            }
                        }
                        if operand == Operand::Value(v)
                            && !(other_bi == bi
                                && (ii == index || ii == index + 1))
                        {
                            if other_bi != bi || ii >= index {
                                ok = false;
                            }
                        }
                    };
                    util::visit_inst_operands(&inst.kind, &mut check_operand);
                }
                util::visit_terminator_operands(&block.term, &mut |operand| {
                    if operand == Operand::Value(r) || operand == Operand::Value(v) {
                        ok = false;
                    }
                });
            }
            if !ok || r_uses == 0 {
                index += 1;
                continue;
            }
            util::substitute_single_operand(function, r, Operand::Value(v));
            function.blocks[bi].insts.drain(index..index + 2);
            folded += 1;
        }
    }
    folded
}

fn simplify_self_slot(function: &CFunction) -> Option<LocalId> {
    if !function.is_function
        || function.name.is_empty()
        || function.name == "<function>"
        || function.name == "<module>"
    {
        return None;
    }
    function
        .locals
        .first()
        .is_some_and(|local| local.name == function.name)
        .then_some(LocalId(0))
}

/// Compiler-generated hidden temporary locals are named `<...>` (for
/// example `<temp:3:match>`); source identifiers never start with `<`.
/// Only such temporaries may have their stores elided, since a source
/// local's binding must stay live for its full scope even after its last
/// load (drop and GC timing are observable).
fn is_hidden_temp_local(function: &CFunction, local: LocalId) -> bool {
    function
        .locals
        .get(local.index())
        .is_some_and(|decl| decl.name.starts_with('<'))
}

fn collect_pattern_locals_for_simplify(pattern: &Pattern, locals: &mut HashSet<LocalId>) {
    match pattern {
        Pattern::Bind(ValueTarget::Local(local)) => {
            locals.insert(*local);
        }
        Pattern::List(items) => {
            for item in items {
                collect_pattern_locals_for_simplify(item, locals);
            }
        }
        Pattern::Variant {
            root, fields, ..
        } => {
            if let PatternHeadRoot::Slot(SlotRef::Local(local)) = root {
                locals.insert(*local);
            }
            for (_, field) in fields {
                collect_pattern_locals_for_simplify(field, locals);
            }
        }
        _ => {}
    }
}

/// Eliminate hidden copy locals of the form
/// `StoreSlot l = v; x = LoadSlot l` (adjacent in one block) where `l` is
/// never captured, bound by a live pattern, or used as a place, and has no
/// other load or non-clear store in the function.
fn forward_adjacent_local_store_loads(function: &mut CFunction) -> usize {
    let mut removed_total = 0usize;
    let pattern_values = util::pattern_referenced_values(function);
    let self_slot = simplify_self_slot(function);
    'restart: loop {
        let n_locals = function.locals.len();
        let mut excluded = vec![false; n_locals];
        if let Some(slot) = self_slot {
            if slot.index() < n_locals {
                excluded[slot.index()] = true;
            }
        }
        for local in &function.captured_locals {
            if local.index() < n_locals {
                excluded[local.index()] = true;
            }
        }
        struct Info {
            stores: Vec<(usize, usize, Operand)>,
            loads: Vec<(usize, usize, ValueId)>,
        }
        let mut infos: Vec<Info> = (0..n_locals)
            .map(|_| Info {
                stores: Vec::new(),
                loads: Vec::new(),
            })
            .collect();
        for (bi, block) in function.blocks.iter().enumerate() {
            for (ii, inst) in block.insts.iter().enumerate() {
                match &inst.kind {
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(local),
                        value,
                    } => {
                        if local.index() < n_locals {
                            infos[local.index()].stores.push((bi, ii, *value));
                        }
                    }
                    InstKind::StoreSlot { .. } => {}
                    InstKind::AssignPlace { place, .. } => {
                        if let SlotRef::Local(local) = place.root {
                            if local.index() < n_locals {
                                excluded[local.index()] = true;
                            }
                        }
                    }
                    InstKind::MethodCall {
                        receiver: MethodReceiver::Place(place),
                        ..
                    } => {
                        if let SlotRef::Local(local) = place.root {
                            if local.index() < n_locals {
                                excluded[local.index()] = true;
                            }
                        }
                    }
                    InstKind::IterPrepare { slot, .. } | InstKind::IterNext { slot } => {
                        if slot.index() < n_locals {
                            excluded[slot.index()] = true;
                        }
                    }
                    InstKind::LoadSlot(SlotRef::Local(local)) => {
                        if local.index() < n_locals {
                            if inst.results.len() == 1 {
                                infos[local.index()]
                                    .loads
                                    .push((bi, ii, inst.results[0]));
                            } else {
                                excluded[local.index()] = true;
                            }
                        }
                    }
                    InstKind::TestPattern { pattern, .. }
                    | InstKind::BindPattern { pattern, .. } => {
                        if let Some(pattern) = function.patterns.get(pattern.index()) {
                            let mut locals = HashSet::new();
                            collect_pattern_locals_for_simplify(pattern, &mut locals);
                            for local in locals {
                                if local.index() < n_locals {
                                    excluded[local.index()] = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut candidate: Option<(ValueId, Operand, Vec<(usize, usize)>)> = None;
        for local in 0..n_locals {
            if excluded[local] || !is_hidden_temp_local(function, LocalId(local as u16)) {
                continue;
            }
            let info = &infos[local];
            if info.loads.len() != 1 {
                continue;
            }
            let mut non_clear = Vec::new();
            let mut clears = Vec::new();
            for &(bi, ii, value) in &info.stores {
                let is_none = match value {
                    Operand::Const(id) => function
                        .constants
                        .get(id.index())
                        .is_some_and(|v| matches!(v, Value::None)),
                    Operand::Value(_) => false,
                };
                if is_none {
                    clears.push((bi, ii));
                } else {
                    non_clear.push((bi, ii, value));
                }
            }
            if non_clear.len() != 1 {
                continue;
            }
            let (store_bi, store_ii, value) = non_clear[0];
            let (load_bi, load_ii, result) = info.loads[0];
            if store_bi != load_bi || load_ii != store_ii + 1 {
                continue;
            }
            if pattern_values.contains(&result) {
                continue;
            }
            if matches!(value, Operand::Const(_))
                && function.value_class(result) != Some(ValueClass::Scalar)
            {
                continue;
            }
            let mut removals = vec![(store_bi, store_ii), (load_bi, load_ii)];
            removals.extend(clears);
            candidate = Some((result, value, removals));
            break;
        }
        let Some((result, value, mut positions)) = candidate else {
            break;
        };
        util::substitute_single_operand(function, result, value);
        positions.sort_unstable_by(|a, b| b.cmp(a));
        positions.dedup();
        for (bi, ii) in positions {
            if bi < function.blocks.len() && ii < function.blocks[bi].insts.len() {
                function.blocks[bi].insts.remove(ii);
                removed_total += 1;
            }
        }
        continue 'restart;
    }
    removed_total
}

fn collect_all_referenced_pattern_locals(function: &CFunction) -> HashSet<LocalId> {
    let mut locals = HashSet::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if let InstKind::TestPattern { pattern, .. }
            | InstKind::BindPattern { pattern, .. } = &inst.kind
            {
                if let Some(pattern) = function.patterns.get(pattern.index()) {
                    collect_pattern_locals_for_simplify(pattern, &mut locals);
                }
            }
        }
    }
    locals
}

fn is_none_const(function: &CFunction, id: ConstId) -> bool {
    function
        .constants
        .get(id.index())
        .is_some_and(|value| matches!(value, Value::None))
}

/// Fold an if-expression-style branch temp:
///   preds: `StoreSlot tmp = value; Jump(join)`
///   join:  `x = LoadSlot tmp; StoreSlot tmp = none; StoreSlot dst = x`
/// into directly storing each predecessor value into `dst` and removing the
/// join copy. Requires `tmp` to have no other accesses, `x` no other uses,
/// and `dst` not read until its original store site.
fn forward_branch_temp_stores(function: &mut CFunction) -> usize {
    let mut folded = 0usize;
    let pattern_values = util::pattern_referenced_values(function);
    let self_slot = simplify_self_slot(function);
    'restart: loop {
        let n = function.blocks.len();
        let n_locals = function.locals.len();
        let mut forbidden = collect_all_referenced_pattern_locals(function);
        if let Some(slot) = self_slot {
            forbidden.insert(slot);
        }
        for local in &function.captured_locals {
            forbidden.insert(*local);
        }
        let implicit = {
            let mut flags = vec![false; n];
            for block in &function.blocks {
                for inst in &block.insts {
                    if let Some(target) = inst.error_edge {
                        if let Some(flag) = flags.get_mut(target.index()) {
                            *flag = true;
                        }
                    }
                }
                if let Terminator::Await {
                    resume, error_edge, ..
                } = &block.term
                {
                    if let Some(flag) = flags.get_mut(resume.0.index()) {
                        *flag = true;
                    }
                    if let Some(target) = error_edge {
                        if let Some(flag) = flags.get_mut(target.index()) {
                            *flag = true;
                        }
                    }
                }
            }
            flags
        };
        let mut candidate = None;
        'blocks: for bi in 0..n {
            if bi == function.entry.index() || implicit[bi] {
                continue;
            }
            let block = &function.blocks[bi];
            if !block.params.is_empty() || block.insts.len() < 3 {
                continue;
            }
            let (tmp_local, x) = match (&block.insts[0].kind, block.insts[0].results.len()) {
                (InstKind::LoadSlot(SlotRef::Local(local)), 1) => {
                    (*local, block.insts[0].results[0])
                }
                _ => continue,
            };
            if tmp_local.index() >= n_locals
                || forbidden.contains(&tmp_local)
                || !is_hidden_temp_local(function, tmp_local)
            {
                continue;
            }
            let clear_ok = matches!(
                &block.insts[1].kind,
                InstKind::StoreSlot {
                    slot: SlotRef::Local(local),
                    value: Operand::Const(id),
                } if *local == tmp_local && is_none_const(function, *id)
            );
            if !clear_ok {
                continue;
            }
            let dst_local = match &block.insts[2].kind {
                InstKind::StoreSlot {
                    slot: SlotRef::Local(dst),
                    value: Operand::Value(value),
                } if *value == x && *dst != tmp_local => *dst,
                _ => continue,
            };
            if dst_local.index() >= n_locals || forbidden.contains(&dst_local) {
                continue;
            }
            if pattern_values.contains(&x) {
                continue;
            }
            // Collect explicit predecessors of this join.
            let mut pred_blocks: Vec<usize> = Vec::new();
            for (source, source_block) in function.blocks.iter().enumerate() {
                match &source_block.term {
                    Terminator::Jump(target, args) if *target == BlockId(bi as u32) && args.is_empty() => {
                        pred_blocks.push(source);
                    }
                    Terminator::Branch {
                        then_target,
                        else_target,
                        ..
                    } => {
                        if (then_target.0 == BlockId(bi as u32) && !then_target.1.is_empty())
                            || (else_target.0 == BlockId(bi as u32) && !else_target.1.is_empty())
                        {
                            continue 'blocks;
                        }
                        if then_target.0 == BlockId(bi as u32)
                            || else_target.0 == BlockId(bi as u32)
                        {
                            // A conditional predecessor cannot be rewritten
                            // unconditionally without touching other paths.
                            continue 'blocks;
                        }
                    }
                    Terminator::Switch { cases, default, .. } => {
                        if default.0 == BlockId(bi as u32)
                            || cases.iter().any(|case| case.target == BlockId(bi as u32))
                        {
                            continue 'blocks;
                        }
                    }
                    Terminator::Await {
                        resume, error_edge, ..
                    } => {
                        if resume.0 == BlockId(bi as u32)
                            || error_edge.is_some_and(|t| t == BlockId(bi as u32))
                        {
                            continue 'blocks;
                        }
                    }
                    _ => {}
                }
            }
            if pred_blocks.is_empty() {
                continue;
            }
            // Count every use of x across the function.
            let x_target = Operand::Value(x);
            let mut x_uses = 0usize;
            for (other_bi, other_block) in function.blocks.iter().enumerate() {
                for (ii, inst) in other_block.insts.iter().enumerate() {
                    if other_bi == bi && ii == 2 {
                        continue;
                    }
                    util::visit_inst_operands(&inst.kind, |operand| {
                        if operand == x_target {
                            x_uses += 1;
                        }
                    });
                    util::visit_inst_pattern_operands(
                        &inst.kind,
                        &function.patterns,
                        |operand| {
                            if operand == x_target {
                                x_uses += 1;
                            }
                        },
                    );
                }
                util::visit_terminator_operands(&other_block.term, |operand| {
                    if operand == x_target {
                        x_uses += 1;
                    }
                });
            }
            if x_uses != 0 {
                continue;
            }
            // Validate all accesses to tmp_local are exactly the expected
            // predecessor stores plus the join load/clear.
            let mut tmp_accesses_ok = true;
            let mut expected_stores: HashSet<(usize, usize)> = HashSet::new();
            for &pred in &pred_blocks {
                let last_index = match function.blocks[pred].insts.len().checked_sub(1) {
                    Some(index) => index,
                    None => {
                        tmp_accesses_ok = false;
                        break;
                    }
                };
                let last = &function.blocks[pred].insts[last_index];
                if !matches!(
                    &last.kind,
                    InstKind::StoreSlot {
                        slot: SlotRef::Local(local),
                        ..
                    } if *local == tmp_local
                ) {
                    tmp_accesses_ok = false;
                    break;
                }
                expected_stores.insert((pred, last_index));
            }
            if !tmp_accesses_ok {
                continue;
            }
            for (other_bi, other_block) in function.blocks.iter().enumerate() {
                for (ii, inst) in other_block.insts.iter().enumerate() {
                    let is_expected = expected_stores.contains(&(other_bi, ii))
                        || (other_bi == bi && (ii == 0 || ii == 1));
                    if is_expected {
                        continue;
                    }
                    let mut mentions = false;
                    match &inst.kind {
                        InstKind::LoadSlot(SlotRef::Local(local))
                        | InstKind::StoreSlot {
                            slot: SlotRef::Local(local),
                            ..
                        }
                        | InstKind::IterPrepare { slot: local, .. }
                        | InstKind::IterNext { slot: local } => {
                            mentions = *local == tmp_local;
                        }
                        InstKind::AssignPlace { place, .. } => {
                            mentions = place.root == SlotRef::Local(tmp_local);
                        }
                        InstKind::MethodCall {
                            receiver: MethodReceiver::Place(place),
                            ..
                        } => {
                            mentions = place.root == SlotRef::Local(tmp_local);
                        }
                        _ => {}
                    }
                    if mentions {
                        tmp_accesses_ok = false;
                        break;
                    }
                }
                if !tmp_accesses_ok {
                    break;
                }
            }
            if !tmp_accesses_ok {
                continue;
            }
            candidate = Some((bi, dst_local, pred_blocks));
            break;
        }
        let Some((bi, dst_local, pred_blocks)) = candidate else {
            break;
        };
        for &pred in &pred_blocks {
            let last_index = function.blocks[pred].insts.len() - 1;
            match &mut function.blocks[pred].insts[last_index].kind {
                InstKind::StoreSlot { slot, .. } => {
                    *slot = SlotRef::Local(dst_local);
                }
                _ => unreachable!(),
            }
        }
        function.blocks[bi].insts.drain(0..3);
        folded += 1;
        continue 'restart;
    }
    folded
}

fn is_inert_between_construct_check(block: &Block, index: usize) -> bool {
    let inst = &block.insts[index];
    match &inst.kind {
        InstKind::Const(_) | InstKind::ParamBound(_) | InstKind::Truthy(_)
        | InstKind::TestPattern { .. } => true,
        InstKind::LoadSlot(SlotRef::Local(local)) => block.insts[..index]
            .iter()
            .any(|prev| is_simple_local_store(&prev.kind, *local).is_some()),
        _ => false,
    }
}

fn is_simple_local_store(kind: &InstKind, local: LocalId) -> Option<Operand> {
    match kind {
        InstKind::StoreSlot {
            slot: SlotRef::Local(slot),
            value,
        } if *slot == local => Some(*value),
        InstKind::AssignPlace { place, value, op }
            if op.is_none()
                && place.segments.is_empty()
                && place.root == SlotRef::Local(local) =>
        {
            Some(*value)
        }
        _ => None,
    }
}

/// Remove `CheckConstructHead` when it is guaranteed valid (a constant
/// record type) or when the matching `Construct` consumes the same head
/// later in the same block with only inert instructions between: `Construct`
/// validates the head before evaluating fields, so the separate check is
/// redundant.
fn remove_redundant_construct_checks(function: &mut CFunction) -> usize {
    let mut removed = 0usize;
    for bi in 0..function.blocks.len() {
        let mut index = 0usize;
        while index < function.blocks[bi].insts.len() {
            let head = match &function.blocks[bi].insts[index].kind {
                InstKind::CheckConstructHead(head) => *head,
                _ => {
                    index += 1;
                    continue;
                }
            };
            let const_valid = matches!(
                head,
                Operand::Const(id)
                    if matches!(function.constants.get(id.index()), Some(Value::RecordType(_)))
            );
            let removable = if const_valid {
                true
            } else {
                let block = &function.blocks[bi];
                let mut construct_at = None;
                let mut intervening_ok = true;
                let mut other_head_use = false;
                for j in index + 1..block.insts.len() {
                    let inst = &block.insts[j];
                    if let InstKind::Construct {
                        head: ConstructHead::Value(h),
                        ..
                    } = &inst.kind
                    {
                        if *h == head {
                            construct_at = Some(j);
                            break;
                        }
                    }
                    let mut mentions_head = false;
                    util::visit_inst_operands(&inst.kind, |operand| {
                        if operand == head {
                            mentions_head = true;
                        }
                    });
                    if mentions_head {
                        other_head_use = true;
                        break;
                    }
                    if !is_inert_between_construct_check(block, j) {
                        intervening_ok = false;
                        break;
                    }
                }
                intervening_ok && !other_head_use && construct_at.is_some()
            };
            if removable {
                function.blocks[bi].insts.remove(index);
                removed += 1;
            } else {
                index += 1;
            }
        }
    }
    removed
}

fn count_value_uses(function: &CFunction, value: ValueId) -> usize {
    let mut uses = 0usize;
    let target = Operand::Value(value);
    for block in &function.blocks {
        for inst in &block.insts {
            util::visit_inst_operands(&inst.kind, |operand| {
                if operand == target {
                    uses += 1;
                }
            });
            util::visit_inst_pattern_operands(&inst.kind, &function.patterns, |operand| {
                if operand == target {
                    uses += 1;
                }
            });
        }
        util::visit_terminator_operands(&block.term, |operand| {
            if operand == target {
                uses += 1;
            }
        });
    }
    uses
}

/// Rotate `Branch(Unary(Not(x)))` into the swapped branch on `x` when `x` is
/// a non-linear scalar, then delete now-unused scalar `Not` instructions.
fn simplify_not_branches(function: &mut CFunction) -> usize {
    let mut not_operands: HashMap<ValueId, Operand> = HashMap::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if inst.results.len() == 1
                && function.value_class(inst.results[0]) == Some(ValueClass::Scalar)
            {
                if let InstKind::Unary {
                    op: UnaryOp::Not,
                    value,
                } = &inst.kind
                {
                    if util::operand_is_non_linear(function, *value) {
                        not_operands.insert(inst.results[0], *value);
                    }
                }
            }
        }
    }
    if not_operands.is_empty() {
        return 0;
    }
    let mut rotated = 0usize;
    for block in &mut function.blocks {
        if let Terminator::Branch {
            cond,
            then_target,
            else_target,
        } = &mut block.term
        {
            if let Operand::Value(value) = *cond {
                if let Some(&operand) = not_operands.get(&value) {
                    *cond = operand;
                    std::mem::swap(then_target, else_target);
                    rotated += 1;
                }
            }
        }
    }
    if rotated > 0 {
        let pattern_values = util::pattern_referenced_values(function);
        let dead: HashSet<ValueId> = not_operands
            .iter()
            .filter_map(|(&result, _)| {
                if !pattern_values.contains(&result) && count_value_uses(function, result) == 0 {
                    Some(result)
                } else {
                    None
                }
            })
            .collect();
        if !dead.is_empty() {
            for block in &mut function.blocks {
                block.insts.retain(|inst| {
                    !(inst.results.len() == 1
                        && dead.contains(&inst.results[0])
                        && matches!(
                            inst.kind,
                            InstKind::Unary {
                                op: UnaryOp::Not,
                                ..
                            }
                        ))
                });
            }
        }
    }
    rotated
}

/// Branch on a `Truthy(v)` result where `v` is a non-linear scalar: the
/// branch's truthiness test is identical to `Truthy`, so branch directly on
/// `v` and let the now-dead `Truthy` be removed by DCE.
fn unfold_scalar_branch_truthy(function: &mut CFunction) -> usize {
    let mut truthy_operands: HashMap<ValueId, Operand> = HashMap::new();
    for block in &function.blocks {
        for inst in &block.insts {
            if inst.results.len() == 1 {
                if let InstKind::Truthy(operand) = &inst.kind {
                    if inst.error_edge.is_none()
                        && util::operand_is_non_linear(function, *operand)
                        && function.value_class(inst.results[0]) == Some(ValueClass::Scalar)
                    {
                        truthy_operands.insert(inst.results[0], *operand);
                    }
                }
            }
        }
    }
    if truthy_operands.is_empty() {
        return 0;
    }
    let mut simplified = 0usize;
    for block in &mut function.blocks {
        if let Terminator::Branch { cond, .. } = &mut block.term {
            if let Operand::Value(value) = *cond {
                if let Some(operand) = truthy_operands.get(&value) {
                    *cond = *operand;
                    simplified += 1;
                }
            }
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
    use crate::ssa::{BlockId, InstKind, Terminator};
    use crate::{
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
                    InstKind::LoadSlot(SlotRef::Local(crate::LocalId(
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
                        slot: SlotRef::Local(crate::LocalId(0)),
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
            InstKind::LoadSlot(SlotRef::Local(crate::LocalId(0)))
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
    fn adjacent_store_load_forwarding_only_elides_hidden_temp_locals() {
        let build = |local_name: &str| {
            let mut f = test_function(vec![Value::int(1)]);
            f.locals = vec![LocalDecl {
                name: local_name.into(),
            }];
            f.annotate_value(ValueId(0), ValueClass::Scalar);
            f.blocks = vec![test_block(
                vec![],
                vec![
                    test_inst(
                        InstKind::StoreSlot {
                            slot: SlotRef::Local(crate::LocalId(0)),
                            value: Operand::Const(ConstId(0)),
                        },
                        vec![],
                        1,
                    ),
                    test_inst(
                        InstKind::LoadSlot(SlotRef::Local(crate::LocalId(0))),
                        vec![ValueId(0)],
                        2,
                    ),
                ],
                Terminator::Return(Some(Operand::Value(ValueId(0)))),
            )];
            f
        };

        // A source local's store must survive: its binding stays live for
        // the whole scope even when this is the only load, so drop/GC
        // timing remains observable.
        let mut source_local = build("x");
        assert_eq!(forward_adjacent_local_store_loads(&mut source_local), 0);
        assert_eq!(source_local.blocks[0].insts.len(), 2);
        assert_eq!(
            source_local.blocks[0].term,
            Terminator::Return(Some(Operand::Value(ValueId(0))))
        );

        // Compiler-generated `<...>` temps may be folded away.
        let mut hidden_temp = build("<temp:0:test>");
        assert_eq!(forward_adjacent_local_store_loads(&mut hidden_temp), 2);
        assert!(hidden_temp.blocks[0].insts.is_empty());
        assert_eq!(
            hidden_temp.blocks[0].term,
            Terminator::Return(Some(Operand::Const(ConstId(0))))
        );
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