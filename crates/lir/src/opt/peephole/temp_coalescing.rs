//! Peephole rule family: temp coalescing.
//!
//! Rules are invoked by the pass driver in the original rule order; each rule
//! updates the shared keep-set / changed flag on `Peephole`.

use super::*;

impl Peephole<'_> {
    pub(super) fn rule_0(&mut self) {
        // Rule 0: a Clone of a temp whose only read is the clone itself
        // (its original is immediately dropped) is a plain MOVE_REG.
        if let Some(scratch) = self.function.copy_scratch_local {
            for i in 0..self.len.saturating_sub(2) {
                if !(self.keep[i] && self.keep[i + 1] && self.keep[i + 2]) {
                    continue;
                }
                let (LirOperand::Local(store_local), LirOperand::Register(src)) =
                    (self.function.insts[i].a, self.function.insts[i].b)
                else {
                    continue;
                };
                if self.function.insts[i].op != CoreOp::StoreLocal
                    || store_local != scratch
                    || src < self.function.local_count
                {
                    continue;
                }
                let LirOperand::Register(dst) = self.function.insts[i + 1].a else {
                    continue;
                };
                if self.function.insts[i + 1].op != CoreOp::LoadLocal
                    || self.function.insts[i + 1].b != LirOperand::Local(scratch)
                    || self.function.insts[i + 2].op != CoreOp::LoadNone
                    || self.function.insts[i + 2].a != LirOperand::Register(scratch.0)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    i + 2,
                    true,
                ) {
                    continue;
                }
                if !(i + 3 < self.len
                    && self.keep[i + 3]
                    && self.function.insts[i + 3].op == CoreOp::LoadNone
                    && self.function.insts[i + 3].a == LirOperand::Register(src))
                {
                    continue;
                }
                let mut total_uses = 0usize;
                for j in 0..self.len {
                    if !self.keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.function.insts[j];
                    if inst.op == CoreOp::LoadNone
                        && inst.a == LirOperand::Register(src)
                    {
                        continue;
                    }
                    total_uses += inst_direct_read_count(inst, src)
                        + self.inst_descriptor_use_count(inst, src);
                }
                if total_uses != 0 {
                    continue;
                }
                let src_scalar = self.scalar_regs.remove(&src);
                self.scalar_regs.remove(&dst);
                if src_scalar {
                    self.scalar_regs.insert(dst);
                }
                self.function.insts[i].op = CoreOp::MoveReg;
                self.function.insts[i].a = LirOperand::Register(dst);
                self.function.insts[i].b = LirOperand::Register(src);
                self.keep[i + 1] = false;
                self.keep[i + 2] = false;
                self.keep[i + 3] = false;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_0f(&mut self) {
        // Rule 0f: clone of a temporary that was loaded from a lexical
        // local via the copy scratch becomes a direct LOAD_LOCAL from
        // that local when the local was not modified along any CFG path
        // from the producer to the clone.
        if let Some(scratch) = self.function.copy_scratch_local {
            let mut cfg: Option<InstGraph> = None;
            for i in 0..self.len.saturating_sub(2) {
                if !(self.keep[i] && self.keep[i + 1] && self.keep[i + 2]) {
                    continue;
                }
                let (LirOperand::Local(store_local), LirOperand::Register(src)) =
                    (self.function.insts[i].a, self.function.insts[i].b)
                else {
                    continue;
                };
                if self.function.insts[i].op != CoreOp::StoreLocal
                    || store_local != scratch
                    || src < self.function.local_count
                {
                    continue;
                }
                let LirOperand::Register(dst) = self.function.insts[i + 1].a else {
                    continue;
                };
                if dst < self.function.local_count || dst == src {
                    continue;
                }
                if self.function.insts[i + 1].op != CoreOp::LoadLocal
                    || self.function.insts[i + 1].b != LirOperand::Local(scratch)
                    || self.function.insts[i + 2].op != CoreOp::LoadNone
                    || self.function.insts[i + 2].a != LirOperand::Register(scratch.0)
                {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    i + 2,
                    true,
                ) {
                    continue;
                }
                let mut producer: Option<(usize, LocalId)> = None;
                let mut unique = true;
                for j in 0..self.len {
                    if !self.keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.function.insts[j];
                    if inst.op == CoreOp::LoadNone
                        && inst.a == LirOperand::Register(src)
                    {
                        continue;
                    }
                    if self.inst_writes_reg(inst, src) {
                        if producer.is_some() || j >= i {
                            unique = false;
                            break;
                        }
                        if inst.op != CoreOp::LoadLocal
                            || !matches!(inst.a, LirOperand::Register(r) if r == src)
                        {
                            unique = false;
                            break;
                        }
                        let LirOperand::Local(local) = inst.b else {
                            unique = false;
                            break;
                        };
                        producer = Some((j, local));
                    }
                }
                let Some((producer_index, local)) = producer else {
                    continue;
                };
                if !unique || local.0 as usize >= self.function.local_count as usize {
                    continue;
                }
                if local == scratch || self.facts.captured_locals.contains(&local) {
                    continue;
                }
                // Straight-line fast path: without any control-flow target in
                // `(producer, site]`, any path from the producer to the site
                // either falls through the linearly checked instructions or
                // revisits the producer (which reloads the local). This avoids
                // building a CFG for the common same-block clone.
                let straight_line = !has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    producer_index,
                    i,
                    true,
                );
                let stable = if straight_line {
                    !(producer_index + 1..i).any(|k| {
                        self.keep[k]
                            && self.inst_clobbers_local(&self.function.insts[k], local.0)
                    })
                } else if self.label_position(self.function.entry) == Some(producer_index)
                    && self.local_is_globally_clobber_free(local.0)
                {
                    // When the producer is the function entry it dominates the
                    // clone automatically; a global scan proves no instruction
                    // or implicit exception clear can modify the local.
                    true
                } else {
                    if cfg.is_none() {
                        cfg = Some(self.build_control_flow_graph());
                    }
                    let graph = cfg.as_ref().expect("control-flow graph built");
                    self.local_unmodified_along_cfg(graph, producer_index, i, local.0)
                };
                if !stable {
                    continue;
                }
                self.function.insts[i].op = CoreOp::LoadLocal;
                self.function.insts[i].a = LirOperand::Register(dst);
                self.function.insts[i].b = LirOperand::Local(local);
                self.function.insts[i].c = LirOperand::None;
                let src_scalar = self.scalar_regs.contains(&src);
                self.scalar_regs.remove(&dst);
                if src_scalar {
                    self.scalar_regs.insert(dst);
                }
                if let Some(slot) = self.forwardable_loads.get_mut(i) {
                    *slot = true;
                }
                self.keep[i + 1] = false;
                self.keep[i + 2] = false;
                // The kept instruction set changed; rebuild on the next query.
                cfg = None;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_0i(&mut self) {
        // Rule 0i: moving a hidden temporary local into a destination
        // followed by clearing that local is one MOVE_REG when the local
        // is never read afterwards.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadLocal {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Local(local)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst == local.0 || local.0 >= self.function.local_count {
                continue;
            }
            let hidden = self
                .function
                .locals
                .get(local.index())
                .is_some_and(|decl| decl.name.starts_with('<'));
            if !hidden {
                continue;
            }
            let Some(clear_index) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[clear_index].op != CoreOp::LoadConst
                || self.function.insts[clear_index].a != LirOperand::Register(local.0)
            {
                continue;
            }
            let LirOperand::Const(const_id) = self.function.insts[clear_index].b else {
                continue;
            };
            if !self.function.constants
                .get(const_id.index())
                .is_some_and(|value| matches!(value, Value::None))
            {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                clear_index,
                true,
            ) {
                continue;
            }
            let mut read_after = false;
            for k in (clear_index + 1)..self.len {
                if !self.keep[k] {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst_direct_read_count(inst, local.0) > 0
                    || self.inst_descriptor_use_count(inst, local.0) > 0
                {
                    read_after = true;
                    break;
                }
            }
            if read_after {
                continue;
            }
            self.function.insts[i].op = CoreOp::MoveReg;
            self.function.insts[i].b = LirOperand::Register(local.0);
            self.keep[clear_index] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_0g(&mut self) {
        // Rule 0g: coalesce a LOAD_LOCAL whose only consuming use is a
        // MOVE_REG into writing the final destination directly and
        // retargeting any earlier descriptor/direct uses.
        let index = self.build_use_index();
        for i in 0..self.len {
            if !self.keep[i]
                || !is_simple_register_producer(self.function.insts[i].op)
                || self.function.insts[i].op == CoreOp::LoadNone
            {
                continue;
            }
            let LirOperand::Register(tmp) = self.function.insts[i].a else {
                continue;
            };
            if tmp < self.function.local_count {
                continue;
            }
            let mut move_pos: Option<(usize, Register)> = None;
            let mut uses: Vec<(usize, bool, bool)> = Vec::new();
            let mut ok = true;
            for j in index.writes(tmp) {
                if j == i || !self.keep[j] {
                    continue;
                }
                let inst = &self.function.insts[j];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(tmp) {
                    continue;
                }
                if self.inst_writes_reg(inst, tmp) {
                    ok = false;
                    break;
                }
            }
            if ok {
                for site in index.reads(tmp) {
                    let j = site.index;
                    if !self.keep[j] || j == i {
                        continue;
                    }
                    let inst = &self.function.insts[j];
                    if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(tmp) {
                        continue;
                    }
                    if self.inst_writes_reg(inst, tmp) {
                        ok = false;
                        break;
                    }
                    let direct = inst_direct_read_count(inst, tmp);
                    let desc = self.inst_descriptor_use_count(inst, tmp);
                    if direct + desc == 0 {
                        continue;
                    }
                    if inst.op == CoreOp::MoveReg
                        && inst.b == LirOperand::Register(tmp)
                        && matches!(inst.a, LirOperand::Register(d) if d >= self.function.local_count)
                    {
                        let LirOperand::Register(dst) = inst.a else {
                            unreachable!()
                        };
                        if move_pos.is_some() || direct != 1 || desc != 0 {
                            ok = false;
                            break;
                        }
                        move_pos = Some((j, dst));
                    } else {
                        if matches!(inst.op, CoreOp::MoveReg | CoreOp::StoreGlobal) {
                            ok = false;
                            break;
                        }
                        uses.push((j, desc > 0, direct > 0));
                    }
                }
            }
            let Some((move_index, dst)) = move_pos else {
                continue;
            };
            if !ok || dst == tmp {
                continue;
            }
            if uses.iter().any(|&(j, _, _)| j >= move_index) {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                move_index,
                true,
            ) {
                continue;
            }
            let mut dst_conflict = false;
            for k in 0..move_index {
                if !self.keep[k] || k == i {
                    continue;
                }
                let inst = &self.function.insts[k];
                if self.inst_writes_reg(inst, dst)
                    || inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                {
                    dst_conflict = true;
                    break;
                }
            }
            if dst_conflict {
                continue;
            }
            let mut rewritten_ok = true;
            for &(j, descriptor_site, direct_site) in &uses {
                if descriptor_site {
                    let inst = self.function.insts[j].clone();
                    if self.rewrite_inst_descriptor_uses(&inst, tmp, dst) == 0 {
                        rewritten_ok = false;
                        break;
                    }
                }
                if direct_site && rewrite_inst_direct_reads(&mut self.function.insts[j], tmp, dst) == 0 {
                    rewritten_ok = false;
                    break;
                }
            }
            if !rewritten_ok {
                continue;
            }
            self.function.insts[i].a = LirOperand::Register(dst);
            let tmp_scalar = self.scalar_regs.remove(&tmp);
            self.scalar_regs.remove(&dst);
            if tmp_scalar {
                self.scalar_regs.insert(dst);
            }
            self.keep[move_index] = false;
            for k in index.clears(tmp) {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(tmp)
                {
                    self.keep[k] = false;
                }
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_0h(&mut self) {
        // Rule 0h: a temp local loaded and immediately cleared before
        // returning the loaded value is a single MOVE_REG out of the
        // local slot.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadLocal {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Local(local)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst < self.function.local_count || dst == local.0 {
                continue;
            }
            let Some(clear_index) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[clear_index].op != CoreOp::LoadConst
                || self.function.insts[clear_index].a != LirOperand::Register(local.0)
            {
                continue;
            }
            let LirOperand::Const(const_id) = self.function.insts[clear_index].b else {
                continue;
            };
            if !self.function.constants
                .get(const_id.index())
                .is_some_and(|value| matches!(value, Value::None))
            {
                continue;
            }
            let Some(return_index) = (clear_index + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[return_index].op != CoreOp::Return
                || self.function.insts[return_index].a != LirOperand::Register(dst)
            {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                return_index,
                true,
            ) {
                continue;
            }
            self.function.insts[i].op = CoreOp::MoveReg;
            self.function.insts[i].b = LirOperand::Register(local.0);
            self.keep[clear_index] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_0b(&mut self) {
        // Rule 0b: coalesce a single-use producer and its edge
        // MOVE_REG by writing the producer result directly into the
        // destination register.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::MoveReg {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Register(src)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst == src || dst < self.function.local_count || src < self.function.local_count {
                continue;
            }
            let mut def_idx: Option<usize> = None;
            let mut unique_def = true;
            for j in 0..self.len {
                if !self.keep[j] {
                    continue;
                }
                let inst = &self.function.insts[j];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(src) {
                    continue;
                }
                if j == i {
                    continue;
                }
                if self.inst_writes_reg(inst, src) {
                    if def_idx.is_some() || j >= i {
                        unique_def = false;
                        break;
                    }
                    if !matches!(inst.a, LirOperand::Register(r) if r == src)
                        || !is_simple_register_producer(inst.op)
                    {
                        unique_def = false;
                        break;
                    }
                    def_idx = Some(j);
                }
            }
            let Some(j) = def_idx else { continue };
            if !unique_def || !self.keep[j] {
                continue;
            }
            let mut src_reads = 0usize;
            for k in 0..self.len {
                if !self.keep[k] || k == i {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(src) {
                    continue;
                }
                src_reads += inst_direct_read_count(inst, src)
                    + self.inst_descriptor_use_count(inst, src);
            }
            if src_reads != 0 {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                j,
                i,
                true,
            ) {
                continue;
            }
            let mut dst_conflict = false;
            for k in (j + 1)..i {
                if !self.keep[k] {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                    || self.inst_writes_reg(inst, dst)
                {
                    dst_conflict = true;
                    break;
                }
            }
            if dst_conflict {
                continue;
            }
            let src_scalar = self.scalar_regs.remove(&src);
            self.scalar_regs.remove(&dst);
            if src_scalar {
                self.scalar_regs.insert(dst);
            }
            self.function.insts[j].a = LirOperand::Register(dst);
            self.keep[i] = false;
            for k in 0..self.len {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(src)
                {
                    self.keep[k] = false;
                }
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_m3(&mut self) {
        // Rule M3: collapse adjacent register moves through a
        // single-use intermediate register.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::MoveReg {
                continue;
            }
            let (LirOperand::Register(mid), LirOperand::Register(src)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if mid < self.function.local_count {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::MoveReg
                || self.function.insts[j].b != LirOperand::Register(mid)
            {
                continue;
            }
            let LirOperand::Register(dst) = self.function.insts[j].a else {
                continue;
            };
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                j,
                true,
            ) {
                continue;
            }
            let mut other_use = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i || k == j {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone
                    && inst.a == LirOperand::Register(mid)
                {
                    continue;
                }
                if inst_direct_read_count(inst, mid) > 0
                    || self.inst_descriptor_use_count(inst, mid) > 0
                {
                    other_use = true;
                    break;
                }
            }
            if other_use {
                continue;
            }
            let src_scalar = self.scalar_regs.contains(&src);
            self.scalar_regs.remove(&mid);
            self.scalar_regs.remove(&dst);
            if src_scalar {
                self.scalar_regs.insert(dst);
            }
            self.function.insts[i].a = LirOperand::Register(dst);
            self.keep[j] = false;
            for k in 0..self.len {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(mid)
                {
                    self.keep[k] = false;
                }
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_m2(&mut self) {
        // Rule M2: retarget a single-use producer temp directly into a
        // local-register destination consumed by MOVE_REG.
        let index = self.build_use_index();
        for i in 0..self.len {
            if !self.keep[i]
                || !is_simple_register_producer(self.function.insts[i].op)
                || self.function.insts[i].op == CoreOp::LoadNone
            {
                continue;
            }
            let LirOperand::Register(dst) = self.function.insts[i].a else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let mut total_uses = 0usize;
            let mut move_pos: Option<(usize, Register)> = None;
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
                total_uses += direct + desc;
                if j > i
                    && move_pos.is_none()
                    && inst.op == CoreOp::MoveReg
                    && direct == 1
                    && desc == 0
                    && inst.b == LirOperand::Register(dst)
                {
                    let LirOperand::Register(local) = inst.a else {
                        ok = false;
                        break;
                    };
                    if local >= self.function.local_count {
                        ok = false;
                        break;
                    }
                    move_pos = Some((j, local));
                } else {
                    ok = false;
                    break;
                }
            }
            let Some((move_index, local)) = move_pos else {
                continue;
            };
            if !ok || total_uses != 1 {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                move_index,
                true,
            ) {
                continue;
            }
            let mut intervening_conflict = false;
            for k in (i + 1)..move_index {
                if !self.keep[k] {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst_direct_read_count(inst, local) > 0
                    || self.inst_descriptor_use_count(inst, local) > 0
                    || self.inst_clobbers_local(inst, local)
                {
                    intervening_conflict = true;
                    break;
                }
            }
            if intervening_conflict {
                continue;
            }
            self.scalar_regs.remove(&dst);
            self.function.insts[i].a = LirOperand::Register(local);
            self.keep[move_index] = false;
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

    pub(super) fn rule_0c(&mut self) {
        // Rule 0c: fold `TRUTHY dst <- src; LOAD_NONE src` into an
        // in-place `TRUTHY src <- src` when the source is otherwise dead
        // and no other instruction reads `dst` before the conversion.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Truthy {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Register(src)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst == src || dst < self.function.local_count || src < self.function.local_count {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::LoadNone || self.function.insts[j].a != LirOperand::Register(src)
            {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                j,
                true,
            ) {
                continue;
            }
            let mut dst_uses = 0usize;
            let mut dst_used_before = false;
            let mut dst_store_use = false;
            let mut src_other_reads = 0usize;
            for k in 0..self.len {
                if !self.keep[k] || k == i || k == j {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(src) {
                    continue;
                }
                if inst.op == CoreOp::StoreLocal
                    && inst.b == LirOperand::Register(dst)
                {
                    dst_store_use = true;
                }
                let direct_dst = inst_direct_read_count(inst, dst);
                let desc_dst = self.inst_descriptor_use_count(inst, dst);
                if direct_dst + desc_dst > 0 {
                    dst_uses += direct_dst + desc_dst;
                    if k < i {
                        dst_used_before = true;
                    }
                }
                src_other_reads += inst_direct_read_count(inst, src)
                    + self.inst_descriptor_use_count(inst, src);
            }
            if dst_used_before
                || dst_uses == 0
                || dst_store_use
                || src_other_reads != 0
            {
                continue;
            }
            self.scalar_regs.remove(&dst);
            self.scalar_regs.insert(src);
            self.function.insts[i].a = LirOperand::Register(src);
            self.function.insts[i].b = LirOperand::Register(src);
            for k in 0..self.len {
                if !self.keep[k] || k == i {
                    continue;
                }
                let direct = inst_direct_read_count(&self.function.insts[k], dst);
                if direct > 0 {
                    rewrite_inst_direct_reads(&mut self.function.insts[k], dst, src);
                }
                let desc = self.inst_descriptor_use_count(&self.function.insts[k], dst);
                if desc > 0 {
                    let inst = self.function.insts[k].clone();
                    self.rewrite_inst_descriptor_uses(&inst, dst, src);
                }
            }
            self.keep[j] = false;
            for k in 0..self.len {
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

    pub(super) fn rule_0d(&mut self) {
        // Rule 0d: reuse a dead temporary operand register as the binary
        // operation's result register when that operand is cleared by the
        // immediately following instruction, eliminating the clear.
        for i in 0..self.len {
            if !self.keep[i] || !is_aliasable_binary_result_op(self.function.insts[i].op) {
                continue;
            }
            let LirOperand::Register(dst) = self.function.insts[i].a else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::LoadNone {
                continue;
            }
            let LirOperand::Register(src) = self.function.insts[j].a else {
                continue;
            };
            if src == dst || src < self.function.local_count {
                continue;
            }
            if self.function.insts[i].b != LirOperand::Register(src)
                && self.function.insts[i].c != LirOperand::Register(src)
            {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                j,
                true,
            ) {
                continue;
            }
            let mut src_reads = 0usize;
            let mut src_written_after = false;
            let mut dst_store_use = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i || k == j {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(src) {
                    continue;
                }
                if inst.op == CoreOp::StoreLocal
                    && inst.b == LirOperand::Register(dst)
                {
                    dst_store_use = true;
                }
                src_reads += inst_direct_read_count(inst, src)
                    + self.inst_descriptor_use_count(inst, src);
                if k > i && self.inst_writes_reg(inst, src) {
                    src_written_after = true;
                }
            }
            if src_reads != 0 || src_written_after || dst_store_use {
                continue;
            }
            let dst_scalar = self.scalar_regs.remove(&dst);
            self.scalar_regs.remove(&src);
            if dst_scalar {
                self.scalar_regs.insert(src);
            }
            self.function.insts[i].a = LirOperand::Register(src);
            for k in 0..self.len {
                if !self.keep[k] || k == i {
                    continue;
                }
                if self.function.insts[k].op == CoreOp::LoadNone
                    && self.function.insts[k].a == LirOperand::Register(dst)
                {
                    self.function.insts[k].a = LirOperand::Register(src);
                    continue;
                }
                let direct = inst_direct_read_count(&self.function.insts[k], dst);
                if direct > 0 {
                    rewrite_inst_direct_reads(&mut self.function.insts[k], dst, src);
                }
                let desc = self.inst_descriptor_use_count(&self.function.insts[k], dst);
                if desc > 0 {
                    let inst = self.function.insts[k].clone();
                    self.rewrite_inst_descriptor_uses(&inst, dst, src);
                }
            }
            self.keep[j] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_0e(&mut self) {
        // Rule 0e: remove a duplicate immediate clear of the same
        // register (the register is already empty).
        for i in 1..self.len {
            if !self.keep[i] {
                continue;
            }
            if self.function.insts[i].op != CoreOp::LoadNone {
                continue;
            }
            let Some(prev) = (0..i).rev().find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[prev].op == CoreOp::LoadNone
                && self.function.insts[prev].a == self.function.insts[i].a
                && !has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    prev,
                    i,
                    true,
                )
            {
                self.keep[i] = false;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_3(&mut self) {
        // Rule 3: remove self local stores.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::StoreLocal {
                continue;
            }
            if let (LirOperand::Local(local), LirOperand::Register(reg)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            {
                if local.0 == reg {
                    self.keep[i] = false;
                    self.changed = true;
                }
            }
        }
    }

    pub(super) fn rule_bc(&mut self) {
        // Rule BC: fold an immediately following clear of a temporary
        // binary/unary operand into the instruction's consume mask.
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            let op = self.function.insts[i].op;
            let is_binary = matches!(
                op,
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
            );
            let is_unary = matches!(
                op,
                CoreOp::UnaryNeg | CoreOp::UnaryNot | CoreOp::UnaryBitNot
            );
            if !is_binary && !is_unary {
                continue;
            }
            let b_reg = match self.function.insts[i].b {
                LirOperand::Register(reg) => Some(reg),
                _ => None,
            };
            let c_reg = if is_binary {
                match self.function.insts[i].c {
                    LirOperand::Register(reg) => Some(reg),
                    _ => None,
                }
            } else {
                None
            };
            if b_reg.is_none() && c_reg.is_none() {
                continue;
            }
            let mut consume = self.function.insts[i].consume;
            let mut removed_any = false;
            for k in (i + 1)..self.len {
                if !self.keep[k] {
                    continue;
                }
                if self.function.insts[k].op != CoreOp::LoadNone {
                    break;
                }
                let LirOperand::Register(clear_reg) = self.function.insts[k].a else {
                    break;
                };
                let mut bits = 0u8;
                if b_reg == Some(clear_reg) && (consume & 1) == 0 {
                    bits |= 1;
                }
                if is_binary && c_reg == Some(clear_reg) && (consume & 2) == 0 {
                    bits |= 2;
                }
                if bits == 0 || clear_reg < self.function.local_count {
                    break;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    k,
                    true,
                ) {
                    break;
                }
                consume |= bits;
                self.keep[k] = false;
                removed_any = true;
            }
            if !removed_any {
                continue;
            }
            self.function.insts[i].consume = consume;
            if consume & 1 != 0 {
                if let Some(reg) = b_reg {
                    self.scalar_regs.remove(&reg);
                }
            }
            if consume & 2 != 0 {
                if let Some(reg) = c_reg {
                    self.scalar_regs.remove(&reg);
                }
            }
            self.changed = true;
        }
    }
}
