//! Peephole rule family: control.
//!
//! Rules are invoked by the pass driver in the original rule order; each rule
//! updates the shared keep-set / changed flag on `Peephole`.

use super::*;

impl Peephole<'_> {
    pub(super) fn rule_t2(&mut self) {
        // Rule T2: with no in-frame handlers/finally, clears before a
        // terminal throw/no-match only delay register drops until the
        // frame is unwound immediately by that instruction.
        if self.function.try_states.is_empty() && self.function.finally_descs.is_empty() {
            for i in 0..self.len {
                if !self.keep[i] {
                    continue;
                }
                let op = self.function.insts[i].op;
                if op != CoreOp::Throw && op != CoreOp::NoMatch {
                    continue;
                }
                let protected_reg = match self.function.insts[i].a {
                    LirOperand::Register(reg) => Some(reg),
                    _ => None,
                };
                for k in (0..i).rev() {
                    if !self.keep[k] {
                        continue;
                    }
                    if self.function.insts[k].op != CoreOp::LoadNone {
                        break;
                    }
                    let LirOperand::Register(reg) = self.function.insts[k].a else {
                        break;
                    };
                    if Some(reg) == protected_reg || reg < self.function.local_count {
                        break;
                    }
                    self.keep[k] = false;
                    self.scalar_regs.remove(&reg);
                    self.changed = true;
                }
            }
        }
    }

    pub(super) fn rule_t(&mut self) {
        // Rule T: clears immediately before a RETURN only release register
        // values that RETURN's frame teardown releases moments later. They
        // are unobservable unless they clear the returned register itself.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Return {
                continue;
            }
            let LirOperand::Register(return_reg) = self.function.insts[i].a else {
                continue;
            };
            for k in (0..i).rev() {
                if !self.keep[k] {
                    continue;
                }
                if self.function.insts[k].op != CoreOp::LoadNone {
                    break;
                }
                if self.function.insts[k].a == LirOperand::Register(return_reg) {
                    break;
                }
                self.keep[k] = false;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_r1(&mut self) {
        // Rule R1: retarget `MOVE_REG dst <- src; RETURN dst` directly at
        // src when dst is otherwise dead and RETURN has no alternate entry.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::MoveReg {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Register(src)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst < self.function.local_count || dst == src {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::Return || self.function.insts[j].a != LirOperand::Register(dst)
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
            let mut used_elsewhere = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i || k == j {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                    || self.inst_writes_reg(inst, dst)
                {
                    used_elsewhere = true;
                    break;
                }
            }
            if used_elsewhere {
                continue;
            }
            self.scalar_regs.remove(&dst);
            self.function.insts[j].a = LirOperand::Register(src);
            self.keep[i] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_j1(&mut self) {
        // Rule J1: thread control-flow targets through unconditional
        // JUMP trampolines.
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            if !matches!(
                self.function.insts[i].op,
                CoreOp::Jump
                    | CoreOp::JumpIfFalse
                    | CoreOp::JumpIfBound
                    | CoreOp::LoopJump
            ) {
                continue;
            }
            let Some(original_target) = self.function.insts[i].target else {
                continue;
            };
            let mut target = original_target;
            let mut steps = 0usize;
            loop {
                let Some(Some(position)) = self.labels.get(target.index()).copied() else {
                    break;
                };
                let Some(position) = next_kept_at_or_after(&self.keep, position as usize) else {
                    break;
                };
                if position >= self.len || !self.keep[position] {
                    break;
                }
                if self.function.insts[position].op != CoreOp::Jump {
                    break;
                }
                let Some(next) = self.function.insts[position].target else {
                    break;
                };
                if next == target || steps >= 64 {
                    break;
                }
                target = next;
                steps += 1;
            }
            if target != original_target {
                self.function.insts[i].target = Some(target);
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_j0(&mut self) {
        // Rule J0: drop an unconditional JUMP whose target is the next
        // kept instruction (fallthrough reaches the same place).
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Jump {
                continue;
            }
            let Some(label) = self.function.insts[i].target else {
                continue;
            };
            let Some(Some(position)) = self.labels.get(label.index()).copied() else {
                continue;
            };
            let Some(target_pos) = next_kept_at_or_after(&self.keep, position as usize) else {
                continue;
            };
            let Some(next_pos) = next_kept_at_or_after(&self.keep, i + 1) else {
                continue;
            };
            if target_pos == next_pos {
                self.keep[i] = false;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_d(&mut self) {
        // Rule D: drop unreachable instructions after an unconditional
        // transfer until the next control-referenced label.
        {
            let referenced_now = self.control_referenced_labels();
            let mut protected_positions: HashSet<usize> = HashSet::new();
            for (id, target) in self.labels.iter().enumerate() {
                if !referenced_now.contains(&LabelId(id as u32)) {
                    continue;
                }
                if let Some(position) = *target {
                    if let Some(effective) =
                        next_kept_at_or_after(&self.keep, position as usize)
                    {
                        protected_positions.insert(effective);
                    }
                }
            }
            let mut prev_unconditional = false;
            for i in 0..self.len {
                if !self.keep[i] {
                    continue;
                }
                let has_label = protected_positions.contains(&i);
                if prev_unconditional && !has_label {
                    self.keep[i] = false;
                    self.changed = true;
                    continue;
                }
                prev_unconditional = matches!(
                    self.function.insts[i].op,
                    CoreOp::Jump
                        | CoreOp::LoopJump
                        | CoreOp::Return
                        | CoreOp::ReturnNone
                        | CoreOp::Throw
                        | CoreOp::NoMatch
                );
            }
        }
    }

    pub(super) fn rule_f(&mut self) {
        // Rule F: a FORMAT immediately followed by clears of its temporary
        // value operands can consume those operands directly, dropping the
        // clears. Only the last occurrence of a repeated operand is
        // consumed and only when no non-clear instruction intervenes and
        // no control-flow label sits between the format and the clears.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Format {
                continue;
            }
            let LirOperand::FormatDesc(desc_idx) = self.function.insts[i].b else {
                continue;
            };
            let mut desc_uses = 0usize;
            for k in 0..self.len {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::Format
                    && self.function.insts[k].b == LirOperand::FormatDesc(desc_idx)
                {
                    desc_uses += 1;
                }
            }
            if desc_uses != 1 {
                continue;
            }
            let format_dst = match self.function.insts[i].a {
                LirOperand::Register(dst) => dst,
                _ => continue,
            };
            let Some(desc) = self.function.format_descs.get(desc_idx as usize) else {
                continue;
            };
            if desc.consume.len() != desc.parts.len()
                || desc.consume.iter().any(|&consumed| consumed)
            {
                continue;
            }
            let parts = desc.parts.clone();
            let mut last_part: HashMap<Register, usize> = HashMap::new();
            for (part_index, part) in parts.iter().enumerate() {
                if let FormatPartDesc::Value(LirValue::Reg(reg)) = part {
                    if *reg >= self.function.local_count {
                        last_part.insert(*reg, part_index);
                    }
                }
            }
            if last_part.is_empty() {
                continue;
            }
            let mut run_end = i + 1;
            while run_end < self.len {
                if !self.keep[run_end] {
                    run_end += 1;
                    continue;
                }
                if self.function.insts[run_end].op != CoreOp::LoadNone {
                    break;
                }
                run_end += 1;
            }
            let mut consumed_regs: Vec<(Register, usize)> = Vec::new();
            let mut clears_to_remove: Vec<usize> = Vec::new();
            for (&reg, &part_index) in &last_part {
                if reg == format_dst {
                    continue;
                }
                let clear_indices: Vec<usize> = (i + 1..run_end)
                    .filter(|&k| {
                        self.keep[k]
                            && self.function.insts[k].op == CoreOp::LoadNone
                            && self.function.insts[k].a == LirOperand::Register(reg)
                    })
                    .collect();
                if clear_indices.is_empty() {
                    continue;
                }
                let labels_safe = clear_indices.iter().all(|&k| {
                    !has_referenced_label_between(
                        &self.labels,
                        &self.referenced_labels,
                        i,
                        k,
                        true,
                    )
                });
                if !labels_safe {
                    continue;
                }
                consumed_regs.push((reg, part_index));
                clears_to_remove.extend(clear_indices);
            }
            if consumed_regs.is_empty() {
                continue;
            }
            clears_to_remove.sort_unstable();
            clears_to_remove.dedup();
            for (reg, part_index) in consumed_regs {
                if let Some(desc) = self.function.format_descs.get_mut(desc_idx as usize) {
                    desc.consume[part_index] = true;
                }
                self.scalar_regs.remove(&reg);
            }
            for k in clears_to_remove {
                self.keep[k] = false;
            }
        }
    }
}
