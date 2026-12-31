//! Peephole rule family: ops.
//!
//! Rules are invoked by the pass driver in the original rule order; each rule
//! updates the shared keep-set / changed flag on `Peephole`.

use super::*;
use levitas_core::ops::{apply_binary, apply_unary, BinaryOp, UnaryOp};
use levitas_core::Number;

impl Peephole<'_> {
    pub(super) fn rule_b(&mut self) {
        // Rule B: reuse an earlier identical pure-scalar builtin call
        // when its local arguments are untouched and no mutating or
        // safepoint operation intervenes.
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            let LirOperand::Register(dst_i) = self.function.insts[i].a else {
                continue;
            };
            if dst_i < self.function.local_count || !self.scalar_regs.contains(&dst_i) {
                continue;
            }
            let Some((desc_i, args_i)) = self.pure_scalar_builtin_call(&self.function.insts[i])
            else {
                continue;
            };
            for j in (i + 1)..self.len {
                if !self.keep[j] {
                    continue;
                }
                let LirOperand::Register(dst_j) = self.function.insts[j].a else {
                    continue;
                };
                if dst_j < self.function.local_count
                    || dst_j == dst_i
                    || !self.scalar_regs.contains(&dst_j)
                {
                    continue;
                }
                let Some((desc_j, args_j)) = self.pure_scalar_builtin_call(&self.function.insts[j])
                else {
                    continue;
                };
                if args_j != args_i
                    || !args_i.iter().all(|arg| {
                        matches!(arg, LirValue::Reg(reg) if *reg < self.function.local_count)
                    })
                    || self.function.calls.get(desc_i) != self.function.calls.get(desc_j)
                {
                    continue;
                }
                let arg_regs: Vec<Register> = args_i
                    .iter()
                    .filter_map(|arg| match arg {
                        LirValue::Reg(reg) => Some(*reg),
                        _ => None,
                    })
                    .collect();
                let mut ok = true;
                for &reg in &arg_regs {
                    if self.facts.captured_locals.contains(&LocalId(reg)) {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    continue;
                }
                for k in (i + 1)..j {
                    if !self.keep[k] {
                        continue;
                    }
                    let inst = &self.function.insts[k];
                    if arg_regs
                        .iter()
                        .any(|&reg| self.inst_clobbers_local(inst, reg))
                    {
                        ok = false;
                        break;
                    }
                    if inst.op == CoreOp::Call {
                        if self.pure_scalar_builtin_call(inst).is_none() {
                            ok = false;
                            break;
                        }
                    } else if inst.op == CoreOp::MethodCall {
                        ok = false;
                        break;
                    } else {
                        let forbidden = CoreEffects::WRITES_ENV
                            .union(CoreEffects::CALLS)
                            .union(CoreEffects::SAFEPOINT)
                            .union(CoreEffects::SUSPENDS);
                        if !inst.effects().intersection(forbidden).is_empty() {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    continue;
                }
                let mut use_sites: Vec<(usize, bool, bool)> = Vec::new();
                let mut max_use = j;
                for k in 0..self.len {
                    if !self.keep[k] || k == j {
                        continue;
                    }
                    let inst = &self.function.insts[k];
                    if inst.op == CoreOp::LoadNone
                        && inst.a == LirOperand::Register(dst_j)
                    {
                        ok = false;
                        break;
                    }
                    let direct = inst_direct_read_count(inst, dst_j);
                    let desc = self.inst_descriptor_use_count(inst, dst_j);
                    if direct + desc == 0 {
                        continue;
                    }
                    if k <= j
                        || matches!(
                            inst.op,
                            CoreOp::MoveReg | CoreOp::StoreLocal | CoreOp::StoreGlobal
                        )
                    {
                        ok = false;
                        break;
                    }
                    max_use = max_use.max(k);
                    use_sites.push((k, desc > 0, direct > 0));
                }
                if !ok {
                    continue;
                }
                if has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    max_use,
                    true,
                ) {
                    continue;
                }
                let mut dst_conflict = false;
                for k in (i + 1)..=max_use {
                    if !self.keep[k] || k == j {
                        continue;
                    }
                    let inst = &self.function.insts[k];
                    if self.inst_writes_reg(inst, dst_i)
                        || (inst.op == CoreOp::LoadNone
                            && inst.a == LirOperand::Register(dst_i))
                    {
                        dst_conflict = true;
                        break;
                    }
                }
                if dst_conflict {
                    continue;
                }
                let mut rewritten_ok = true;
                for &(k, descriptor_site, direct_site) in &use_sites {
                    if descriptor_site {
                        let inst = self.function.insts[k].clone();
                        if self.rewrite_inst_descriptor_uses(&inst, dst_j, dst_i) == 0 {
                            rewritten_ok = false;
                            break;
                        }
                    }
                    if direct_site
                        && rewrite_inst_direct_reads(&mut self.function.insts[k], dst_j, dst_i) == 0
                    {
                        rewritten_ok = false;
                        break;
                    }
                }
                if !rewritten_ok {
                    continue;
                }
                self.scalar_regs.remove(&dst_j);
                self.keep[j] = false;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_n(&mut self) {
        // Rule N: a numeric-only operation borrows its operand temps and
        // succeeds only for Number values, so clearing an operand temp
        // right afterwards cannot release an owned value; on error the
        // clear is not reached. Drop the redundant clear.
        for i in 1..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadNone {
                continue;
            }
            let LirOperand::Register(reg) = self.function.insts[i].a else {
                continue;
            };
            if reg < self.function.local_count {
                continue;
            }
            let Some(prev) = (0..i).rev().find(|&k| self.keep[k]) else {
                continue;
            };
            let prev_op = self.function.insts[prev].op;
            let numeric_only = matches!(
                prev_op,
                CoreOp::Sub
                    | CoreOp::Div
                    | CoreOp::Rem
                    | CoreOp::Pow
                    | CoreOp::BitAnd
                    | CoreOp::BitOr
                    | CoreOp::BitXor
                    | CoreOp::Shl
                    | CoreOp::Shr
                    | CoreOp::UnaryNeg
                    | CoreOp::UnaryBitNot
            );
            let scalar_if_success = matches!(
                prev_op,
                CoreOp::Add
                    | CoreOp::Lt
                    | CoreOp::LtEq
                    | CoreOp::Gt
                    | CoreOp::GtEq
            );
            if (!numeric_only && !scalar_if_success)
                || inst_direct_read_count(&self.function.insts[prev], reg) == 0
            {
                continue;
            }
            if scalar_if_success {
                let prev_inst = &self.function.insts[prev];
                let cleared = LirOperand::Register(reg);
                let other = if prev_inst.b == cleared && prev_inst.c != cleared {
                    prev_inst.c
                } else if prev_inst.c == cleared && prev_inst.b != cleared {
                    prev_inst.b
                } else {
                    continue;
                };
                if !self.operand_is_known_scalar(other, &self.scalar_regs) {
                    continue;
                }
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                prev,
                i,
                true,
            ) {
                continue;
            }
            self.keep[i] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_a(&mut self) {
        // Rule A: redirect an AWAIT result register straight into the
        // local/register destination of a following single-use MOVE_REG,
        // updating its await metadata and dropping the move.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Await {
                continue;
            }
            let LirOperand::Register(tmp) = self.function.insts[i].a else {
                continue;
            };
            if tmp < self.function.local_count {
                continue;
            }
            let Some(meta_index) = self.function.awaits.iter().position(|meta| {
                self.labels
                    .get(meta.await_label.index())
                    .copied()
                    .flatten()
                    == Some(i as u32)
            }) else {
                continue;
            };
            let mut move_pos: Option<(usize, Register)> = None;
            let mut used_elsewhere = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(tmp) {
                    continue;
                }
                let direct = inst_direct_read_count(inst, tmp);
                let desc = self.inst_descriptor_use_count(inst, tmp);
                if direct + desc == 0 {
                    continue;
                }
                if k > i
                    && move_pos.is_none()
                    && inst.op == CoreOp::MoveReg
                    && direct == 1
                    && desc == 0
                    && inst.b == LirOperand::Register(tmp)
                {
                    let LirOperand::Register(dst) = inst.a else {
                        used_elsewhere = true;
                        break;
                    };
                    if dst == tmp {
                        used_elsewhere = true;
                        break;
                    }
                    move_pos = Some((k, dst));
                } else {
                    used_elsewhere = true;
                    break;
                }
            }
            if used_elsewhere {
                continue;
            }
            let Some((move_index, dst)) = move_pos else {
                continue;
            };
            let mut intervening_conflict = false;
            for k in (i + 1)..move_index {
                if !self.keep[k] {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                    || self.inst_writes_reg(inst, dst)
                    || (dst < self.function.local_count
                        && self.inst_clobbers_local(inst, dst))
                {
                    intervening_conflict = true;
                    break;
                }
            }
            if intervening_conflict {
                continue;
            }
            self.function.insts[i].a = LirOperand::Register(dst);
            self.function.awaits[meta_index].result_register = dst;
            let tmp_scalar = self.scalar_regs.remove(&tmp);
            self.scalar_regs.remove(&dst);
            if tmp_scalar {
                self.scalar_regs.insert(dst);
            }
            self.keep[move_index] = false;
            for k in 0..self.len {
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

    pub(super) fn rule_x(&mut self) {
        // Rule X: fold a CALL immediately followed by clearing its
        // otherwise-unused result register into the call descriptor's
        // discard flag (runtime drops the result instead of writing it).
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Call {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::CallDesc(desc_idx)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::LoadNone
                || self.function.insts[j].a != LirOperand::Register(dst)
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
                {
                    used_elsewhere = true;
                    break;
                }
            }
            if used_elsewhere {
                continue;
            }
            let Some(desc) = self.function.calls.get_mut(desc_idx as usize) else {
                continue;
            };
            desc.discard = true;
            self.scalar_regs.remove(&dst);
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

    pub(super) fn rule_s(&mut self) {
        // Rule S: STORE_LOCAL local <- temp followed by clearing the
        // temp is a single MOVE_REG out of the temp into the local slot.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::StoreLocal {
                continue;
            }
            let (LirOperand::Local(local), LirOperand::Register(src)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if src < self.function.local_count
                || local.0 >= self.function.local_count
                || local.0 == src
            {
                continue;
            }
            let Some(clear_index) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[clear_index].op != CoreOp::LoadNone
                || self.function.insts[clear_index].a != LirOperand::Register(src)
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
            self.scalar_regs.remove(&src);
            self.function.insts[i].op = CoreOp::MoveReg;
            self.function.insts[i].a = LirOperand::Register(local.0);
            self.function.insts[i].b = LirOperand::Register(src);
            self.keep[clear_index] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_c(&mut self) {
        // Rule C: a constant bool store immediately feeding a
        // JUMP_IF_FALSE on the same register has a statically known
        // branch direction.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadConst {
                continue;
            }
            let (LirOperand::Register(reg), LirOperand::Const(id)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            let Some(Value::Bool(value)) = self.function.constants.get(id.index()) else {
                continue;
            };
            let value = *value;
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::JumpIfFalse
                || self.function.insts[j].a != LirOperand::Register(reg)
                || self.function.insts[j].target.is_none()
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
            if value {
                self.keep[j] = false;
            } else {
                self.function.insts[j].op = CoreOp::Jump;
                self.function.insts[j].a = LirOperand::None;
                self.function.insts[j].b = LirOperand::None;
                self.function.insts[j].c = LirOperand::None;
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_y(&mut self) {
        // Rule Y: TRUTHY feeding a branch on its result is redundant when
        // JUMP_IF_FALSE can test the original value directly. Retarget a
        // fresh temporary destination; in-place forms require a proven
        // scalar source so dropping the overwrite cannot change ownership.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Truthy {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Register(src)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::JumpIfFalse
                || self.function.insts[j].a != LirOperand::Register(dst)
                || self.function.insts[j].target.is_none()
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
            if dst < self.function.local_count {
                continue;
            }
            let mut used_elsewhere = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i || k == j {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone
                    && inst.a == LirOperand::Register(dst)
                {
                    continue;
                }
                if inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                {
                    used_elsewhere = true;
                    break;
                }
            }
            if used_elsewhere {
                continue;
            }
            if dst != src {
                self.function.insts[j].a = LirOperand::Register(src);
                self.scalar_regs.remove(&dst);
            } else {
                self.function.insts[j].consume |= 1;
                self.scalar_regs.remove(&dst);
            }
            self.keep[i] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_bp(&mut self) {
        // Rule BP: BIND_PATTERN immediately after a successful
        // TEST_PATTERN of the same pattern and local value repeats the
        // bindings that TEST_PATTERN already performed.
        for j in 0..self.len {
            if !self.keep[j] || self.function.insts[j].op != CoreOp::BindPattern {
                continue;
            }
            let (LirOperand::PatternDesc(pattern), LirOperand::Register(value_reg)) =
                (self.function.insts[j].a, self.function.insts[j].b)
            else {
                continue;
            };
            if value_reg >= self.function.local_count {
                continue;
            }
            let Some(branch) = (0..j).rev().find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[branch].op != CoreOp::JumpIfFalse {
                continue;
            }
            let Some(test) = (0..branch).rev().find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[test].op != CoreOp::TestPattern
                || self.function.insts[test].a != LirOperand::PatternDesc(pattern)
                || self.function.insts[test].b != LirOperand::Register(value_reg)
                || self.function.insts[branch].a != self.function.insts[test].c
            {
                continue;
            }
            let Some(desc) = self.function.patterns.get(pattern as usize) else {
                continue;
            };
            if pattern_binds_register(desc, value_reg) {
                continue;
            }
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                test,
                j,
                true,
            ) {
                continue;
            }
            self.keep[j] = false;
            self.changed = true;
        }
    }

    pub(super) fn rule_mc(&mut self) {
        // Rule MC: fold a METHOD_CALL immediately followed by clearing
        // its otherwise-unused temporary result into the descriptor's
        // discard flag.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::MethodCall {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::MethodDesc(desc_idx)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let mut desc_uses = 0usize;
            for k in 0..self.len {
                if self.keep[k]
                    && self.function.insts[k].op == CoreOp::MethodCall
                    && self.function.insts[k].b == LirOperand::MethodDesc(desc_idx)
                {
                    desc_uses += 1;
                }
            }
            if desc_uses != 1 {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::LoadNone
                || self.function.insts[j].a != LirOperand::Register(dst)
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
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(dst) {
                    continue;
                }
                if inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                {
                    used_elsewhere = true;
                    break;
                }
            }
            if used_elsewhere {
                continue;
            }
            let Some(desc) = self.function.methods.get_mut(desc_idx as usize) else {
                continue;
            };
            desc.discard = true;
            self.scalar_regs.remove(&dst);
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

    pub(super) fn rule_g(&mut self) {
        // Rule G: fold a GET_INDEX or GET_ATTR immediately followed by
        // clearing its temporary base register into the descriptor's
        // consume_base flag.
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            let op = self.function.insts[i].op;
            if op != CoreOp::GetIndex && op != CoreOp::GetAttr {
                continue;
            }
            let LirOperand::Register(base) = self.function.insts[i].b else {
                continue;
            };
            if base < self.function.local_count {
                continue;
            }
            if self.function.insts[i].a == LirOperand::Register(base) {
                continue;
            }
            let desc_operand = self.function.insts[i].c;
            let desc_idx = match desc_operand {
                LirOperand::IndexDesc(index) | LirOperand::AttrDesc(index) => index,
                _ => continue,
            };
            let mut desc_uses = 0usize;
            for k in 0..self.len {
                if self.keep[k]
                    && self.function.insts[k].op == op
                    && self.function.insts[k].c == desc_operand
                {
                    desc_uses += 1;
                }
            }
            if desc_uses != 1 {
                continue;
            }
            let mut clear_indices = Vec::new();
            for k in (i + 1)..self.len {
                if !self.keep[k] {
                    continue;
                }
                if self.function.insts[k].op != CoreOp::LoadNone {
                    break;
                }
                if self.function.insts[k].a == LirOperand::Register(base) {
                    clear_indices.push(k);
                }
            }
            if clear_indices.is_empty() {
                continue;
            }
            if clear_indices.iter().any(|&k| {
                has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    k,
                    true,
                )
            }) {
                continue;
            }
            let desc_slot = desc_idx as usize;
            let already = match op {
                CoreOp::GetIndex => self.function.index_descs
                    .get(desc_slot)
                    .is_some_and(|desc| desc.consume_base),
                CoreOp::GetAttr => self.function.attr_descs
                    .get(desc_slot)
                    .is_some_and(|desc| desc.consume_base),
                _ => false,
            };
            if already {
                continue;
            }
            match op {
                CoreOp::GetIndex => {
                    if let Some(desc) = self.function.index_descs.get_mut(desc_slot) {
                        desc.consume_base = true;
                    }
                }
                CoreOp::GetAttr => {
                    if let Some(desc) = self.function.attr_descs.get_mut(desc_slot) {
                        desc.consume_base = true;
                    }
                }
                _ => {}
            }
            self.scalar_regs.remove(&base);
            for k in clear_indices {
                self.keep[k] = false;
            }
            self.changed = true;
        }
    }

    pub(super) fn rule_z(&mut self) {
        // Rule Z: returning a freshly loaded constant none is RETURN_NONE.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadConst {
                continue;
            }
            let (LirOperand::Register(reg), LirOperand::Const(id)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if !matches!(
                self.function.constants.get(id.index()),
                Some(Value::None)
            ) {
                continue;
            }
            let Some(j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if self.function.insts[j].op != CoreOp::Return
                || self.function.insts[j].a != LirOperand::Register(reg)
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
            self.keep[i] = false;
            self.function.insts[j].op = CoreOp::ReturnNone;
            self.function.insts[j].a = LirOperand::None;
            self.function.insts[j].b = LirOperand::None;
            self.function.insts[j].c = LirOperand::None;
            self.changed = true;
        }
    }

    pub(super) fn rule_ap(&mut self) {
        // Rule AP: ASSIGN_PLACE already transfers temporary place/value
        // operands through core_value_take_operand, so a following clear
        // of one of those temporary registers is redundant.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::AssignPlace {
                continue;
            }
            let LirOperand::AssignDesc(desc_idx) = self.function.insts[i].a else {
                continue;
            };
            let Some(desc) = self.function.assigns.get(desc_idx as usize) else {
                continue;
            };
            let mut consumed_regs = Vec::new();
            if let LirValue::Reg(reg) = desc.value {
                consumed_regs.push(reg);
            }
            for segment in &desc.place.segments {
                if let PlaceSegmentDesc::Index(LirValue::Reg(reg)) = segment {
                    consumed_regs.push(*reg);
                }
            }
            if consumed_regs.is_empty() {
                continue;
            }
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
                if clear_reg < self.function.local_count
                    || !consumed_regs.contains(&clear_reg)
                {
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
                self.scalar_regs.remove(&clear_reg);
                self.keep[k] = false;
                self.changed = true;
            }
        }
    }

    pub(super) fn rule_cf(&mut self) {
        // Rule CF: constant-fold pure scalar builtin calls and scalar
        // operations over constant operands, then fold a single-use constant
        // temporary into the following binary operation. These are the same
        // operations the runtime performs, so folding only preserves the
        // successful (non-erroring) cases and leaves error paths untouched.
        let mut changed = false;

        // 1. Pure scalar builtin call with a literal constant argument.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Call {
                continue;
            }
            let Some((desc_idx, args)) = self.pure_scalar_builtin_call(&self.function.insts[i])
            else {
                continue;
            };
            if args.len() != 1 {
                continue;
            }
            let LirValue::Const(arg_id) = args[0] else {
                continue;
            };
            let Some(arg) = self.function.constants.get(arg_id.index()).cloned() else {
                continue;
            };
            let folded = {
                let Some(desc) = self.function.calls.get(desc_idx) else {
                    continue;
                };
                let LirValue::Const(callee_id) = desc.callee else {
                    continue;
                };
                let name = match self.function.constants.get(callee_id.index()) {
                    Some(Value::BuiltinRef(name)) => *name,
                    Some(Value::Builtin(name)) => name.as_str(),
                    _ => continue,
                };
                fold_scalar_builtin(name, &arg)
            };
            let Some(result) = folded else {
                continue;
            };
            let discard = self
                .function
                .calls
                .get(desc_idx)
                .is_some_and(|desc| desc.discard);
            if discard {
                self.keep[i] = false;
                self.changed = true;
                changed = true;
                continue;
            }
            let LirOperand::Register(dst) = self.function.insts[i].a else {
                continue;
            };
            let is_scalar = lower_const_is_scalar(&result);
            let const_id = self.intern_constant(result);
            let inst = &mut self.function.insts[i];
            inst.op = CoreOp::LoadConst;
            inst.a = LirOperand::Register(dst);
            inst.b = LirOperand::Const(const_id);
            inst.c = LirOperand::None;
            inst.target = None;
            inst.consume = 0;
            if dst >= self.function.local_count {
                if is_scalar {
                    self.scalar_regs.insert(dst);
                } else {
                    self.scalar_regs.remove(&dst);
                }
            }
            self.changed = true;
            changed = true;
        }

        // 2. Fold a single-use constant temporary directly into the next
        // binary instruction's constant operand slot.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadConst {
                continue;
            }
            let (LirOperand::Register(dst), LirOperand::Const(const_id)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let Some(next_j) = (i + 1..self.len).find(|&k| self.keep[k]) else {
                continue;
            };
            if has_referenced_label_between(
                &self.labels,
                &self.referenced_labels,
                i,
                next_j,
                true,
            ) {
                continue;
            }
            if core_binary_op(self.function.insts[next_j].op).is_none() {
                continue;
            }
            let next_inst = &self.function.insts[next_j];
            let uses_b = next_inst.b == LirOperand::Register(dst);
            let uses_c = next_inst.c == LirOperand::Register(dst);
            if !uses_b && !uses_c {
                continue;
            }
            let overwrites_dst = next_inst.a == LirOperand::Register(dst);
            let mut used_elsewhere = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i || k == next_j {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone && inst.a == LirOperand::Register(dst) {
                    continue;
                }
                if overwrites_dst {
                    // Later reads observe the binary result, not the constant.
                    if k < next_j
                        && (inst_direct_read_count(inst, dst) > 0
                            || self.inst_descriptor_use_count(inst, dst) > 0)
                    {
                        used_elsewhere = true;
                        break;
                    }
                } else if inst_direct_read_count(inst, dst) > 0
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
            let mut rewritten = self.function.insts[next_j].clone();
            if uses_b {
                rewritten.b = LirOperand::Const(const_id);
            }
            if uses_c {
                rewritten.c = LirOperand::Const(const_id);
            }
            self.function.insts[next_j] = rewritten;
            self.keep[i] = false;
            self.scalar_regs.remove(&dst);
            self.changed = true;
            changed = true;
        }

        // 3. Constant-fold binary instructions whose operands are both
        // literal constants. Errors keep the runtime instruction so line
        // reporting and exception behavior stay exact.
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            let op = self.function.insts[i].op;
            let Some(binary) = core_binary_op(op) else {
                continue;
            };
            let (LirOperand::Register(dst), LirOperand::Const(lhs_id), LirOperand::Const(rhs_id)) =
                (self.function.insts[i].a, self.function.insts[i].b, self.function.insts[i].c)
            else {
                continue;
            };
            if self.function.insts[i].consume != 0 {
                continue;
            }
            let (Some(lhs), Some(rhs)) = (
                self.function.constants.get(lhs_id.index()).cloned(),
                self.function.constants.get(rhs_id.index()).cloned(),
            ) else {
                continue;
            };
            if !constant_fold_value(&lhs) || !constant_fold_value(&rhs) {
                continue;
            }
            // Fold float-involved comparisons/arithmetic (the common
            // mixed-type conversion idiom). Integer constant switches keep
            // their symbolic equality branches.
            if !matches!(lhs, Value::Number(Number::Float(_)))
                && !matches!(rhs, Value::Number(Number::Float(_)))
            {
                continue;
            }
            let Ok(result) = apply_binary(binary, &lhs, &rhs, 0) else {
                continue;
            };
            let is_scalar = lower_const_is_scalar(&result);
            let const_id = self.intern_constant(result);
            let inst = &mut self.function.insts[i];
            inst.op = CoreOp::LoadConst;
            inst.a = LirOperand::Register(dst);
            inst.b = LirOperand::Const(const_id);
            inst.c = LirOperand::None;
            inst.target = None;
            inst.consume = 0;
            if dst >= self.function.local_count {
                if is_scalar {
                    self.scalar_regs.insert(dst);
                } else {
                    self.scalar_regs.remove(&dst);
                }
            }
            self.changed = true;
            changed = true;
        }

        // 4. Constant-fold unary scalar operations on literal constants.
        for i in 0..self.len {
            if !self.keep[i] {
                continue;
            }
            let Some(unary) = core_unary_op(self.function.insts[i].op) else {
                continue;
            };
            let (LirOperand::Register(dst), LirOperand::Const(arg_id)) =
                (self.function.insts[i].a, self.function.insts[i].b)
            else {
                continue;
            };
            if self.function.insts[i].consume != 0 {
                continue;
            }
            let Some(arg) = self.function.constants.get(arg_id.index()).cloned() else {
                continue;
            };
            if !constant_fold_value(&arg) {
                continue;
            }
            let Ok(result) = apply_unary(unary, &arg, 0) else {
                continue;
            };
            let is_scalar = lower_const_is_scalar(&result);
            let const_id = self.intern_constant(result);
            let inst = &mut self.function.insts[i];
            inst.op = CoreOp::LoadConst;
            inst.a = LirOperand::Register(dst);
            inst.b = LirOperand::Const(const_id);
            inst.c = LirOperand::None;
            inst.target = None;
            inst.consume = 0;
            if dst >= self.function.local_count {
                if is_scalar {
                    self.scalar_regs.insert(dst);
                } else {
                    self.scalar_regs.remove(&dst);
                }
            }
            self.changed = true;
            changed = true;
        }

        // 5. Drop a constant load into a dead temporary after branch
        // folding removed its only user.
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::LoadConst {
                continue;
            }
            let LirOperand::Register(dst) = self.function.insts[i].a else {
                continue;
            };
            if dst < self.function.local_count {
                continue;
            }
            let mut read = false;
            for k in 0..self.len {
                if !self.keep[k] || k == i {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst_direct_read_count(inst, dst) > 0
                    || self.inst_descriptor_use_count(inst, dst) > 0
                {
                    read = true;
                    break;
                }
            }
            if !read {
                self.keep[i] = false;
                self.scalar_regs.remove(&dst);
                self.changed = true;
                changed = true;
            }
        }

        if changed {
            self.changed = true;
        }
    }

    fn intern_constant(&mut self, value: Value) -> ConstId {
        if let Some(index) = self.function.constants.iter().position(|v| *v == value) {
            return ConstId(index as u32);
        }
        let id = ConstId(self.function.constants.len() as u32);
        self.function.constants.push(value);
        id
    }
}

fn fold_scalar_builtin(name: &str, arg: &Value) -> Option<Value> {
    match name {
        "float" => match arg {
            Value::Number(Number::Int(i)) => Some(Value::float(*i as f64)),
            Value::Number(Number::Float(f)) => Some(Value::float(*f)),
            Value::Bool(b) => Some(Value::float(f64::from(*b as u8))),
            _ => None,
        },
        "integer" => match arg {
            Value::Number(Number::Int(i)) => Some(Value::int(*i)),
            Value::Number(Number::Float(f)) => {
                if !f.is_finite() {
                    return None;
                }
                let t = f.trunc();
                if t >= -9223372036854775808.0 && t < 9223372036854775808.0 {
                    Some(Value::int(t as i64))
                } else {
                    None
                }
            }
            Value::Bool(b) => Some(Value::int(i64::from(*b))),
            _ => None,
        },
        "boolean" => Some(Value::Bool(arg.truthy())),
        "abs" => match arg {
            Value::Number(Number::Int(i)) => i.checked_abs().map(Value::int),
            Value::Number(Number::Float(f)) => Some(Value::float(f.abs())),
            _ => None,
        },
        "length" => match arg {
            Value::Str(s) => Some(Value::int(s.char_len() as i64)),
            Value::Bytes(data) => Some(Value::int(data.len() as i64)),
            Value::List(items) => Some(Value::int(items.len() as i64)),
            Value::Map(pairs) => Some(Value::int(pairs.len() as i64)),
            _ => None,
        },
        _ => None,
    }
}

fn constant_fold_value(value: &Value) -> bool {
    matches!(
        value,
        Value::Number(_) | Value::Bool(_) | Value::None | Value::Str(_) | Value::Bytes(_)
    )
}

fn core_binary_op(op: CoreOp) -> Option<BinaryOp> {
    Some(match op {
        CoreOp::Add => BinaryOp::Add,
        CoreOp::Sub => BinaryOp::Sub,
        CoreOp::Mul => BinaryOp::Mul,
        CoreOp::Div => BinaryOp::Div,
        CoreOp::Rem => BinaryOp::Rem,
        CoreOp::Pow => BinaryOp::Pow,
        CoreOp::BitAnd => BinaryOp::BitAnd,
        CoreOp::BitOr => BinaryOp::BitOr,
        CoreOp::BitXor => BinaryOp::BitXor,
        CoreOp::Shl => BinaryOp::Shl,
        CoreOp::Shr => BinaryOp::Shr,
        CoreOp::Eq => BinaryOp::Eq,
        CoreOp::NotEq => BinaryOp::NotEq,
        CoreOp::Lt => BinaryOp::Lt,
        CoreOp::LtEq => BinaryOp::LtEq,
        CoreOp::Gt => BinaryOp::Gt,
        CoreOp::GtEq => BinaryOp::GtEq,
        _ => return None,
    })
}

fn core_unary_op(op: CoreOp) -> Option<UnaryOp> {
    Some(match op {
        CoreOp::UnaryNeg => UnaryOp::Neg,
        CoreOp::UnaryNot => UnaryOp::Not,
        CoreOp::UnaryBitNot => UnaryOp::BitNot,
        _ => return None,
    })
}
