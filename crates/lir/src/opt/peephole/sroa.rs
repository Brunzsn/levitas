//! Peephole rule family: scalar replacement of short-lived record
//! constructions that are only read through field accesses.

use super::*;

impl Peephole<'_> {
    pub(super) fn rule_sroa(&mut self) {
        for i in 0..self.len {
            if !self.keep[i] || self.function.insts[i].op != CoreOp::Construct {
                continue;
            }
            let LirOperand::Register(pair_reg) = self.function.insts[i].a else {
                continue;
            };
            let LirOperand::ConstructDesc(desc_idx) = self.function.insts[i].b else {
                continue;
            };
            let Some(ConstructDesc::Construct { head, fields }) =
                self.function.constructs.get(desc_idx as usize).cloned()
            else {
                continue;
            };
            let ConstructHeadDesc::Value(LirValue::Const(head_id)) = head else {
                continue;
            };
            let Some(Value::RecordType(record_type)) =
                self.function.constants.get(head_id.index())
            else {
                continue;
            };
            let declared = record_type.fields();
            if fields.len() != declared.len()
                || !fields.iter().zip(declared.iter()).all(|((name_id, _), decl)| {
                    self.function
                        .names
                        .get(name_id.index())
                        .is_some_and(|name| name == decl)
                })
            {
                    continue;
            }
            if fields
                .iter()
                .any(|(_, value)| matches!(value, LirValue::Reg(reg) if *reg == pair_reg))
            {
                continue;
            }
            // The constructed record's register may only be read by
            // GET_ATTR instructions that read fields present in the
            // descriptor. Any escape (call, store, return, pattern, ...)
            // or write elsewhere rejects the rewrite.
            let mut field_uses: Vec<(usize, usize, Register)> = Vec::new();
            let mut ok = true;
            for k in 0..self.len {
                if !self.keep[k] || k == i {
                    continue;
                }
                let inst = &self.function.insts[k];
                if inst.op == CoreOp::LoadNone
                    && inst.a == LirOperand::Register(pair_reg)
                {
                    continue;
                }
                if pair_reg < self.function.local_count {
                    let local = LocalId(pair_reg);
                    if (inst.op == CoreOp::LoadLocal && inst.b == LirOperand::Local(local))
                        || (inst.op == CoreOp::StoreLocal && inst.a == LirOperand::Local(local))
                    {
                        ok = false;
                        break;
                    }
                }
                let direct = inst_direct_read_count(inst, pair_reg);
                let descriptor = self.inst_descriptor_use_count(inst, pair_reg);
                let writes = self.inst_writes_reg(inst, pair_reg);
                if direct == 0 && descriptor == 0 && !writes {
                    continue;
                }
                if inst.op != CoreOp::GetAttr
                    || direct != 1
                    || descriptor != 0
                    || writes
                    || inst.b != LirOperand::Register(pair_reg)
                {
                    ok = false;
                    break;
                }
                let LirOperand::AttrDesc(attr_idx) = inst.c else {
                    ok = false;
                    break;
                };
                let Some(attr_desc) = self.function.attr_descs.get(attr_idx as usize).copied()
                else {
                    ok = false;
                    break;
                };
                if attr_desc.export.is_some() || attr_desc.consume_base {
                    ok = false;
                    break;
                }
                let Some(pos) = fields
                    .iter()
                    .position(|(name_id, _)| *name_id == attr_desc.name)
                else {
                    ok = false;
                    break;
                };
                let LirOperand::Register(dest) = inst.a else {
                    ok = false;
                    break;
                };
                if k < i || dest == pair_reg {
                    ok = false;
                    break;
                }
                field_uses.push((k, pos, dest));
            }
            if !ok || field_uses.is_empty() {
                continue;
            }
            // Each declared field is materialized at most once. This keeps
            // ownership transfer through MOVE_REG straightforward.
            let mut field_counts = vec![0usize; fields.len()];
            for &(_, pos, _) in &field_uses {
                field_counts[pos] += 1;
                if field_counts[pos] > 1 {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            // All reads must be straight-line after the construction with no
            // control transfer or referenced label between them.
            for &(use_idx, _, _) in &field_uses {
                if has_referenced_label_between(
                    &self.labels,
                    &self.referenced_labels,
                    i,
                    use_idx,
                    true,
                ) {
                    ok = false;
                    break;
                }
                for k in (i + 1)..use_idx {
                    if !self.keep[k] {
                        continue;
                    }
                    let inst = &self.function.insts[k];
                    if inst.target.is_some()
                        || matches!(
                            inst.op,
                            CoreOp::Jump
                                | CoreOp::JumpIfFalse
                                | CoreOp::JumpIfBound
                                | CoreOp::LoopJump
                                | CoreOp::Return
                                | CoreOp::ReturnNone
                                | CoreOp::Throw
                                | CoreOp::NoMatch
                                | CoreOp::Await
                        )
                    {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
            }
            if !ok {
                continue;
            }
            // Classify each field use: snapshot its value at the
            // construction point when the source register changes before
            // the read, otherwise rewrite the read in place.
            struct PlannedUse {
                use_idx: usize,
                dest: Register,
                source: LirValue,
                snapshot: bool,
            }
            let mut planned: Vec<PlannedUse> = Vec::with_capacity(field_uses.len());
            let mut snapshot_slot: Option<(usize, Register, Register)> = None;
            for &(use_idx, pos, dest) in &field_uses {
                let source = fields[pos].1.clone();
                match &source {
                    LirValue::Const(_) => {
                        planned.push(PlannedUse {
                            use_idx,
                            dest,
                            source,
                            snapshot: false,
                        });
                    }
                    LirValue::Reg(field_reg) => {
                        let field_reg = *field_reg;
                        let is_local = field_reg < self.function.local_count;
                        let scalar = is_local
                            || self.operand_is_known_scalar(
                                LirOperand::Register(field_reg),
                                &self.scalar_regs,
                            );
                        let mut touched_between = false;
                        for k in (i + 1)..use_idx {
                            if !self.keep[k] {
                                continue;
                            }
                            let inst = &self.function.insts[k];
                            if inst.op == CoreOp::LoadNone
                                && inst.a == LirOperand::Register(field_reg)
                            {
                                touched_between = true;
                                break;
                            }
                            if self.inst_writes_reg(inst, field_reg)
                                || inst_direct_read_count(inst, field_reg) > 0
                                || self.inst_descriptor_use_count(inst, field_reg) > 0
                            {
                                touched_between = true;
                                break;
                            }
                        }
                        if !scalar {
                            // A non-scalar temporary can only be moved when
                            // nothing else reads it. Other field uses of the
                            // same source would need a second reference.
                            let field_occurrences = fields
                                .iter()
                                .filter(|(_, value)| {
                                    matches!(value, LirValue::Reg(reg) if *reg == field_reg)
                                })
                                .count();
                            if field_occurrences != 1 {
                                ok = false;
                                break;
                            }
                            for k in 0..self.len {
                                if !self.keep[k] || k == i || k == use_idx {
                                    continue;
                                }
                                let inst = &self.function.insts[k];
                                if inst.op == CoreOp::LoadNone
                                    && inst.a == LirOperand::Register(field_reg)
                                {
                                    continue;
                                }
                                if inst_direct_read_count(inst, field_reg) > 0
                                    || self.inst_descriptor_use_count(inst, field_reg) > 0
                                {
                                    ok = false;
                                    break;
                                }
                            }
                            if !ok {
                                break;
                            }
                        }
                                    let snapshot = touched_between;
                        if snapshot {
                            if dest == field_reg || snapshot_slot.is_some() {
                                ok = false;
                                break;
                            }
                            // Writing the destination at the construction
                            // point is only safe when nothing between reads
                            // or writes it.
                            for k in (i + 1)..use_idx {
                                if !self.keep[k] {
                                    continue;
                                }
                                let inst = &self.function.insts[k];
                                if self.inst_writes_reg(inst, dest)
                                    || inst_direct_read_count(inst, dest) > 0
                                    || self.inst_descriptor_use_count(inst, dest) > 0
                                {
                                    ok = false;
                                    break;
                                }
                            }
                            if !ok {
                                break;
                            }
                            snapshot_slot = Some((use_idx, dest, field_reg));
                        }
                        planned.push(PlannedUse {
                            use_idx,
                            dest,
                            source,
                            snapshot,
                        });
                    }
                }
            }
            if !ok {
                continue;
            }
            if let Some((snap_use_idx, snap_dest, snap_field_reg)) = snapshot_slot {
                let inst = &mut self.function.insts[i];
                if snap_field_reg < self.function.local_count {
                    inst.op = CoreOp::LoadLocal;
                    inst.a = LirOperand::Register(snap_dest);
                    inst.b = LirOperand::Local(LocalId(snap_field_reg));
                } else {
                    inst.op = CoreOp::MoveReg;
                    inst.a = LirOperand::Register(snap_dest);
                    inst.b = LirOperand::Register(snap_field_reg);
                }
                inst.c = LirOperand::None;
                inst.target = None;
                inst.consume = 0;
                let _ = snap_use_idx;
            } else {
                self.keep[i] = false;
            }
            if pair_reg >= self.function.local_count {
                self.scalar_regs.remove(&pair_reg);
            }
            for use_plan in planned {
                if use_plan.snapshot {
                    self.keep[use_plan.use_idx] = false;
                    continue;
                }
                let mut inst = self.function.insts[use_plan.use_idx].clone();
                match use_plan.source {
                    LirValue::Const(cid) => {
                        inst.op = CoreOp::LoadConst;
                        inst.a = LirOperand::Register(use_plan.dest);
                        inst.b = LirOperand::Const(cid);
                        inst.c = LirOperand::None;
                        inst.target = None;
                        inst.consume = 0;
                    }
                    LirValue::Reg(reg) => {
                        if reg < self.function.local_count {
                            inst.op = CoreOp::LoadLocal;
                            inst.a = LirOperand::Register(use_plan.dest);
                            inst.b = LirOperand::Local(LocalId(reg));
                        } else {
                            inst.op = CoreOp::MoveReg;
                            inst.a = LirOperand::Register(use_plan.dest);
                            inst.b = LirOperand::Register(reg);
                        }
                        inst.c = LirOperand::None;
                        inst.target = None;
                        inst.consume = 0;
                    }
                }
                self.function.insts[use_plan.use_idx] = inst;
            }
            self.changed = true;
        }
    }
}
