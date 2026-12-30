//! Conservative CFG cleanup for block-parameter SSA functions.
//!
//! - Removes unreachable blocks (and remaps all explicit and exceptional
//!   targets so every remaining edge stays in bounds).
//! - Forwards single-incoming-edge scalar block parameters to their incoming
//!   argument, a verifier-safe scalar copy propagation. Entry parameters,
//!   await resume parameters, error landing pads, and linear (`Owned`,
//!   `Unknown`, `SharedHandle`) parameters are never forwarded.
//!
//! No critical-edge splitting is required: these rewrites only remove
//! parameters and unreachable blocks and never introduce new blocks or move
//! operations across edges.

use super::super::{Block, CFunction, InstKind, Terminator};
use super::super::super::*;
use super::util;

/// Summary of one CFG cleanup run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CfgStats {
    pub unreachable_blocks_removed: usize,
    pub scalar_params_forwarded: usize,
    pub jump_blocks_merged: usize,
    pub empty_blocks_threaded: usize,
    pub unused_params_removed: usize,
    pub branches_threaded: usize,
}

impl CfgStats {
    pub fn changed(&self) -> bool {
        self.unreachable_blocks_removed != 0
            || self.scalar_params_forwarded != 0
            || self.jump_blocks_merged != 0
            || self.empty_blocks_threaded != 0
            || self.unused_params_removed != 0
            || self.branches_threaded != 0
    }

    pub fn add(&mut self, other: Self) {
        self.unreachable_blocks_removed += other.unreachable_blocks_removed;
        self.scalar_params_forwarded += other.scalar_params_forwarded;
        self.jump_blocks_merged += other.jump_blocks_merged;
        self.empty_blocks_threaded += other.empty_blocks_threaded;
        self.unused_params_removed += other.unused_params_removed;
        self.branches_threaded += other.branches_threaded;
    }
}

/// Run unreachable-block removal, scalar block-parameter forwarding, and
/// trivial jump-block merging to a fixed point (bounded by the number of
/// blocks/parameters, which strictly decrease on each successful rewrite).
pub fn cleanup_cfg(function: &mut CFunction) -> CfgStats {
    let mut stats = CfgStats::default();
    loop {
        let removed = prune_unreachable(function);
        let forwarded = forward_scalar_block_params(function)
            + forward_loop_invariant_scalar_params(function);
        let unused = remove_unused_scalar_block_params(function);
        let branches = thread_constant_branch_params(function);
        let threaded = thread_empty_jump_blocks(function);
        let merged = merge_trivial_jump_blocks(function);
        stats.unreachable_blocks_removed += removed;
        stats.scalar_params_forwarded += forwarded;
        stats.unused_params_removed += unused;
        stats.branches_threaded += branches;
        stats.empty_blocks_threaded += threaded;
        stats.jump_blocks_merged += merged;
        if removed == 0
            && forwarded == 0
            && merged == 0
            && unused == 0
            && branches == 0
            && threaded == 0
        {
            break;
        }
    }
    stats
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EdgeKind {
    Jump,
    BranchThen,
    BranchElse,
    SwitchCase(usize),
    SwitchDefault,
}

#[derive(Debug, Clone, Copy)]
struct EdgeSite {
    from: usize,
    kind: EdgeKind,
}

/// Return the unique explicit incoming edge site for target, or None when
/// there are zero or multiple incoming sites. Allocation-free counterpart of
/// collecting every edge site into a Vec.
fn single_edge_site(function: &CFunction, target: BlockId) -> Option<EdgeSite> {
    let mut single: Option<EdgeSite> = None;
    let mut push = |site: EdgeSite| -> bool {
        if single.is_some() {
            return false;
        }
        single = Some(site);
        true
    };
    for (from, block) in function.blocks.iter().enumerate() {
        match &block.term {
            Terminator::Jump(next, _) => {
                if *next == target && !push(EdgeSite { from, kind: EdgeKind::Jump }) {
                    return None;
                }
            }
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                if then_target.0 == target
                    && !push(EdgeSite {
                        from,
                        kind: EdgeKind::BranchThen,
                    })
                {
                    return None;
                }
                if else_target.0 == target
                    && !push(EdgeSite {
                        from,
                        kind: EdgeKind::BranchElse,
                    })
                {
                    return None;
                }
            }
            Terminator::Switch { cases, default, .. } => {
                for (index, case) in cases.iter().enumerate() {
                    if case.target == target
                        && !push(EdgeSite {
                            from,
                            kind: EdgeKind::SwitchCase(index),
                        })
                    {
                        return None;
                    }
                }
                if default.0 == target
                    && !push(EdgeSite {
                        from,
                        kind: EdgeKind::SwitchDefault,
                    })
                {
                    return None;
                }
            }
            Terminator::Return(_)
            | Terminator::Flow { .. }
            | Terminator::Throw { .. }
            | Terminator::Await { .. }
            | Terminator::Unreachable => {}
        }
    }
    single
}

fn edge_args<'a>(term: &'a Terminator, kind: EdgeKind) -> Option<&'a [Operand]> {
    match (term, kind) {
        (Terminator::Jump(_, args), EdgeKind::Jump) => Some(args),
        (Terminator::Branch { then_target, .. }, EdgeKind::BranchThen) => Some(&then_target.1),
        (Terminator::Branch { else_target, .. }, EdgeKind::BranchElse) => Some(&else_target.1),
        (Terminator::Switch { cases, .. }, EdgeKind::SwitchCase(index)) => {
            cases.get(index).map(|case| case.args.as_slice())
        }
        (Terminator::Switch { default, .. }, EdgeKind::SwitchDefault) => Some(&default.1),
        _ => None,
    }
}

fn remove_edge_arg(term: &mut Terminator, kind: EdgeKind, index: usize) {
    match (term, kind) {
        (Terminator::Jump(_, args), EdgeKind::Jump) => {
            args.remove(index);
        }
        (Terminator::Branch { then_target, .. }, EdgeKind::BranchThen) => {
            then_target.1.remove(index);
        }
        (Terminator::Branch { else_target, .. }, EdgeKind::BranchElse) => {
            else_target.1.remove(index);
        }
        (Terminator::Switch { cases, .. }, EdgeKind::SwitchCase(case_index)) => {
            if let Some(case) = cases.get_mut(case_index) {
                case.args.remove(index);
            }
        }
        (Terminator::Switch { default, .. }, EdgeKind::SwitchDefault) => {
            default.1.remove(index);
        }
        _ => {}
    }
}

/// Mark blocks that receive an implicit exceptional edge or an await resume
/// edge. Such blocks have special block-parameter contracts and are never
/// rewritten by generic block-parameter forwarding or jump-block merging.
fn exceptional_incoming(function: &CFunction) -> (Vec<bool>, Vec<bool>) {
    let n = function.blocks.len();
    let mut error_incoming = vec![false; n];
    let mut await_resume = vec![false; n];
    for block in &function.blocks {
        for inst in &block.insts {
            if let Some(target) = inst.error_edge {
                if let Some(flag) = error_incoming.get_mut(target.index()) {
                    *flag = true;
                }
            }
        }
        if let Terminator::Await {
            resume, error_edge, ..
        } = &block.term
        {
            if let Some(flag) = await_resume.get_mut(resume.0.index()) {
                *flag = true;
            }
            if let Some(target) = *error_edge {
                if let Some(flag) = error_incoming.get_mut(target.index()) {
                    *flag = true;
                }
            }
        }
    }
    (error_incoming, await_resume)
}

/// Forward scalar block parameters whose target block has exactly one
/// incoming explicit terminator edge and no exceptional/await incoming edge.
pub(crate) fn forward_scalar_block_params(function: &mut CFunction) -> usize {
    let mut forwarded = 0usize;
    let pattern_values = util::pattern_referenced_values(function);
    let n = function.blocks.len();
    let (error_incoming, await_resume) = exceptional_incoming(function);
    loop {
        let mut changed = false;
        for bi in 0..n {
            if bi == function.entry.index() || error_incoming[bi] || await_resume[bi] {
                continue;
            }
            if function.blocks[bi].params.is_empty() {
                continue;
            }
            let target = BlockId(bi as u32);
            let Some(site) = single_edge_site(function, target) else {
                continue;
            };
            let chosen = {
                let Some(args) = edge_args(&function.blocks[site.from].term, site.kind) else {
                    continue;
                };
                if args.len() != function.blocks[bi].params.len() {
                    continue;
                }
                let mut chosen = None;
                for (pi, &param) in function.blocks[bi].params.iter().enumerate() {
                    if function.value_class(param) != Some(ValueClass::Scalar)
                        || pattern_values.contains(&param)
                    {
                        continue;
                    }
                    let arg = args[pi];
                    if arg == Operand::Value(param)
                        || !util::operand_is_non_linear(function, arg)
                    {
                        continue;
                    }
                    chosen = Some((pi, param, arg));
                    break;
                }
                chosen
            };

            let Some((pi, param, arg)) = chosen else {
                continue;
            };
            function.blocks[bi].params.remove(pi);
            remove_edge_arg(&mut function.blocks[site.from].term, site.kind, pi);
            util::substitute_single_operand(function, param, arg);
            forwarded += 1;
            changed = true;
        }
        if !changed {
            break;
        }
    }
    forwarded
}

/// Forward scalar block parameters whose incoming arguments are all the same
/// non-linear operand or a self-reference to the parameter itself. This is
/// what collapses loop-invariant carried values (for example a constant
/// `while true` condition parameter on a loop header whose back-edge passes
/// the parameter back unchanged) to the original operand.
pub(crate) fn forward_loop_invariant_scalar_params(function: &mut CFunction) -> usize {
    let any_param_blocks = function
        .blocks
        .iter()
        .enumerate()
        .any(|(bi, block)| bi != function.entry.index() && !block.params.is_empty());
    if !any_param_blocks {
        return 0;
    }
    let mut forwarded = 0usize;
    'restart: loop {
        let pattern_values = util::pattern_referenced_values(function);
        let n = function.blocks.len();
        let (error_incoming, await_resume) = exceptional_incoming(function);
        for bi in 0..n {
            if bi == function.entry.index() || error_incoming[bi] || await_resume[bi] {
                continue;
            }
            let params = function.blocks[bi].params.clone();
            for (pi, param) in params.iter().enumerate() {
                if function.value_class(*param) != Some(ValueClass::Scalar)
                    || pattern_values.contains(param)
                {
                    continue;
                }
                let mut common: Option<Operand> = None;
                let mut valid = true;
                {
                    let mut consider = |arg: Option<Operand>| -> bool {
                        let Some(arg) = arg else { return true };
                        if arg == Operand::Value(*param) {
                            return true;
                        }
                        match common {
                            None => {
                                common = Some(arg);
                                true
                            }
                            Some(existing) => existing == arg,
                        }
                    };
                    for block in &function.blocks {
                        match &block.term {
                            Terminator::Jump(next, args) if next.index() == bi => {
                                if !consider(args.get(pi).copied()) {
                                    valid = false;
                                    break;
                                }
                            }
                            Terminator::Branch {
                                then_target,
                                else_target,
                                ..
                            } => {
                                if then_target.0.index() == bi
                                    && !consider(then_target.1.get(pi).copied())
                                {
                                    valid = false;
                                    break;
                                }
                                if else_target.0.index() == bi
                                    && !consider(else_target.1.get(pi).copied())
                                {
                                    valid = false;
                                    break;
                                }
                            }
                            Terminator::Switch { cases, default, .. } => {
                                for case in cases {
                                    if case.target.index() == bi
                                        && !consider(case.args.get(pi).copied())
                                    {
                                        valid = false;
                                        break;
                                    }
                                }
                                if !valid {
                                    break;
                                }
                                if default.0.index() == bi
                                    && !consider(default.1.get(pi).copied())
                                {
                                    valid = false;
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !valid {
                    continue;
                }
                let Some(replacement) = common else {
                    continue;
                };
                if !util::operand_is_non_linear(function, replacement) {
                    continue;
                }
                function.blocks[bi].params.remove(pi);
                for block in &mut function.blocks {
                    match &mut block.term {
                        Terminator::Jump(next, args) if next.index() == bi => {
                            if pi < args.len() {
                                args.remove(pi);
                            }
                        }
                        Terminator::Branch {
                            then_target,
                            else_target,
                            ..
                        } => {
                            if then_target.0.index() == bi && pi < then_target.1.len() {
                                then_target.1.remove(pi);
                            }
                            if else_target.0.index() == bi && pi < else_target.1.len() {
                                else_target.1.remove(pi);
                            }
                        }
                        Terminator::Switch { cases, default, .. } => {
                            for case in cases {
                                if case.target.index() == bi && pi < case.args.len() {
                                    case.args.remove(pi);
                                }
                            }
                            if default.0.index() == bi && pi < default.1.len() {
                                default.1.remove(pi);
                            }
                        }
                        _ => {}
                    }
                }
                util::substitute_single_operand(function, *param, replacement);
                forwarded += 1;
                continue 'restart;
            }
        }
        break;
    }
    forwarded
}

/// Thread explicit predecessor edges that pass a constant into a block
/// parameter used as a parameterless-waypoint `Branch` condition. The
/// predecessor jumps directly to the selected successor with substituted
/// branch arguments, allowing the intermediate branch block to be merged or
/// eliminated by the surrounding cleanup passes.
fn thread_constant_branch_params(function: &mut CFunction) -> usize {
    let n = function.blocks.len();
    let mut threaded = 0usize;
    for bi in 0..n {
        if bi == function.entry.index() {
            continue;
        }
        if !function.blocks[bi].insts.is_empty() {
            continue;
        }
        let (cond_param, then_target, else_target) = match &function.blocks[bi].term {
            Terminator::Branch {
                cond: Operand::Value(param),
                then_target,
                else_target,
            } => (*param, then_target.clone(), else_target.clone()),
            _ => continue,
        };
        let Some(param_index) = function.blocks[bi]
            .params
            .iter()
            .position(|&param| param == cond_param)
        else {
            continue;
        };
        let params = function.blocks[bi].params.clone();
        if !params
            .iter()
            .all(|&param| function.value_class(param) == Some(ValueClass::Scalar))
        {
            continue;
        }
        // Bypassing this block may remove its parameter definitions from
        // paths that dominate successor blocks; only thread when no other
        // block (or pattern table) refers to its parameters directly.
        let pattern_values = util::pattern_referenced_values(function);
        if params.iter().any(|param| pattern_values.contains(param)) {
            continue;
        }
        let mut external_param_use = false;
        for (other_bi, block) in function.blocks.iter().enumerate() {
            if other_bi == bi {
                continue;
            }
            for inst in &block.insts {
                util::visit_inst_operands(&inst.kind, |operand| {
                    if let Operand::Value(value) = operand {
                        if params.contains(&value) {
                            external_param_use = true;
                        }
                    }
                });
                util::visit_inst_pattern_operands(
                    &inst.kind,
                    &function.patterns,
                    |operand| {
                        if let Operand::Value(value) = operand {
                            if params.contains(&value) {
                                external_param_use = true;
                            }
                        }
                    },
                );
            }
            util::visit_terminator_operands(&block.term, |operand| {
                if let Operand::Value(value) = operand {
                    if params.contains(&value) {
                        external_param_use = true;
                    }
                }
            });
        }
        if external_param_use {
            continue;
        }
        let block_id = BlockId(bi as u32);
        let mut edge_sites: Vec<EdgeSite> = Vec::new();
        for (from, block) in function.blocks.iter().enumerate() {
            match &block.term {
                Terminator::Jump(next, _) if *next == block_id => {
                    edge_sites.push(EdgeSite {
                        from,
                        kind: EdgeKind::Jump,
                    });
                }
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    if then_target.0 == block_id {
                        edge_sites.push(EdgeSite {
                            from,
                            kind: EdgeKind::BranchThen,
                        });
                    }
                    if else_target.0 == block_id {
                        edge_sites.push(EdgeSite {
                            from,
                            kind: EdgeKind::BranchElse,
                        });
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    for (index, case) in cases.iter().enumerate() {
                        if case.target == block_id {
                            edge_sites.push(EdgeSite {
                                from,
                                kind: EdgeKind::SwitchCase(index),
                            });
                        }
                    }
                    if default.0 == block_id {
                        edge_sites.push(EdgeSite {
                            from,
                            kind: EdgeKind::SwitchDefault,
                        });
                    }
                }
                _ => {}
            }
        }
        for site in edge_sites {
            if site.from == bi {
                continue;
            }
            let Some(args) = edge_args(&function.blocks[site.from].term, site.kind) else {
                continue;
            };
            if args.len() != params.len() {
                continue;
            }
            let arg = args[param_index];
            let Operand::Const(const_id) = arg else {
                continue;
            };
            let Some(value) = function.constants.get(const_id.index()) else {
                continue;
            };
            let truthy = value.truthy();
            let chosen_target = if truthy { then_target.clone() } else { else_target.clone() };
            if chosen_target.0.index() == bi || chosen_target.0 == block_id {
                continue;
            }
            if chosen_target.0 == BlockId(site.from as u32) {
                // Do not introduce a self-loop without audit.
                continue;
            }
            if block_dominates(function, chosen_target.0.index(), site.from) {
                let has_safepoint = function.blocks[site.from]
                    .insts
                    .iter()
                    .any(|inst| matches!(inst.kind, InstKind::Safepoint | InstKind::SafepointWaived));
                if !has_safepoint {
                    continue;
                }
            }
            let incoming_args = args.to_vec();
            if !incoming_args
                .iter()
                .all(|&arg| util::operand_is_non_linear(function, arg))
            {
                continue;
            }
            let mut new_args = Vec::with_capacity(chosen_target.1.len());
            for &arg in &chosen_target.1 {
                match arg {
                    Operand::Value(v) => {
                        if let Some(index) = params.iter().position(|&p| p == v) {
                            new_args.push(incoming_args[index]);
                        } else {
                            new_args.push(arg);
                        }
                    }
                    Operand::Const(_) => new_args.push(arg),
                }
            }
            let rewritten = match (&mut function.blocks[site.from].term, site.kind) {
                (Terminator::Jump(next, args), EdgeKind::Jump) => {
                    *next = chosen_target.0;
                    *args = new_args;
                    true
                }
                (
                    Terminator::Branch {
                        then_target: edge_target,
                        ..
                    },
                    EdgeKind::BranchThen,
                ) => {
                    edge_target.0 = chosen_target.0;
                    edge_target.1 = new_args;
                    true
                }
                (
                    Terminator::Branch {
                        else_target: edge_target,
                        ..
                    },
                    EdgeKind::BranchElse,
                ) => {
                    edge_target.0 = chosen_target.0;
                    edge_target.1 = new_args;
                    true
                }
                (Terminator::Switch { cases, .. }, EdgeKind::SwitchCase(index)) => {
                    if let Some(case) = cases.get_mut(index) {
                        case.target = chosen_target.0;
                        case.args = new_args;
                        true
                    } else {
                        false
                    }
                }
                (Terminator::Switch { default, .. }, EdgeKind::SwitchDefault) => {
                    default.0 = chosen_target.0;
                    default.1 = new_args;
                    true
                }
                _ => false,
            };
            if rewritten {
                threaded += 1;
            }
        }
    }
    threaded
}

fn value_use_count(function: &CFunction, value: ValueId) -> usize {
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

/// Remove unused scalar block parameters (non-entry, no implicit incoming
/// edges) and their matching incoming arguments.
fn remove_unused_scalar_block_params(function: &mut CFunction) -> usize {
    let pattern_values = util::pattern_referenced_values(function);
    let (error_incoming, await_resume) = exceptional_incoming(function);
    let n = function.blocks.len();
    let mut removed = 0usize;
    'restart: loop {
        let mut target_block = None;
        let mut target_param = None;
        let mut param_index = 0usize;
        'search: for bi in 0..n {
            if bi == function.entry.index() || error_incoming[bi] || await_resume[bi] {
                continue;
            }
            for (pi, &param) in function.blocks[bi].params.iter().enumerate() {
                if function.value_class(param) != Some(ValueClass::Scalar)
                    || pattern_values.contains(&param)
                {
                    continue;
                }
                if value_use_count(function, param) == 0 {
                    target_block = Some(bi);
                    target_param = Some(param);
                    param_index = pi;
                    break 'search;
                }
            }
        }
        let (Some(bi), Some(_param)) = (target_block, target_param) else {
            break;
        };
        function.blocks[bi].params.remove(param_index);
        let target = BlockId(bi as u32);
        for block in &mut function.blocks {
            match &mut block.term {
                Terminator::Jump(next, args) if *next == target => {
                    if param_index < args.len() {
                        args.remove(param_index);
                    }
                }
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    if then_target.0 == target && param_index < then_target.1.len() {
                        then_target.1.remove(param_index);
                    }
                    if else_target.0 == target && param_index < else_target.1.len() {
                        else_target.1.remove(param_index);
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    for case in cases {
                        if case.target == target && param_index < case.args.len() {
                            case.args.remove(param_index);
                        }
                    }
                    if default.0 == target && param_index < default.1.len() {
                        default.1.remove(param_index);
                    }
                }
                _ => {}
            }
        }
        removed += 1;
        continue 'restart;
    }
    removed
}

/// Retarget explicit terminator edges away from empty parameterless blocks
/// whose terminator is an unconditional Jump. This removes redundant jump
/// trampolines that cannot be merged because they have multiple predecessors.
fn thread_empty_jump_blocks(function: &mut CFunction) -> usize {
    let n = function.blocks.len();
    let mut threaded = 0usize;
    for bi in 0..n {
        if bi == function.entry.index() {
            continue;
        }
        if !function.blocks[bi].params.is_empty() || !function.blocks[bi].insts.is_empty() {
            continue;
        }
        let Terminator::Jump(target, jump_args) = &function.blocks[bi].term else {
            continue;
        };
        let target = *target;
        let jump_args = jump_args.clone();
        if target.index() == bi || target.index() >= n {
            continue;
        }
        if function.blocks[bi].insts.iter().any(|i| i.error_edge.is_some()) {
            continue;
        }
        let from = BlockId(bi as u32);
        // If retargeting creates a new back-edge (target dominates a source
        // block), the source must already carry the loop safepoint marker.
        let mut sources: Vec<usize> = Vec::new();
        for (source, block) in function.blocks.iter().enumerate() {
            let mut targets_bi = false;
            match &block.term {
                Terminator::Jump(next, _) => targets_bi = *next == from,
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    targets_bi = then_target.0 == from || else_target.0 == from;
                }
                Terminator::Switch { cases, default, .. } => {
                    targets_bi = default.0 == from || cases.iter().any(|c| c.target == from);
                }
                _ => {}
            }
            if targets_bi {
                sources.push(source);
            }
        }
        if sources.is_empty() {
            continue;
        }
        let mut safe = true;
        for &source in &sources {
            if block_dominates(function, target.index(), source) {
                let has_safepoint = function.blocks[source]
                    .insts
                    .iter()
                    .any(|inst| matches!(inst.kind, InstKind::Safepoint | InstKind::SafepointWaived));
                if !has_safepoint {
                    safe = false;
                    break;
                }
            }
        }
        if !safe {
            continue;
        }
        let mut retargeted = 0usize;
        for block in &mut function.blocks {
            match &mut block.term {
                Terminator::Jump(next, args) if *next == from => {
                    *next = target;
                    *args = jump_args.clone();
                    retargeted += 1;
                }
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    if then_target.0 == from {
                        then_target.0 = target;
                        then_target.1 = jump_args.clone();
                        retargeted += 1;
                    }
                    if else_target.0 == from {
                        else_target.0 = target;
                        else_target.1 = jump_args.clone();
                        retargeted += 1;
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    for case in cases {
                        if case.target == from {
                            case.target = target;
                            case.args = jump_args.clone();
                            retargeted += 1;
                        }
                    }
                    if default.0 == from {
                        default.0 = target;
                        default.1 = jump_args.clone();
                        retargeted += 1;
                    }
                }
                _ => {}
            }
        }
        if retargeted > 0 {
            threaded += 1;
        }
    }
    threaded
}

pub(crate) fn block_dominates(function: &CFunction, dominator: usize, target: usize) -> bool {
    if dominator == target {
        return true;
    }
    if dominator == function.entry.index() {
        return true;
    }
    let n = function.blocks.len();
    let mut seen = vec![false; n];
    let mut stack = vec![function.entry.index()];
    while let Some(bi) = stack.pop() {
        if bi == target {
            return false;
        }
        if bi >= n || bi == dominator || seen[bi] {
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
    true
}

/// Merge an empty-parameter block B into predecessor P when P's only edge
/// is an unconditional `Jump(B, [])` and B's only incoming edge is that jump
/// (no exceptional/await edges). This eliminates trivial jump-only chains and
/// forwards the block's operations into its predecessor without moving any
/// operation across a block boundary or changing ownership order.
fn merge_trivial_jump_blocks(function: &mut CFunction) -> usize {
    let mut merged = 0usize;
    'restart: loop {
        let n = function.blocks.len();
        if n <= 1 {
            break;
        }
        let (error_incoming, await_resume) = exceptional_incoming(function);
        for bi in 0..n {
            if bi == function.entry.index() || error_incoming[bi] || await_resume[bi] {
                continue;
            }
            if !function.blocks[bi].params.is_empty() {
                continue;
            }
            let target = BlockId(bi as u32);
            let Some(site) = single_edge_site(function, target) else {
                continue;
            };
            if site.from == bi {
                continue;
            }
            let is_empty_jump = matches!(
                &function.blocks[site.from].term,
                Terminator::Jump(next, args) if *next == target && args.is_empty()
            );
            if !is_empty_jump {
                continue;
            }
            let source = site.from;
            // Keep block boundaries before mid-block error exits: the linear
            // ownership verifier models block-level transfer states on
            // exceptional edges, so merging a successor that defines later
            // linear values past an earlier erroring instruction would
            // mis-attribute those values to the error edge.
            if function.blocks[source]
                .insts
                .iter()
                .any(|inst| inst.error_edge.is_some())
            {
                continue;
            }
            let target_block = function.blocks.remove(bi);
            let source = if source > bi { source - 1 } else { source };
            {
                let source_block = &mut function.blocks[source];
                source_block.insts.extend(target_block.insts);
                source_block.term = target_block.term;
            }
            let old_n = n;
            let mut map = vec![None; old_n];
            for old in 0..old_n {
                if old < bi {
                    map[old] = Some(BlockId(old as u32));
                } else if old > bi {
                    map[old] = Some(BlockId((old - 1) as u32));
                }
            }
            for block in &mut function.blocks {
                remap_block_targets(block, &map);
            }
            if function.entry.index() > bi {
                function.entry = BlockId((function.entry.index() - 1) as u32);
            }
            merged += 1;
            continue 'restart;
        }
        break;
    }
    merged
}

fn collect_block_targets(block: &Block, out: &mut Vec<BlockId>) {
    match &block.term {
        Terminator::Jump(target, _) => out.push(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            out.push(then_target.0);
            out.push(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                out.push(case.target);
            }
            out.push(default.0);
        }
        Terminator::Await {
            resume, error_edge, ..
        } => {
            out.push(resume.0);
            if let Some(target) = *error_edge {
                out.push(target);
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            out.push(target);
        }
    }
}

fn remap_block_targets(block: &mut Block, map: &[Option<BlockId>]) {
    let remap = |target: BlockId| -> BlockId {
        map.get(target.index())
            .and_then(|mapped| *mapped)
            .unwrap_or(target)
    };
    match &mut block.term {
        Terminator::Jump(target, _) => *target = remap(*target),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            then_target.0 = remap(then_target.0);
            else_target.0 = remap(else_target.0);
        }
        Terminator::Switch { cases, default, .. } => {
            for case in cases {
                case.target = remap(case.target);
            }
            default.0 = remap(default.0);
        }
        Terminator::Await {
            resume, error_edge, ..
        } => {
            resume.0 = remap(resume.0);
            if let Some(target) = error_edge {
                *target = remap(*target);
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &mut block.insts {
        if let Some(target) = &mut inst.error_edge {
            *target = remap(*target);
        }
    }
}

/// Remove all blocks not reachable from the entry through explicit,
/// exceptional, and await edges. Returns the number of removed blocks.
pub(crate) fn prune_unreachable(function: &mut CFunction) -> usize {
    let n = function.blocks.len();
    if n == 0 || function.entry.index() >= n {
        return 0;
    }
    let mut reachable = vec![false; n];
    let mut stack = vec![function.entry.index()];
    while let Some(bi) = stack.pop() {
        if bi >= n || reachable[bi] {
            continue;
        }
        reachable[bi] = true;
        let block = &function.blocks[bi];
        let mut visit = |target: BlockId| {
            let ti = target.index();
            if ti < n && !reachable[ti] {
                stack.push(ti);
            }
        };
        match &block.term {
            Terminator::Jump(target, _) => visit(*target),
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                visit(then_target.0);
                visit(else_target.0);
            }
            Terminator::Switch { cases, default, .. } => {
                for case in cases {
                    visit(case.target);
                }
                visit(default.0);
            }
            Terminator::Await {
                resume, error_edge, ..
            } => {
                visit(resume.0);
                if let Some(target) = *error_edge {
                    visit(target);
                }
            }
            Terminator::Return(_)
            | Terminator::Flow { .. }
            | Terminator::Throw { .. }
            | Terminator::Unreachable => {}
        }
        for inst in &block.insts {
            if let Some(target) = inst.error_edge {
                visit(target);
            }
        }
    }
    let removed = reachable.iter().filter(|&&is_reachable| !is_reachable).count();
    if removed == 0 {
        return 0;
    }
    let mut map = vec![None; n];
    let mut new_blocks = Vec::with_capacity(n - removed);
    for (old, block) in function.blocks.iter().enumerate() {
        if reachable[old] {
            map[old] = Some(BlockId(new_blocks.len() as u32));
            new_blocks.push(block.clone());
        }
    }
    for block in &mut new_blocks {
        remap_block_targets(block, &map);
    }
    if let Some(Some(mapped)) = map.get(function.entry.index()) {
        function.entry = *mapped;
    }
    function.blocks = new_blocks;
    removed
}
#[cfg(test)]
mod tests {
    use super::super::test_support::*;
    use super::*;
    use crate::ssa::InstKind;
    use crate::{BlockId, ConstId, Operand, ValueClass, ValueId};
    use levitas_core::ops::BinaryOp;
    use levitas_core::value::Value;

    #[test]
    fn removes_unreachable_blocks_and_remaps_targets() {
        let mut f = test_function(vec![Value::int(1)]);
        f.entry = BlockId(0);
        f.blocks = vec![
            test_block(vec![], vec![], Terminator::Jump(BlockId(1), vec![])),
            test_block(
                vec![],
                vec![],
                Terminator::Return(Some(Operand::Const(ConstId(0)))),
            ),
            test_block(vec![], vec![], Terminator::Jump(BlockId(3), vec![])),
            test_block(vec![], vec![], Terminator::Return(None)),
        ];
        let stats = cleanup_cfg(&mut f);
        verify_ok(&f);
        assert_eq!(stats.unreachable_blocks_removed, 2);
        assert_eq!(stats.jump_blocks_merged, 1);
        assert_eq!(f.blocks.len(), 1);
        assert_eq!(f.entry, BlockId(0));
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Const(ConstId(0))))
        );
    }

    #[test]
    fn forwards_single_incoming_edge_scalar_param() {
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
        let stats = cleanup_cfg(&mut f);
        verify_ok(&f);
        assert_eq!(stats.scalar_params_forwarded, 1);
        assert_eq!(stats.jump_blocks_merged, 1);
        assert_eq!(f.blocks.len(), 1);
        assert_eq!(f.blocks[0].insts.len(), 2);
        match &f.blocks[0].insts[1].kind {
            InstKind::Truthy(Operand::Value(value)) => assert_eq!(*value, ValueId(0)),
            other => panic!("expected rewritten Truthy, got {other:?}"),
        }
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Value(ValueId(2))))
        );
    }

    #[test]
    fn merges_trivial_jump_block() {
        let mut f = test_function(vec![Value::int(1)]);
        f.entry = BlockId(0);
        f.blocks = vec![
            test_block(vec![], vec![], Terminator::Jump(BlockId(1), vec![])),
            test_block(
                vec![],
                vec![],
                Terminator::Return(Some(Operand::Const(ConstId(0)))),
            ),
        ];
        verify_ok(&f);
        let stats = cleanup_cfg(&mut f);
        verify_ok(&f);
        assert_eq!(stats.jump_blocks_merged, 1);
        assert_eq!(f.blocks.len(), 1);
        assert_eq!(
            f.blocks[0].term,
            Terminator::Return(Some(Operand::Const(ConstId(0))))
        );
    }

    #[test]
    fn skips_error_landing_pad_params() {
        let mut f = test_function(vec![Value::int(1), Value::int(2)]);
        f.entry = BlockId(0);
        f.annotate_value(ValueId(0), ValueClass::Scalar);
        f.annotate_value(ValueId(1), ValueClass::Owned);
        let binary = test_inst(
            InstKind::Binary {
                op: BinaryOp::Add,
                lhs: Operand::Const(ConstId(0)),
                rhs: Operand::Const(ConstId(1)),
            },
            vec![ValueId(0)],
            1,
        )
        .with_error_edge(BlockId(1));
        f.blocks = vec![
            test_block(
                vec![],
                vec![binary],
                Terminator::Return(Some(Operand::Value(ValueId(0)))),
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
        verify_ok(&f);
        let stats = cleanup_cfg(&mut f);
        verify_ok(&f);
        assert_eq!(stats.unreachable_blocks_removed, 0);
        assert_eq!(stats.scalar_params_forwarded, 0);
        assert_eq!(f.blocks.len(), 2);
        assert_eq!(f.blocks[0].insts[0].error_edge, Some(BlockId(1)));
        assert_eq!(f.blocks[1].params, vec![ValueId(1)]);
        assert!(matches!(
            f.blocks[1].insts[0].kind,
            InstKind::Drop(Operand::Value(ValueId(1)))
        ));
    }
}