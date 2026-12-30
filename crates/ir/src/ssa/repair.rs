//! Post-construction SSA repair passes.
//!
//! Linear ownership repair inserts Clone/Drop operations so block exits and
//! borrow/consume sites satisfy the SSA verifier, and unreachable-block
//! pruning compacts the CFG after structured lowering. Shared operand mapping
//! helpers keep borrow/consume classification in lockstep with the verifier.

use super::build::Builder;
use super::*;
use crate::hir::{BindTarget, HirFunction, HirInst, HirInstKind, HirStmt, Region};
use std::collections::{BTreeMap, BTreeSet, HashMap};

// ---- linear ownership repair ------------------------------------------------

pub(super) fn repair_linear_ownership(builder: &mut Builder) -> Result<(), BuildError> {
        // 1. Wrap linear Branch conditions with `Truthy` so the branch
        //    condition itself is a scalar operand and the original linear
        //    value can die before the branch terminator.
        for bi in 0..builder.blocks.len() {
            let linear_cond = match &builder.blocks[bi].term {
                Terminator::Branch {
                    cond: old @ Operand::Value(value),
                    ..
                } if builder
                    .function
                    .value_classes
                    .get(value)
                    .is_some_and(|class| class.is_linear()) =>
                {
                    Some(*old)
                }
                _ => None,
            };
            if let Some(old) = linear_cond {
                let truthy = builder.fresh_value(ValueClass::Scalar)?;
                if let Terminator::Branch { cond, .. } = &mut builder.blocks[bi].term {
                    *cond = Operand::Value(truthy);
                }
                builder.blocks[bi].insts.push(Inst::new(
                    InstKind::Truthy(old),
                    vec![truthy],
                    Line::INTERNAL,
                ));
            }
        }

        // 2. Collect definitions and use information for linear values.
        let mut linear_defs: BTreeMap<ValueId, (usize, usize, ValueClass)> = BTreeMap::new();
        for (bi, block) in builder.blocks.iter().enumerate() {
            for &param in &block.params {
                if let Some(&class) = builder.function.value_classes.get(&param) {
                    if class.is_linear() {
                        linear_defs.insert(param, (bi, 0, class));
                    }
                }
            }
            for (ii, inst) in block.insts.iter().enumerate() {
                for &result in &inst.results {
                    if let Some(&class) = builder.function.value_classes.get(&result) {
                        if class.is_linear() {
                            linear_defs.insert(result, (bi, ii + 1, class));
                        }
                    }
                }
            }
        }

        let mut borrow_count: BTreeMap<ValueId, usize> = BTreeMap::new();
        let mut consume_count: BTreeMap<ValueId, usize> = BTreeMap::new();
        let mut consume_sites: BTreeMap<ValueId, Vec<(usize, usize)>> = BTreeMap::new();

        for (bi, block) in builder.blocks.iter().enumerate() {
            for (ii, inst) in block.insts.iter().enumerate() {
                let mut tmp = inst.kind.clone();
                map_inst_operands(&mut tmp, &mut |operand, mode| {
                    if let Operand::Value(value) = operand {
                        if linear_defs.contains_key(&value) {
                            match mode {
                                LinearUse::Borrow => {
                                    *borrow_count.entry(value).or_insert(0) += 1;
                                }
                                LinearUse::Consume => {
                                    *consume_count.entry(value).or_insert(0) += 1;
                                    consume_sites
                                        .entry(value)
                                        .or_default()
                                        .push((bi, ii + 1));
                                }
                            }
                        }
                    }
                    operand
                });
                if let InstKind::TestPattern { pattern, .. }
                | InstKind::BindPattern { pattern, .. } = &inst.kind
                {
                    if let Some(pattern) = builder.function.patterns.get(pattern.index()) {
                        visit_pattern_operand_refs(pattern, &mut |operand| {
                            if let Operand::Value(value) = operand {
                                if linear_defs.contains_key(&value) {
                                    *borrow_count.entry(value).or_insert(0) += 1;
                                }
                            }
                        });
                    }
                }
            }
            let mut tmp = block.term.clone();
            let term_pos = block.insts.len() + 1;
            map_term_operands(&mut tmp, &mut |operand, mode| {
                if let Operand::Value(value) = operand {
                    if linear_defs.contains_key(&value) {
                        match mode {
                            LinearUse::Borrow => {
                                *borrow_count.entry(value).or_insert(0) += 1;
                            }
                            LinearUse::Consume => {
                                *consume_count.entry(value).or_insert(0) += 1;
                                consume_sites
                                    .entry(value)
                                    .or_default()
                                    .push((bi, term_pos));
                            }
                        }
                    }
                }
                operand
            });
        }

        // 3. Decide which values can keep a direct single consuming use and
        //    which need explicit drop handling (all remaining consumes become
        //    Clone + move).
        let mut drop_set: BTreeSet<ValueId> = BTreeSet::new();
        for (&value, &(def_bi, def_pos, _)) in &linear_defs {
            let consumes = consume_count.get(&value).copied().unwrap_or(0);
            let borrows = borrow_count.get(&value).copied().unwrap_or(0);
            if consumes == 1 && borrows == 0 {
                if let Some(sites) = consume_sites.get(&value) {
                    if let Some(&(use_bi, use_pos)) = sites.first() {
                        if use_bi == def_bi && def_pos < use_pos {
                            continue;
                        }
                    }
                }
            }
            if consumes > 1 && borrows == 0 {
                if let Some(sites) = consume_sites.get(&value) {
                    if branch_exclusive_linear_consumes(
                        &builder.blocks,
                        value,
                        def_bi,
                        def_pos,
                        sites,
                    ) {
                        continue;
                    }
                }
            }
            drop_set.insert(value);
        }
        if drop_set.is_empty() {
            return Ok(());
        }

        // 4. Rewrite every Consume use of a drop-needed value to consume an
        //    explicit Clone while keeping the original for its cleanup Drop.
        for bi in 0..builder.blocks.len() {
            let insts = std::mem::take(&mut builder.blocks[bi].insts);
            let mut new_insts = Vec::with_capacity(insts.len() + 4);
            for mut inst in insts {
                let mut pending = Vec::new();
                let mut failed = false;
                {
                    let drop_set = &drop_set;
                    let mut map = |operand: Operand, mode: LinearUse| -> Operand {
                        if mode == LinearUse::Consume {
                            if let Operand::Value(value) = operand {
                                if drop_set.contains(&value) {
                                    let class = builder
                                        .function
                                        .value_classes
                                        .get(&value)
                                        .copied()
                                        .unwrap_or(ValueClass::Scalar);
                                    match builder.fresh_value(class) {
                                        Ok(clone_value) => {
                                            pending.push(Inst::new(
                                                InstKind::Clone(Operand::Value(value)),
                                                vec![clone_value],
                                                inst.line,
                                            ));
                                            return Operand::Value(clone_value);
                                        }
                                        Err(_) => failed = true,
                                    }
                                }
                            }
                        }
                        operand
                    };
                    map_inst_operands(&mut inst.kind, &mut map);
                }
                if failed {
                    return Err(BuildError::ValueIdOverflow);
                }
                new_insts.extend(pending);
                new_insts.push(inst);
            }
            let clone_line = match &builder.blocks[bi].term {
                Terminator::Await { line, .. } => *line,
                _ => Line::INTERNAL,
            };
            let mut term = std::mem::replace(
                &mut builder.blocks[bi].term,
                Terminator::Unreachable,
            );
            let mut pending = Vec::new();
            let mut failed = false;
            {
                let drop_set = &drop_set;
                let mut map = |operand: Operand, mode: LinearUse| -> Operand {
                    if mode == LinearUse::Consume {
                        if let Operand::Value(value) = operand {
                            if drop_set.contains(&value) {
                                let class = builder
                                    .function
                                    .value_classes
                                    .get(&value)
                                    .copied()
                                    .unwrap_or(ValueClass::Scalar);
                                match builder.fresh_value(class) {
                                    Ok(clone_value) => {
                                        pending.push(Inst::new(
                                            InstKind::Clone(Operand::Value(value)),
                                            vec![clone_value],
                                            clone_line,
                                        ));
                                        return Operand::Value(clone_value);
                                    }
                                    Err(_) => failed = true,
                                }
                            }
                        }
                    }
                    operand
                };
                map_term_operands(&mut term, &mut map);
            }
            if failed {
                return Err(BuildError::ValueIdOverflow);
            }
            new_insts.extend(pending);
            builder.blocks[bi].insts = new_insts;
            builder.blocks[bi].term = term;
        }

        // 5. Compute block-level liveness for the drop-needed values.
        let n = builder.blocks.len();
        let mut infos: Vec<LinearBlockInfo> = Vec::with_capacity(n);
        for bi in 0..n {
            let block = &builder.blocks[bi];
            let mut info = LinearBlockInfo::default();
            for &param in &block.params {
                if drop_set.contains(&param) {
                    info.defs.insert(param);
                    info.def_pos.insert(param, 0);
                }
            }
            for (ii, inst) in block.insts.iter().enumerate() {
                for &result in &inst.results {
                    if drop_set.contains(&result) {
                        info.defs.insert(result);
                        info.def_pos.insert(result, ii + 1);
                    }
                }
                let mut tmp = inst.kind.clone();
                map_inst_operands(&mut tmp, &mut |operand, _| {
                    if let Operand::Value(value) = operand {
                        if drop_set.contains(&value) {
                            info.uses.insert(value);
                            info.last_use.insert(value, ii + 1);
                        }
                    }
                    operand
                });
                if let InstKind::TestPattern { pattern, .. }
                | InstKind::BindPattern { pattern, .. } = &inst.kind
                {
                    if let Some(pattern) = builder.function.patterns.get(pattern.index()) {
                        visit_pattern_operand_refs(pattern, &mut |operand| {
                            if let Operand::Value(value) = operand {
                                if drop_set.contains(&value) {
                                    info.uses.insert(value);
                                    info.last_use.insert(value, ii + 1);
                                }
                            }
                        });
                    }
                }
            }
            let term_pos = block.insts.len() + 1;
            let mut tmp = block.term.clone();
            map_term_operands(&mut tmp, &mut |operand, _| {
                if let Operand::Value(value) = operand {
                    if drop_set.contains(&value) {
                        info.uses.insert(value);
                        info.last_use.insert(value, term_pos);
                    }
                }
                operand
            });
            infos.push(info);
        }

        let edges: Vec<Vec<(EdgeKind, BlockId)>> =
            builder.blocks.iter().map(block_edges).collect();
        let mut live_in: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
        let mut live_out: Vec<BTreeSet<ValueId>> = vec![BTreeSet::new(); n];
        loop {
            let mut changed = false;
            for bi in 0..n {
                let mut out = BTreeSet::new();
                for &(_, target) in &edges[bi] {
                    if let Some(incoming) = live_in.get(target.index()) {
                        out.extend(incoming.iter().copied());
                    }
                }
                let mut incoming = BTreeSet::new();
                for &value in &infos[bi].uses {
                    if !infos[bi].defs.contains(&value) {
                        incoming.insert(value);
                    }
                }
                for &value in &out {
                    if !infos[bi].defs.contains(&value) {
                        incoming.insert(value);
                    }
                }
                if out != live_out[bi] {
                    live_out[bi] = out;
                    changed = true;
                }
                if incoming != live_in[bi] {
                    live_in[bi] = incoming;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // 6. Plan block-local and edge-local cleanup Drops.
        let mut block_drops: Vec<Vec<(usize, ValueId)>> = vec![Vec::new(); n];
        let mut edge_drops: BTreeMap<(usize, EdgeKind, BlockId), Vec<ValueId>> =
            BTreeMap::new();
        for bi in 0..n {
            let mut active: BTreeSet<ValueId> = infos[bi].defs.clone();
            active.extend(live_in[bi].iter().copied());
            let term_pos = builder.blocks[bi].insts.len() + 1;
            for value in active {
                if !drop_set.contains(&value) {
                    continue;
                }
                let is_live_out = live_out[bi].contains(&value);
                if is_live_out {
                    for &(kind, target) in &edges[bi] {
                        let needed = live_in
                            .get(target.index())
                            .is_some_and(|set| set.contains(&value));
                        if !needed {
                            if kind == EdgeKind::AwaitResume {
                                block_drops[target.index()].push((0, value));
                            } else {
                                edge_drops
                                    .entry((bi, kind, target))
                                    .or_default()
                                    .push(value);
                            }
                        }
                    }
                } else {
                    let pos = infos[bi]
                        .last_use
                        .get(&value)
                        .copied()
                        .or_else(|| infos[bi].def_pos.get(&value).copied());
                    if let Some(pos) = pos {
                        if pos == term_pos {
                            for &(kind, target) in &edges[bi] {
                                if kind == EdgeKind::AwaitResume {
                                    block_drops[target.index()].push((0, value));
                                } else {
                                    edge_drops
                                        .entry((bi, kind, target))
                                        .or_default()
                                        .push(value);
                                }
                            }
                        } else {
                            block_drops[bi].push((pos, value));
                        }
                    }
                }
            }
        }

        // 7. Apply block-local drops (stable position order, reverse value
        //    creation order at each cleanup point).
        for bi in 0..n {
            let mut drops = std::mem::take(&mut block_drops[bi]);
            drops.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1 .0.cmp(&a.1 .0)));
            let insts = std::mem::take(&mut builder.blocks[bi].insts);
            let len = insts.len();
            let mut new_insts = Vec::with_capacity(len + drops.len());
            let mut drop_index = 0usize;
            for pos in 0..=len {
                while drop_index < drops.len() && drops[drop_index].0 == pos {
                    let value = drops[drop_index].1;
                    new_insts.push(Inst::new(
                        builder.cleanup_inst(value),
                        Vec::new(),
                        Line::INTERNAL,
                    ));
                    drop_index += 1;
                }
                if pos < len {
                    new_insts.push(insts[pos].clone());
                }
            }
            builder.blocks[bi].insts = new_insts;
        }

        // 8. Apply edge-local drops with edge blocks, and retarget error,
        //    switch, branch, and jump edges deterministically.
        for bi in 0..n {
            let mut block_edge_drops: BTreeMap<(EdgeKind, BlockId), Vec<ValueId>> =
                BTreeMap::new();
            for key in edge_drops.keys() {
                if key.0 == bi {
                    block_edge_drops
                        .entry((key.1, key.2))
                        .or_default()
                        .extend(edge_drops[key].iter().copied());
                }
            }
            for drops in block_edge_drops.values_mut() {
                drops.sort_by(|a, b| b.0.cmp(&a.0));
                drops.dedup();
            }
            let inst_error_drops: BTreeMap<BlockId, Vec<ValueId>> = block_edge_drops
                .iter()
                .filter_map(|((kind, target), drops)| {
                    (*kind == EdgeKind::InstError).then(|| (*target, drops.clone()))
                })
                .collect();
            if !inst_error_drops.is_empty() {
                let mut bridges: BTreeMap<BlockId, BlockId> = BTreeMap::new();
                for (&target, drops) in &inst_error_drops {
                    let bridge = builder.create_error_bridge(target, drops)?;
                    bridges.insert(target, bridge);
                }
                for inst in &mut builder.blocks[bi].insts {
                    if let Some(target) = inst.error_edge {
                        if let Some(&bridge) = bridges.get(&target) {
                            inst.error_edge = Some(bridge);
                        }
                    }
                }
            }
            // Terminator edges.
            let term = builder.blocks[bi].term.clone();
            let mut new_term = term;
            match &mut new_term {
                Terminator::Jump(target, args) => {
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::Jump, *target))
                    {
                        // Move a pending loop safepoint marker onto the drop
                        // bridge so drops run before the cancellation/collector
                        // check and the new back-edge block carries the marker.
                        let moved_safepoint = builder.blocks[bi].insts.last().and_then(|inst| {
                            matches!(inst.kind, InstKind::Safepoint | InstKind::SafepointWaived)
                                .then_some(())
                        });
                        let marker = if moved_safepoint.is_some() {
                            builder.blocks[bi].insts.pop()
                        } else {
                            None
                        };
                        let bridge = builder.create_edge_block(*target, args.len(), drops)?;
                        if let Some(marker) = marker {
                            builder.blocks[bridge.index()].insts.push(marker);
                        }
                        *target = bridge;
                    }
                }
                Terminator::Branch {
                    then_target,
                    else_target,
                    ..
                } => {
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::BranchThen, then_target.0))
                    {
                        let bridge =
                            builder.create_edge_block(then_target.0, then_target.1.len(), drops)?;
                        then_target.0 = bridge;
                    }
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::BranchElse, else_target.0))
                    {
                        let bridge =
                            builder.create_edge_block(else_target.0, else_target.1.len(), drops)?;
                        else_target.0 = bridge;
                    }
                }
                Terminator::Switch { cases, default, .. } => {
                    for (case_index, case) in cases.iter_mut().enumerate() {
                        if let Some(drops) = block_edge_drops
                            .get(&(EdgeKind::SwitchCase(case_index), case.target))
                        {
                            let bridge =
                                builder.create_edge_block(case.target, case.args.len(), drops)?;
                            case.target = bridge;
                        }
                    }
                    if let Some(drops) =
                        block_edge_drops.get(&(EdgeKind::SwitchDefault, default.0))
                    {
                        let bridge =
                            builder.create_edge_block(default.0, default.1.len(), drops)?;
                        default.0 = bridge;
                    }
                }
                Terminator::Await { error_edge, .. } => {
                    if let Some(target) = *error_edge {
                        if let Some(drops) =
                            block_edge_drops.get(&(EdgeKind::AwaitError, target))
                        {
                            let bridge = builder.create_error_bridge(target, drops)?;
                            *error_edge = Some(bridge);
                        }
                    }
                }
                Terminator::Return(_)
                | Terminator::Flow { .. }
                | Terminator::Throw { .. }
                | Terminator::Unreachable => {}
            }
            builder.blocks[bi].term = new_term;
        }
        Ok(())
}

// ---- unreachable-block compaction -------------------------------------------

pub(super) fn prune_unreachable(builder: &mut Builder) {
        let n = builder.blocks.len();
        let mut reachable = vec![false; n];
        let mut stack = vec![builder.entry.index()];
        while let Some(index) = stack.pop() {
            if index >= n || reachable[index] {
                continue;
            }
            reachable[index] = true;
            let mut successors = Vec::new();
            collect_successors(&builder.blocks[index], &mut successors);
            for target in successors {
                let target = target.index();
                if target < n && !reachable[target] {
                    stack.push(target);
                }
            }
        }

        let mut map: Vec<Option<BlockId>> = vec![None; n];
        let mut blocks = Vec::new();
        let mut terminated = Vec::new();
        for index in 0..n {
            if reachable[index] {
                map[index] = Some(BlockId(blocks.len() as u32));
                blocks.push(builder.blocks[index].clone());
                terminated.push(builder.terminated[index]);
            }
        }

        let remap = |target: BlockId| -> BlockId {
            map[target.index()].expect("terminator target must be reachable")
        };
        for block in &mut blocks {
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
                if let Some(target) = inst.error_edge {
                    inst.error_edge = Some(remap(target));
                }
            }
        }

        builder.blocks = blocks;
        builder.terminated = terminated;
        builder.entry = map[builder.entry.index()].expect("entry block is reachable");
}

// ---- shared operand mapping / branch classification -------------------------

fn collect_successors(block: &Block, out: &mut Vec<BlockId>) {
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
            if let Some(target) = error_edge {
                out.push(*target);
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


#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinearUse {
    Borrow,
    Consume,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum EdgeKind {
    Jump,
    BranchThen,
    BranchElse,
    SwitchCase(usize),
    SwitchDefault,
    AwaitResume,
    AwaitError,
    InstError,
}

#[derive(Default)]
struct LinearBlockInfo {
    defs: BTreeSet<ValueId>,
    def_pos: BTreeMap<ValueId, usize>,
    uses: BTreeSet<ValueId>,
    last_use: BTreeMap<ValueId, usize>,
}

fn block_edges(block: &Block) -> Vec<(EdgeKind, BlockId)> {
    let mut out = Vec::new();
    match &block.term {
        Terminator::Jump(target, _) => out.push((EdgeKind::Jump, *target)),
        Terminator::Branch {
            then_target,
            else_target,
            ..
        } => {
            out.push((EdgeKind::BranchThen, then_target.0));
            out.push((EdgeKind::BranchElse, else_target.0));
        }
        Terminator::Switch { cases, default, .. } => {
            for (index, case) in cases.iter().enumerate() {
                out.push((EdgeKind::SwitchCase(index), case.target));
            }
            out.push((EdgeKind::SwitchDefault, default.0));
        }
        Terminator::Await {
            resume, error_edge, ..
        } => {
            out.push((EdgeKind::AwaitResume, resume.0));
            if let Some(target) = *error_edge {
                out.push((EdgeKind::AwaitError, target));
            }
        }
        Terminator::Return(_) | Terminator::Flow { .. } | Terminator::Throw { .. } | Terminator::Unreachable => {}
    }
    for inst in &block.insts {
        if let Some(target) = inst.error_edge {
            out.push((EdgeKind::InstError, target));
        }
    }
    out
}

fn map_place_operands(
    place: &mut Place,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    for segment in &mut place.segments {
        if let PlaceSegment::Index(operand) = segment {
            *operand = f(*operand, LinearUse::Borrow);
        }
    }
}

fn map_slice_operands(
    bounds: &mut SliceBounds,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    if let Some(operand) = bounds.start.as_mut() {
        *operand = f(*operand, LinearUse::Borrow);
    }
    if let Some(operand) = bounds.stop.as_mut() {
        *operand = f(*operand, LinearUse::Borrow);
    }
    if let Some(operand) = bounds.step.as_mut() {
        *operand = f(*operand, LinearUse::Borrow);
    }
}

fn map_inst_operands(
    kind: &mut InstKind,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    match kind {
        InstKind::Const(_)
        | InstKind::ParamBound(_)
        | InstKind::LoadSlot(_)
        | InstKind::MakeClosure(_)
        | InstKind::Safepoint
        | InstKind::SafepointWaived
        | InstKind::CleanupPoint(_)
        | InstKind::ClearRange { .. }
        | InstKind::IterNext { .. }
        | InstKind::Raise { .. }
        | InstKind::LoadUndefined(_) => {}
        InstKind::Clone(operand)
        | InstKind::Truthy(operand)
        | InstKind::Guard(operand)
        | InstKind::CheckConstructHead(operand)
        | InstKind::ValidateMapKey(operand)
        | InstKind::ValidateEnumerate(operand) => {
            *operand = f(*operand, LinearUse::Borrow);
        }
        InstKind::Drop(operand) => *operand = f(*operand, LinearUse::Consume),
        InstKind::StoreSlot { value, .. } => {
            *value = f(*value, LinearUse::Consume);
        }
        InstKind::Unary { value, .. } => *value = f(*value, LinearUse::Borrow),
        InstKind::Binary { lhs, rhs, .. } => {
            *lhs = f(*lhs, LinearUse::Borrow);
            *rhs = f(*rhs, LinearUse::Borrow);
        }
        InstKind::Index { base, key } => {
            *base = f(*base, LinearUse::Borrow);
            *key = f(*key, LinearUse::Borrow);
        }
        InstKind::GetAttr { base, .. } => *base = f(*base, LinearUse::Borrow),
        InstKind::Slice { base, bounds } => {
            *base = f(*base, LinearUse::Borrow);
            map_slice_operands(bounds, f);
        }
        InstKind::Format(parts) => {
            for part in parts {
                if let FormatPart::Value(operand) = part {
                    *operand = f(*operand, LinearUse::Borrow);
                }
            }
        }
        InstKind::MakeList(elems) => {
            for elem in elems {
                *elem = f(*elem, LinearUse::Consume);
            }
        }
        InstKind::MakeMap(pairs) => {
            for (key, value) in pairs {
                *key = f(*key, LinearUse::Consume);
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::PrepareConstructHead { head, .. } => {
            *head = f(*head, LinearUse::Consume);
        }
        InstKind::Construct { head, fields } => {
            match head {
                ConstructHead::Value(operand) => {
                    *operand = f(*operand, LinearUse::Consume);
                }
                ConstructHead::Dotted {
                    head,
                    variant_selected,
                    ..
                } => {
                    *head = f(*head, LinearUse::Consume);
                    *variant_selected = f(*variant_selected, LinearUse::Consume);
                }
            }
            for (_, value) in fields {
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::Call {
            callee,
            args,
            kwargs,
        } => {
            *callee = f(*callee, LinearUse::Consume);
            for arg in args {
                *arg = f(*arg, LinearUse::Consume);
            }
            for (_, value) in kwargs {
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::MethodCall {
            receiver,
            args,
            kwargs,
            ..
        } => {
            match receiver {
                MethodReceiver::Value(operand) => {
                    *operand = f(*operand, LinearUse::Consume);
                }
                MethodReceiver::Place(place) => map_place_operands(place, f),
            }
            for arg in args {
                *arg = f(*arg, LinearUse::Consume);
            }
            for (_, value) in kwargs {
                *value = f(*value, LinearUse::Consume);
            }
        }
        InstKind::AssignPlace { place, value, .. } => {
            map_place_operands(place, f);
            *value = f(*value, LinearUse::Consume);
        }
        InstKind::TestPattern { value, .. } => *value = f(*value, LinearUse::Borrow),
        InstKind::BindPattern { value, .. } => *value = f(*value, LinearUse::Consume),
        InstKind::ResolveVariantHead { head, .. } => *head = f(*head, LinearUse::Borrow),
        InstKind::NoMatch(value) => *value = f(*value, LinearUse::Borrow),
        InstKind::RangePrepare { start, stop, step } => {
            *start = f(*start, LinearUse::Consume);
            *stop = f(*stop, LinearUse::Consume);
            if let Some(operand) = step {
                *operand = f(*operand, LinearUse::Consume);
            }
        }
        InstKind::RangeNext { state } => *state = f(*state, LinearUse::Consume),
        InstKind::IterPrepare { iter, .. } => *iter = f(*iter, LinearUse::Consume),
        InstKind::Throw(value) => *value = f(*value, LinearUse::Consume),
    }
}

fn map_term_operands(
    term: &mut Terminator,
    f: &mut impl FnMut(Operand, LinearUse) -> Operand,
) {
    match term {
        Terminator::Jump(_, args) => {
            for arg in args {
                *arg = f(*arg, LinearUse::Consume);
            }
        }
        Terminator::Branch {
            cond,
            then_target,
            else_target,
        } => {
            *cond = f(*cond, LinearUse::Borrow);
            for arg in &mut then_target.1 {
                *arg = f(*arg, LinearUse::Consume);
            }
            for arg in &mut else_target.1 {
                *arg = f(*arg, LinearUse::Consume);
            }
        }
        Terminator::Switch {
            scrutinee,
            cases,
            default,
        } => {
            *scrutinee = f(*scrutinee, LinearUse::Borrow);
            for case in cases {
                case.value = f(case.value, LinearUse::Borrow);
                for arg in &mut case.args {
                    *arg = f(*arg, LinearUse::Consume);
                }
            }
            for arg in &mut default.1 {
                *arg = f(*arg, LinearUse::Consume);
            }
        }
        Terminator::Return(Some(value)) => {
            *value = f(*value, LinearUse::Consume);
        }
        Terminator::Return(None) | Terminator::Flow { .. } | Terminator::Unreachable => {}
        Terminator::Throw { value, .. } => {
            *value = f(*value, LinearUse::Consume);
        }
        Terminator::Await { task, .. } => {
            *task = f(*task, LinearUse::Borrow);
        }
    }
}

fn visit_pattern_operand_refs(pattern: &Pattern, visit: &mut impl FnMut(Operand)) {
    match pattern {
        Pattern::List(items) => {
            for item in items {
                visit_pattern_operand_refs(item, visit);
            }
        }
        Pattern::Variant {
            fields,
            resolved_head,
            ..
        } => {
            if let Some(operand) = resolved_head {
                visit(*operand);
            }
            for (_, field) in fields {
                visit_pattern_operand_refs(field, visit);
            }
        }
        _ => {}
    }
}

/// Whether every path from a linear value definition reaches exactly one
/// consumption before any sink/redefinition, and no path can reach two
/// consumption sites. Such values need no Clone/Drop repair: the verifier's
/// per-path linear dataflow accepts the direct consumes (for example a loop
/// item consumed by the body pattern on the next-iteration edge and by the
/// exhaustion drop on the done edge).
fn branch_exclusive_linear_consumes(
    blocks: &[Block],
    _value: ValueId,
    def_bi: usize,
    def_pos: usize,
    sites: &[(usize, usize)],
) -> bool {
    // Keep the direct multi-consume optimization to plain CFGs: any
    // exceptional edge or await error edge can observe a value before its
    // branch-local consume/drop, where Clone/Drop repair is required.
    if blocks.iter().any(|block| {
        block.insts.iter().any(|inst| inst.error_edge.is_some())
            || matches!(
                block.term,
                Terminator::Await {
                    error_edge: Some(_),
                    ..
                }
            )
    }) {
        return false;
    }
    let n = blocks.len();
    let mut positions: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(bi, pos) in sites {
        if bi >= n {
            return false;
        }
        positions[bi].push(pos);
    }
    for list in &mut positions {
        list.sort_unstable();
        if list.windows(2).any(|pair| pair[0] == pair[1]) {
            return false;
        }
    }
    if positions[def_bi].iter().any(|&pos| pos <= def_pos) {
        return false;
    }
    fn dfs(
        blocks: &[Block],
        positions: &[Vec<usize>],
        def_bi: usize,
        block_idx: usize,
        start_pos: usize,
        visiting: &mut [bool],
    ) -> bool {
        if block_idx == def_bi && start_pos == 0 {
            return true;
        }
        if block_idx >= blocks.len() || visiting[block_idx] {
            return false;
        }
        visiting[block_idx] = true;
        let block = &blocks[block_idx];
        for (ii, inst) in block.insts.iter().enumerate() {
            let pos = ii + 1;
            if pos <= start_pos {
                continue;
            }
            if positions[block_idx].binary_search(&pos).is_ok() {
                visiting[block_idx] = false;
                return true;
            }
            if inst.error_edge.is_some() {
                visiting[block_idx] = false;
                return false;
            }
        }
        let term_pos = block.insts.len() + 1;
        if positions[block_idx].binary_search(&term_pos).is_ok() {
            visiting[block_idx] = false;
            return true;
        }
        let ok = match &block.term {
            Terminator::Jump(target, _) => {
                dfs(blocks, positions, def_bi, target.index(), 0, visiting)
            }
            Terminator::Branch {
                then_target,
                else_target,
                ..
            } => {
                dfs(blocks, positions, def_bi, then_target.0.index(), 0, visiting)
                    && dfs(blocks, positions, def_bi, else_target.0.index(), 0, visiting)
            }
            Terminator::Switch { cases, default, .. } => {
                cases.iter().all(|case| {
                    dfs(blocks, positions, def_bi, case.target.index(), 0, visiting)
                }) && dfs(blocks, positions, def_bi, default.0.index(), 0, visiting)
            }
            Terminator::Await {
                resume, error_edge, ..
            } => {
                error_edge.is_none()
                    && dfs(blocks, positions, def_bi, resume.0.index(), 0, visiting)
            }
            Terminator::Return(_)
            | Terminator::Flow { .. }
            | Terminator::Throw { .. }
            | Terminator::Unreachable => false,
        };
        visiting[block_idx] = false;
        ok
    }
    let mut visiting = vec![false; n];
    dfs(blocks, &positions, def_bi, def_bi, def_pos, &mut visiting)
}
