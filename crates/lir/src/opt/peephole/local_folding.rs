//! Peephole rule family: local folding.
//!
//! Rules are invoked by the pass driver in the original rule order; each rule
//! updates the shared keep-set / changed flag on `Peephole`.

use super::*;

impl Peephole<'_> {
    pub(super) fn rule_1(&mut self) {
        // Rule 1: forward a forwardable LOAD_LOCAL temp into direct
        // local-register reads, and remove the load plus its dead clear.
        // Multiple uses are forwarded only for proven scalar values in
        // the same straight-line region so the lexical local stays
        // unmodified until every use.
        let index = self.build_use_index();
        for i in 0..self.len {
            if !self.keep[i]
                || self.function.insts[i].op != CoreOp::LoadLocal
                || !self.forwardable_loads.get(i).copied().unwrap_or(false)
            {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Local(local)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let mut total_uses = 0usize;
            let mut use_sites: Vec<(usize, bool)> = Vec::new();
            let mut max_use = i;
            let mut has_early_use = false;
            for site in index.reads(dst) {
                let j = site.index;
                if !self.keep[j] || j == i {
                    continue;
                }
                let inst = &self.function.insts[j];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(dst) {
                    continue;
                }
                let direct = inst_direct_read_count(inst, dst);
                let desc = self.inst_descriptor_use_count(inst, dst);
                if direct + desc > 0 {
                    total_uses += direct + desc;
                    if j < i {
                        has_early_use = true;
                    }
                    max_use = max_use.max(j);
                    use_sites.push((j, desc > 0));
                }
            }
            if has_early_use {
                continue;
            }
            let local16 = local.0;
            if total_uses == 0 {
                self.scalar_regs.remove(&dst);
                self.keep[i] = false;
                for k in index.clears(dst) {
                    if self.keep[k]
                        && self.function.insts[k].op == CoreOp::LoadNone
                        && self.function.insts[k].a == LirOperand::Register(dst)
                    {
                        self.keep[k] = false;
                    }
                }
                self.changed = true;
                continue;
            }
            let multi_use = total_uses > 1;
            let mut pattern_read_multi = false;
            if multi_use && !self.scalar_regs.contains(&dst) {
                pattern_read_multi = use_sites.iter().all(|&(j, descriptor_site)| {
                    if descriptor_site {
                        return false;
                    }
                    let inst = &self.function.insts[j];
                    if inst_direct_read_count(inst, dst) == 0 {
                        return false;
                    }
                    match inst.op {
                        CoreOp::Add
                        | CoreOp::Sub
                        | CoreOp::Mul
                        | CoreOp::Div
                        | CoreOp::Rem
                        | CoreOp::Pow
                        | CoreOp::BitAnd
                        | CoreOp::BitOr
                        | CoreOp::BitXor
                        | CoreOp::Shl
                        | CoreOp::Shr
                        | CoreOp::Eq
                        | CoreOp::NotEq
                        | CoreOp::Lt
                        | CoreOp::LtEq
                        | CoreOp::Gt
                        | CoreOp::GtEq
                        | CoreOp::In
                        | CoreOp::UnaryNeg
                        | CoreOp::UnaryNot
                        | CoreOp::UnaryBitNot
                        | CoreOp::Truthy
                        | CoreOp::GetIndex
                        | CoreOp::GetAttr
                        | CoreOp::Slice
                        | CoreOp::JumpIfFalse
                        | CoreOp::BindPattern
                        | CoreOp::NoMatch => true,
                        CoreOp::TestPattern => match inst.a {
                            LirOperand::PatternDesc(pattern) => self.function.patterns
                                .get(pattern as usize)
                                .is_some_and(|desc| {
                                    !pattern_binds_register(desc, local.0)
                                }),
                            _ => false,
                        },
                        _ => false,
                    }
                });
                if !pattern_read_multi {
                    continue;
                }
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                max_use,
                true,
            ) && !pattern_read_multi
            {
                continue;
            }
            // MOVE_REG takes its source (clearing it) and STORE_GLOBAL
            // takes the source register; forwarding a local load into
            // those slots would move out of the lexical local.
            if use_sites.iter().any(|&(j, _)| {
                !self.keep[j]
                    || matches!(
                        self.function.insts[j].op,
                        CoreOp::MoveReg | CoreOp::StoreGlobal
                    )
            }) {
                continue;
            }
            if pattern_read_multi {
                if self.facts.captured_locals
                    .contains(&LocalId(local16))
                {
                    continue;
                }
                if self.function.for_descs.iter().any(|desc| match desc {
                    ForDesc::IterNext { item, .. } => *item == local16,
                    ForDesc::RangeNext {
                        item, next_state, ..
                    } => *item == local16 || *next_state == local16,
                    _ => false,
                }) {
                    continue;
                }
                if self.function.awaits
                    .iter()
                    .any(|meta| meta.result_register == local16)
                {
                    continue;
                }
                if (0..self.len).any(|k| {
                    self.keep[k]
                        && k != i
                        && self.inst_clobbers_local(&self.function.insts[k], local16)
                }) {
                    continue;
                }
            } else if multi_use {
                if (i + 1..=max_use).any(|k| {
                    self.keep[k] && self.inst_clobbers_local(&self.function.insts[k], local16)
                }) {
                    continue;
                }
            } else if (i + 1..max_use)
                .any(|k| self.keep[k] && self.inst_clobbers_local(&self.function.insts[k], local16))
            {
                continue;
            }
            let mut rewritten_any = false;
            let mut ok = true;
            for &(j, descriptor_site) in &use_sites {
                if descriptor_site {
                    let inst = self.function.insts[j].clone();
                    if self.rewrite_inst_descriptor_uses(&inst, dst, local16) == 0 {
                        ok = false;
                        break;
                    }
                }
                if inst_direct_read_count(&self.function.insts[j], dst) > 0
                    && rewrite_inst_direct_reads(&mut self.function.insts[j], dst, local16) == 0
                {
                    ok = false;
                    break;
                }
                if matches!(self.function.insts[j].op, CoreOp::GetIndex | CoreOp::GetAttr)
                    && self.function.insts[j].b == LirOperand::Register(local16)
                {
                    match self.function.insts[j].c {
                        LirOperand::IndexDesc(index) => {
                            if let Some(desc) = self.function.index_descs.get_mut(index as usize) {
                                desc.consume_base = false;
                            }
                        }
                        LirOperand::AttrDesc(index) => {
                            if let Some(desc) = self.function.attr_descs.get_mut(index as usize) {
                                desc.consume_base = false;
                            }
                        }
                        _ => {}
                    }
                }
                rewritten_any = true;
            }
            if !ok || !rewritten_any {
                continue;
            }
            self.scalar_regs.remove(&dst);
            self.keep[i] = false;
            for k in index.clears(dst) {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(dst)
                {
                    self.keep[k] = false;
                }
            }
            // A local-to-same-local copy produced by forwarding is a
            // no-op.
            if use_sites.len() == 1 {
                let j = use_sites[0].0;
                if self.function.insts[j].op == CoreOp::StoreLocal
                    && self.function.insts[j].a == LirOperand::Local(local)
                    && self.function.insts[j].b == LirOperand::Register(local16)
                {
                    self.keep[j] = false;
                }
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_2(&mut self) {
        // Rule 2: fold an operation result directly into the local slot
        // of its STORE_LOCAL. For scalar results, later straight-line
        // uses in the same block can read the local register directly.
        let index = self.build_use_index();
        for i in 0..self.len {
            if !self.keep[i] || !is_local_foldable_producer(self.function.insts[i].op) {
                continue;
            }
            let LirOperand::Register(dst) = self.function.insts[i].a else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let mut use_sites: Vec<(usize, bool, bool)> = Vec::new();
            let mut store_site: Option<(usize, LocalId)> = None;
            let mut ok = true;
            for site in index.reads(dst) {
                let j = site.index;
                if !self.keep[j] || j == i {
                    continue;
                }
                let inst = &self.function.insts[j];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(dst) {
                    continue;
                }
                let direct = inst_direct_read_count(inst, dst);
                let desc = self.inst_descriptor_use_count(inst, dst);
                if direct + desc == 0 {
                    continue;
                }
                if inst.op == CoreOp::StoreLocal
                    && direct == 1
                    && desc == 0
                    && inst.b == LirOperand::Register(dst)
                {
                    let LirOperand::Local(local) = inst.a else {
                        ok = false;
                        break;
                    };
                    if store_site.is_some() {
                        ok = false;
                        break;
                    }
                    store_site = Some((j, local));
                } else {
                    use_sites.push((j, desc > 0, direct > 0));
                }
            }
            let Some((store_index, local)) = store_site else {
                continue;
            };
            if !ok || store_index <= i {
                continue;
            }
            let all_use_count = use_sites.len();
            let extra_uses: Vec<(usize, bool, bool)> = use_sites
                .into_iter()
                .filter(|&(j, _, _)| j > i)
                .collect();
            if extra_uses.len() != all_use_count {
                continue;
            }
            let has_extra = !extra_uses.is_empty();
            if has_extra {
                if !self.scalar_regs.contains(&dst) {
                    continue;
                }
                if extra_uses.iter().any(|&(j, _, _)| {
                    j <= store_index
                        || matches!(
                            self.function.insts[j].op,
                            CoreOp::MoveReg | CoreOp::StoreGlobal
                        )
                }) {
                    continue;
                }
            }
            let max_use = extra_uses
                .iter()
                .map(|&(j, _, _)| j)
                .max()
                .unwrap_or(store_index);
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                max_use,
                true,
            ) {
                continue;
            }
            let mut intervening_ok = true;
            if has_extra {
                for k in (i + 1)..store_index {
                    if !self.keep[k] {
                        continue;
                    }
                    let k_inst = &self.function.insts[k];
                    if k_inst.op != CoreOp::LoadNone
                        || self.inst_clobbers_local(k_inst, local.0)
                        || inst_direct_read_count(k_inst, local.0) > 0
                        || self.inst_descriptor_use_count(k_inst, local.0) > 0
                    {
                        intervening_ok = false;
                        break;
                    }
                }
            } else {
                for k in (i + 1)..store_index {
                    if !self.keep[k] {
                        continue;
                    }
                    let k_inst = &self.function.insts[k];
                    if k_inst.op != CoreOp::LoadNone
                        || k_inst.a == LirOperand::Register(local.0)
                    {
                        intervening_ok = false;
                        break;
                    }
                }
            }
            if !intervening_ok {
                continue;
            }
            if has_extra {
                let mut local_clear = false;
                for k in (store_index + 1)..=max_use {
                    if self.keep[k] && self.inst_clobbers_local(&self.function.insts[k], local.0) {
                        local_clear = true;
                        break;
                    }
                }
                if local_clear {
                    continue;
                }
                let mut rewritten_ok = true;
                for &(j, descriptor_site, direct_site) in &extra_uses {
                    if descriptor_site {
                        let inst = self.function.insts[j].clone();
                        if self.rewrite_inst_descriptor_uses(&inst, dst, local.0) == 0 {
                            rewritten_ok = false;
                            break;
                        }
                    }
                    if direct_site
                        && rewrite_inst_direct_reads(&mut self.function.insts[j], dst, local.0) == 0
                    {
                        rewritten_ok = false;
                        break;
                    }
                }
                if !rewritten_ok {
                    continue;
                }
            }
            self.scalar_regs.remove(&dst);
            self.function.insts[i].a = LirOperand::Register(local.0);
            self.keep[store_index] = false;
            for k in index.clears(dst) {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(dst)
                {
                    self.keep[k] = false;
                }
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_2b(&mut self) {
        // Rule 2b: fold a loop-iteration item temp directly into the
        // local target when the only use is the immediately following
        // STORE_LOCAL target bind.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::ForNext {
                continue;
            }
            let LirOperand::ForDesc(desc_idx) = self.function.insts[i].b else {
                continue;
            };
            let Some(item) = self.function.for_descs
                .get(desc_idx as usize)
                .and_then(|desc| desc.item_register())
            else {
                continue;
            };
            if item < self.function.local_count {
                continue;
            }
            let mut total_uses = 0usize;
            let mut use_site: Option<usize> = None;
            for j in 0..self.len {
                if !self.keep[j] || j == i {
                    continue;
                }
                let inst = &self.function.insts[j];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(item) {
                    continue;
                }
                let uses = inst_direct_read_count(inst, item)
                    + self.inst_descriptor_use_count(inst, item);
                if uses > 0 {
                    total_uses += uses;
                    if use_site.is_none() {
                        use_site = Some(j);
                    }
                }
            }
            if total_uses != 1 {
                continue;
            }
            let Some(j) = use_site else { continue };
            if j <= i
                || has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    j,
                    true,
                )
            {
                continue;
            }
            let store = &self.function.insts[j];
            if store.op != CoreOp::StoreLocal || store.b != LirOperand::Register(item) {
                continue;
            }
            let LirOperand::Local(local) = store.a else {
                continue;
            };
            let mut intervening_ok = true;
            for k in (i + 1)..j {
                if !self.keep[k] {
                    continue;
                }
                let inst = &self.function.insts[k];
                let is_safe_load = inst.op == CoreOp::LoadConst
                    || (inst.op == CoreOp::LoadLocal
                        && self.forwardable_loads.get(k).copied().unwrap_or(false)
                        && inst.b != LirOperand::Local(local)
                        && matches!(inst.a, LirOperand::Register(dst) if dst != local.0));
                if !is_safe_load
                    || inst_direct_read_count(inst, item) > 0
                    || self.inst_descriptor_use_count(inst, item) > 0
                    || self.inst_clobbers_local(inst, local.0)
                    || inst_direct_read_count(inst, local.0) > 0
                    || self.inst_descriptor_use_count(inst, local.0) > 0
                {
                    intervening_ok = false;
                    break;
                }
            }
            if !intervening_ok {
                continue;
            }
            match self.function.for_descs.get_mut(desc_idx as usize) {
                Some(ForDesc::IterNext { item: item_reg, .. })
                | Some(ForDesc::RangeNext { item: item_reg, .. }) => {
                    *item_reg = local.0;
                }
                _ => continue,
            }
            self.keep[j] = false;
            for k in 0..self.len {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(item)
                {
                    self.keep[k] = false;
                }
            }
            self.changed = true;
        }
    }
}
